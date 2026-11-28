//! Signing in and out, and the account: its email, password and deletion.
//!
//! Sign-in takes a password or a six-digit code sent by email. Changing the
//! password or the email needs the session to have proved who its user is
//! in the last ten minutes, by either.

use super::{Error, Page, Result, flash_redirect};
use crate::auth::{
    self, ADMIN_SESSION_COOKIE, SESSION_COOKIE, SignedIn, create_session, generate_session_token,
    is_recently_authenticated,
};
use crate::email::Message;
use crate::text::{self, is_valid_email, normalize_email};
use crate::{App, AppState};
use axum::Router;
use axum::extract::{Form, Query};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_extra::extract::cookie::CookieJar;
use chrono::{Duration, Utc};
use minijinja::context;
use serde::Deserialize;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/signin", get(signin_page).post(signin))
        .route("/auth/signin/verify", post(signin_verify))
        .route("/auth/logout", post(logout))
        .route("/account", get(account))
        .route("/account/reauthenticate", post(reauthenticate))
        .route(
            "/account/set-password",
            get(set_password_page).post(set_password),
        )
        .route(
            "/account/change-email",
            get(change_email_page).post(change_email),
        )
        .route("/account/change-email/verify", post(change_email_verify))
        .route("/account/delete", get(delete_page).post(delete_send_code))
        .route("/account/delete/confirm", post(delete_confirm))
}

// A code is six digits, so limit how many guesses it takes and how many
// codes can be live for an address at once.
const MAX_CHALLENGE_ATTEMPTS: i32 = 5;
const MAX_ACTIVE_CHALLENGES: i64 = 3;

async fn create_challenge(
    app: &App,
    email: &str,
    purpose: &str,
    lifetime: Duration,
) -> Result<(String, String), String> {
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM email_verification_challenge WHERE email = $1 AND expires > now()",
    )
    .bind(email)
    .fetch_one(&app.db)
    .await
    .map_err(|e| e.to_string())?;
    if active >= MAX_ACTIVE_CHALLENGES {
        return Err("잠시 후 다시 시도해 주세요.".to_owned());
    }
    let id = Uuid::new_v4();
    let code = text::random_string(6, text::DIGITS);
    sqlx::query(
        "INSERT INTO email_verification_challenge (id, email, code, purpose, expires)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(email)
    .bind(&code)
    .bind(purpose)
    .bind(Utc::now() + lifetime)
    .execute(&app.db)
    .await
    .map_err(|e| e.to_string())?;
    Ok((id.to_string(), code))
}

/// Counts the attempt, and uses the challenge up when the code matches.
/// Returns the email it was for.
async fn consume_challenge(
    app: &App,
    id: &str,
    code: &str,
    purpose: &str,
) -> sqlx::Result<Option<String>> {
    let Some(id) = crate::db::parse_uuid(id) else {
        return Ok(None);
    };
    let challenge: Option<(String, String)> = sqlx::query_as(
        "UPDATE email_verification_challenge SET attempts = attempts + 1
         WHERE id = $1 AND purpose = $2 AND expires > now() AND attempts < $3
         RETURNING code, email",
    )
    .bind(id)
    .bind(purpose)
    .bind(MAX_CHALLENGE_ATTEMPTS)
    .fetch_optional(&app.db)
    .await?;
    let Some((expected, email)) = challenge else {
        return Ok(None);
    };
    if !text::constant_time_eq(expected.as_bytes(), code.trim().as_bytes()) {
        return Ok(None);
    }
    // Only one request gets to use it.
    let deleted = sqlx::query("DELETE FROM email_verification_challenge WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await?;
    Ok((deleted.rows_affected() > 0).then_some(email))
}

async fn send_code(app: &App, to: &str, subject: &str, text: &str) -> Result<(), String> {
    app.mailer
        .send(Message {
            to,
            subject,
            text,
            html: None,
            headers: &[],
        })
        .await
        .map_err(|error| {
            tracing::error!("sending a code: {error:#}");
            "이메일 발송에 실패했습니다.".to_owned()
        })
}

/// Signs in as `user_id`: a new session, in a cookie.
async fn sign_in(app: &AppState, user_id: Uuid, to: &str) -> Result<Response> {
    let token = generate_session_token();
    let session = create_session(&app.db, &token, user_id, true).await?;
    let jar = CookieJar::new().add(auth::cookie(app, SESSION_COOKIE, token, session.expires));
    Ok((jar, Redirect::to(to)).into_response())
}

async fn signin_page(page: Page) -> Result<Response> {
    page.render("site/signin.html", context! {}).await
}

#[derive(Deserialize)]
struct SignIn {
    username: String,
    #[serde(default)]
    password: String,
}

/// With a password, signs in; without, sends a code to the address.
async fn signin(page: Page, Form(form): Form<SignIn>) -> Result<Response> {
    let app = &page.app;
    let email = normalize_email(&form.username);
    let failed = || {
        page.render(
            "site/signin.html",
            context! {
                email => email.clone(),
                error => "로그인에 실패했습니다. 다시 시도해주세요.",
            },
        )
    };
    if !form.password.is_empty() {
        let user: Option<(Uuid, Option<String>)> =
            sqlx::query_as("SELECT id, password_hash FROM \"user\" WHERE email = $1")
                .bind(&email)
                .fetch_optional(&app.db)
                .await?;
        // Verify against something even without a user, so that the time
        // taken does not tell which emails have accounts.
        let hash = user
            .as_ref()
            .and_then(|(_, hash)| hash.clone())
            .unwrap_or_else(|| auth::dummy_password_hash().to_owned());
        let password = form.password.clone();
        let verified = tokio::task::spawn_blocking(move || auth::verify_password(&hash, &password))
            .await
            .unwrap_or(false);
        return match user {
            Some((id, Some(_))) if verified => sign_in(app, id, "/").await,
            _ => failed().await,
        };
    }
    if !is_valid_email(&email) {
        return page
            .render(
                "site/signin.html",
                context! { email, error => "올바른 이메일 주소가 아닙니다." },
            )
            .await;
    }
    let (challenge_id, code) =
        match create_challenge(app, &email, "sign-in", Duration::minutes(5)).await {
            Ok(challenge) => challenge,
            Err(message) => {
                return page
                    .render("site/signin.html", context! { email, error => message })
                    .await;
            }
        };
    if let Err(message) = send_code(app, &email, "타이포 블루 로그인 코드", &code).await {
        return page
            .render("site/signin.html", context! { email, error => message })
            .await;
    }
    page.render(
        "site/signin.html",
        context! {
            email,
            challenge_id,
            notice => "로그인 코드를 보냈습니다. 이메일을 확인해 주세요.",
        },
    )
    .await
}

#[derive(Deserialize)]
struct Verify {
    email: String,
    challenge_id: String,
    code: String,
}

async fn signin_verify(page: Page, Form(form): Form<Verify>) -> Result<Response> {
    let app = &page.app;
    let Some(email) = consume_challenge(app, &form.challenge_id, &form.code, "sign-in").await?
    else {
        return page
            .render(
                "site/signin.html",
                context! {
                    email => form.email,
                    challenge_id => form.challenge_id,
                    error => "로그인에 실패했습니다. 다시 시도해주세요.",
                },
            )
            .await;
    };
    let existing: Option<Uuid> = sqlx::query_scalar("SELECT id FROM \"user\" WHERE email = $1")
        .bind(&email)
        .fetch_optional(&app.db)
        .await?;
    let id = match existing {
        Some(id) => id,
        None => {
            sqlx::query_scalar(
                "INSERT INTO \"user\" (id, email, updated) VALUES ($1, $2, now())
                 ON CONFLICT (email) DO UPDATE SET email = EXCLUDED.email RETURNING id",
            )
            .bind(Uuid::new_v4())
            .bind(&email)
            .fetch_one(&app.db)
            .await?
        }
    };
    sign_in(app, id, "/").await
}

async fn logout(page: Page, jar: CookieJar) -> Result<Response> {
    let app = &page.app;
    if let Some(session) = &page.viewer.session {
        auth::invalidate_session(&app.db, &session.id).await?;
    }
    // Signing out while acting as someone ends the admin's own session too.
    if let Some(admin) = jar.get(ADMIN_SESSION_COOKIE) {
        auth::invalidate_session_by_token(&app.db, admin.value()).await?;
    }
    let jar = CookieJar::new()
        .add(auth::removal(app, SESSION_COOKIE))
        .add(auth::removal(app, ADMIN_SESSION_COOKIE));
    Ok((jar, Redirect::to("/")).into_response())
}

#[derive(serde::Serialize, sqlx::FromRow)]
struct AccountBlog {
    slug: String,
    name: Option<String>,
    created: chrono::DateTime<Utc>,
    published: i64,
    drafts: i64,
}

async fn account(page: Page) -> Result<Response> {
    let Some(user) = &page.viewer.user else {
        return Err(Error::SignInRequired);
    };
    let blogs: Vec<AccountBlog> = sqlx::query_as(
        "SELECT b.slug, b.name, b.created,
           count(p.id) FILTER (WHERE p.published IS NOT NULL AND p.deleted IS NULL) AS published,
           count(p.id) FILTER (WHERE p.published IS NULL AND p.deleted IS NULL) AS drafts
         FROM blog b LEFT JOIN post p ON p.blog_id = b.id
         WHERE b.user_id = $1 GROUP BY b.id ORDER BY b.created",
    )
    .bind(user.id)
    .fetch_all(&page.app.db)
    .await?;
    let blogs: Vec<_> = blogs
        .into_iter()
        .map(|blog| {
            context! {
                slug => blog.slug,
                name => blog.name,
                created => crate::dates::format_full(blog.created),
                published => blog.published,
                drafts => blog.drafts,
            }
        })
        .collect();
    page.render(
        "site/account.html",
        context! {
            email => user.email.clone(),
            joined => crate::dates::format_full(user.created),
            blogs,
        },
    )
    .await
}

/// The page that proves who the user is before `next`.
async fn reauthenticate_page(
    page: &Page,
    signed_in: &SignedIn,
    next: &str,
    extra: minijinja::Value,
) -> Result<Response> {
    page.render(
        "site/reauthenticate.html",
        context! {
            next,
            email => signed_in.user.email.clone(),
            has_password => signed_in.user.password_hash.is_some(),
            ..extra
        },
    )
    .await
}

#[derive(Deserialize)]
struct Reauthenticate {
    next: String,
    /// `password`, `send-code` or `code`.
    method: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    challenge_id: String,
    #[serde(default)]
    code: String,
}

async fn reauthenticate(
    page: Page,
    signed_in: SignedIn,
    Form(form): Form<Reauthenticate>,
) -> Result<Response> {
    let app = &page.app;
    let next = match form.next.as_str() {
        "/account/set-password" | "/account/change-email" => form.next.clone(),
        _ => "/account".to_owned(),
    };
    match form.method.as_str() {
        "password" => {
            let hash = signed_in.user.password_hash.clone().unwrap_or_default();
            let password = form.password.clone();
            let ok = !hash.is_empty()
                && tokio::task::spawn_blocking(move || auth::verify_password(&hash, &password))
                    .await
                    .unwrap_or(false);
            if !ok {
                return reauthenticate_page(
                    &page,
                    &signed_in,
                    &next,
                    context! {
                        error => "비밀번호가 일치하지 않습니다.",
                    },
                )
                .await;
            }
        }
        "send-code" => {
            let email = &signed_in.user.email;
            let result =
                match create_challenge(app, email, "reauthenticate", Duration::minutes(5)).await {
                    Ok((id, code)) => send_code(app, email, "타이포 블루 본인 확인 코드", &code)
                        .await
                        .map(|()| id),
                    Err(message) => Err(message),
                };
            return match result {
                Ok(challenge_id) => {
                    reauthenticate_page(
                        &page,
                        &signed_in,
                        &next,
                        context! {
                            use_code => true,
                            challenge_id,
                            notice => "확인 코드를 보냈습니다. 이메일을 확인해 주세요.",
                        },
                    )
                    .await
                }
                Err(_) => {
                    reauthenticate_page(
                        &page,
                        &signed_in,
                        &next,
                        context! {
                            use_code => true,
                            error => "확인 코드를 보내지 못했습니다. 잠시 후 다시 시도해 주세요.",
                        },
                    )
                    .await
                }
            };
        }
        "code" => {
            let email =
                consume_challenge(app, &form.challenge_id, &form.code, "reauthenticate").await?;
            if email.as_deref() != Some(signed_in.user.email.as_str()) {
                return reauthenticate_page(
                    &page,
                    &signed_in,
                    &next,
                    context! {
                        use_code => true,
                        challenge_id => form.challenge_id,
                        error => "확인 코드가 일치하지 않거나 만료되었습니다.",
                    },
                )
                .await;
            }
        }
        _ => return Err(Error::BadRequest("알 수 없는 요청입니다.".into())),
    }
    auth::mark_session_reauthenticated(&app.db, &signed_in.session.id).await?;
    Ok(Redirect::to(&next).into_response())
}

#[derive(Deserialize)]
struct UseCode {
    #[serde(default)]
    code: bool,
}

async fn set_password_page(
    page: Page,
    signed_in: SignedIn,
    Query(q): Query<UseCode>,
) -> Result<Response> {
    if !is_recently_authenticated(&signed_in.session) {
        return reauthenticate_page(
            &page,
            &signed_in,
            "/account/set-password",
            context! { use_code => q.code },
        )
        .await;
    }
    page.render(
        "site/set_password.html",
        context! { email => signed_in.user.email.clone() },
    )
    .await
}

#[derive(Deserialize)]
struct SetPassword {
    password: String,
    password_confirm: String,
}

async fn set_password(
    page: Page,
    signed_in: SignedIn,
    Form(form): Form<SetPassword>,
) -> Result<Response> {
    // Or someone with a stolen session could lock the owner out.
    if !is_recently_authenticated(&signed_in.session) {
        return reauthenticate_page(&page, &signed_in, "/account/set-password", context! {}).await;
    }
    let error = if form.password.chars().count() < 8 {
        Some("비밀번호는 8자 이상이어야 합니다.")
    } else if form.password != form.password_confirm {
        Some("비밀번호가 일치하지 않습니다.")
    } else {
        None
    };
    if let Some(error) = error {
        return page
            .render(
                "site/set_password.html",
                context! { email => signed_in.user.email.clone(), error },
            )
            .await;
    }
    let password = form.password;
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|e| Error::Internal(e.into()))??;
    let app = &page.app;
    sqlx::query("UPDATE \"user\" SET password_hash = $1, updated = now() WHERE id = $2")
        .bind(hash)
        .bind(signed_in.user.id)
        .execute(&app.db)
        .await?;
    auth::invalidate_other_sessions(&app.db, signed_in.user.id, &signed_in.session.id).await?;
    Ok(flash_redirect(
        app,
        "/account",
        "비밀번호가 설정되었습니다.",
    ))
}

async fn change_email_page(
    page: Page,
    signed_in: SignedIn,
    Query(q): Query<UseCode>,
) -> Result<Response> {
    if !is_recently_authenticated(&signed_in.session) {
        return reauthenticate_page(
            &page,
            &signed_in,
            "/account/change-email",
            context! { use_code => q.code },
        )
        .await;
    }
    page.render("site/change_email.html", context! {}).await
}

#[derive(Deserialize)]
struct ChangeEmail {
    email: String,
}

async fn change_email(
    page: Page,
    signed_in: SignedIn,
    Form(form): Form<ChangeEmail>,
) -> Result<Response> {
    if !is_recently_authenticated(&signed_in.session) {
        return reauthenticate_page(&page, &signed_in, "/account/change-email", context! {}).await;
    }
    let app = &page.app;
    let email = normalize_email(&form.email);
    let fail = |message: &str| {
        page.render(
            "site/change_email.html",
            context! { email => email.clone(), error => message },
        )
    };
    if !is_valid_email(&email) {
        return fail("올바른 이메일 주소가 아닙니다.").await;
    }
    let taken: Option<Uuid> = sqlx::query_scalar("SELECT id FROM \"user\" WHERE email = $1")
        .bind(&email)
        .fetch_optional(&app.db)
        .await?;
    if taken.is_some() {
        return fail("이미 존재하는 이메일 주소입니다.").await;
    }
    let (challenge_id, code) =
        match create_challenge(app, &email, "change-email", Duration::minutes(5)).await {
            Ok(challenge) => challenge,
            Err(message) => return fail(&message).await,
        };
    if let Err(message) = send_code(app, &email, "타이포 블루 이메일 변경 코드", &code).await
    {
        return fail(&message).await;
    }
    page.render(
        "site/change_email.html",
        context! {
            email,
            challenge_id,
            notice => "이메일 변경 코드를 보냈습니다. 이메일을 확인해 주세요.",
        },
    )
    .await
}

async fn change_email_verify(
    page: Page,
    signed_in: SignedIn,
    Form(form): Form<Verify>,
) -> Result<Response> {
    if !is_recently_authenticated(&signed_in.session) {
        return reauthenticate_page(&page, &signed_in, "/account/change-email", context! {}).await;
    }
    let app = &page.app;
    let failed = || {
        page.render(
            "site/change_email.html",
            context! {
                email => form.email.clone(),
                challenge_id => form.challenge_id.clone(),
                error => "이메일 변경에 실패했습니다. 다시 시도해주세요.",
            },
        )
    };
    let Some(email) =
        consume_challenge(app, &form.challenge_id, &form.code, "change-email").await?
    else {
        return failed().await;
    };
    // Taken by someone else in the meantime, the unique index refuses it.
    let changed = sqlx::query("UPDATE \"user\" SET email = $1, updated = now() WHERE id = $2")
        .bind(&email)
        .bind(signed_in.user.id)
        .execute(&app.db)
        .await;
    if changed.is_err() {
        return failed().await;
    }
    auth::invalidate_other_sessions(&app.db, signed_in.user.id, &signed_in.session.id).await?;
    // So that the owner finds out if it was not them.
    let notice = format!(
        "타이포 블루 계정의 이메일 주소가 {email}(으)로 변경되었습니다. 직접 변경하지 않으셨다면 {}(으)로 알려 주세요.",
        app.mailer.sender()
    );
    if let Err(error) = send_code(
        app,
        &signed_in.user.email,
        "타이포 블루 이메일 주소가 변경되었습니다",
        &notice,
    )
    .await
    {
        tracing::error!("notifying the previous email address: {error}");
    }
    Ok(flash_redirect(
        app,
        "/account",
        "이메일 변경에 성공했습니다.",
    ))
}

async fn delete_page(page: Page, _signed_in: SignedIn) -> Result<Response> {
    page.render("site/delete_account.html", context! {}).await
}

async fn delete_send_code(page: Page, signed_in: SignedIn) -> Result<Response> {
    let app = &page.app;
    let email = &signed_in.user.email;
    let (challenge_id, code) =
        match create_challenge(app, email, "delete-account", Duration::minutes(10)).await {
            Ok(challenge) => challenge,
            Err(message) => {
                return page
                    .render("site/delete_account.html", context! { error => message })
                    .await;
            }
        };
    let html = format!(
        "<h2>계정 삭제 인증 코드</h2><p><strong>{code}</strong></p><p>이 코드는 10분 후에 만료됩니다.</p><p>계정 삭제를 원하지 않으시면 이 메일을 무시하세요.</p>"
    );
    let sent = app
        .mailer
        .send(Message {
            to: email,
            subject: "타이포 블루 계정 삭제 인증 코드",
            text: &format!("계정 삭제 인증 코드: {code}\n\n이 코드는 10분 후에 만료됩니다. 계정 삭제를 원하지 않으시면 이 메일을 무시하세요."),
            html: Some(&html),
            headers: &[],
        })
        .await;
    if sent.is_err() {
        return page
            .render(
                "site/delete_account.html",
                context! { error => "인증 코드 발송에 실패했습니다." },
            )
            .await;
    }
    page.render(
        "site/delete_account.html",
        context! {
            challenge_id,
            notice => "계정 삭제 인증 코드를 이메일로 보냈습니다.",
        },
    )
    .await
}

#[derive(Deserialize)]
struct DeleteConfirm {
    challenge_id: String,
    code: String,
}

async fn delete_confirm(
    page: Page,
    signed_in: SignedIn,
    Form(form): Form<DeleteConfirm>,
) -> Result<Response> {
    let app = &page.app;
    let email = consume_challenge(app, &form.challenge_id, &form.code, "delete-account").await?;
    if email.as_deref() != Some(signed_in.user.email.as_str()) {
        return page
            .render(
                "site/delete_account.html",
                context! {
                    challenge_id => form.challenge_id,
                    error => "인증 코드가 일치하지 않거나 만료되었습니다.",
                },
            )
            .await;
    }
    let blogs = crate::db::blogs_of_user(&app.db, signed_in.user.id).await?;
    // The blogs leave the fediverse first, while their actors can still sign.
    for blog in &blogs {
        super::owner::disable_federation(app, blog).await;
    }
    let mut tx = app.db.begin().await?;
    let blog_ids: Vec<Uuid> = blogs.iter().map(|blog| blog.id).collect();
    // Images do not cascade from their posts.
    let keys = crate::images::delete_rows_for_blogs(&mut tx, &blog_ids).await?;
    sqlx::query("DELETE FROM blog WHERE user_id = $1")
        .bind(signed_in.user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM session WHERE user_id = $1")
        .bind(signed_in.user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM \"user\" WHERE id = $1")
        .bind(signed_in.user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Then the files, which stay public on R2 until deleted.
    crate::images::delete_objects(app, &keys).await;
    let jar = CookieJar::new().add(auth::removal(app, SESSION_COOKIE));
    Ok((
        jar,
        flash_redirect(app, "/", "계정이 성공적으로 삭제되었습니다."),
    )
        .into_response())
}
