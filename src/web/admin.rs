//! The site admin's pages: every blog, every user, the email queue, and
//! acting as a user.

use super::{Error, Page, Result};
use crate::AppState;
use crate::auth::{self, ADMIN_SESSION_COOKIE, Admin, SESSION_COOKIE};
use crate::dates;
use axum::Router;
use axum::extract::{Form, Query};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_extra::extract::cookie::CookieJar;
use chrono::{DateTime, Utc};
use minijinja::{Value, context};
use serde::Deserialize;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin", get(dashboard))
        .route("/admin/users", get(users))
        .route("/admin/email-queue", get(email_queue))
        .route("/admin/impersonate", post(impersonate))
        .route("/admin/exit-impersonation", post(exit_impersonation))
        .route("/admin/set-admin", post(set_admin))
}

fn nav(current: &str) -> Vec<Value> {
    [
        ("dashboard", "/admin", "대시보드"),
        ("users", "/admin/users", "사용자"),
        ("email", "/admin/email-queue", "이메일 큐"),
    ]
    .into_iter()
    .map(|(key, href, label)| context! { href, label, current => key == current })
    .collect()
}

#[derive(Deserialize)]
struct Sort {
    sort: Option<String>,
    dir: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BlogRow {
    slug: String,
    user_id: Uuid,
    email: String,
    is_admin: bool,
    post_count: i64,
    last_activity: DateTime<Utc>,
    followers: i32,
    subscribers: i64,
    latest_post_id: Option<Uuid>,
    latest_post_title: Option<String>,
}

async fn dashboard(page: Page, Admin(admin): Admin, Query(q): Query<Sort>) -> Result<Response> {
    let db = &page.app.db;
    let sort = q
        .sort
        .as_deref()
        .filter(|s| matches!(*s, "posts" | "followers" | "subscribers"))
        .unwrap_or("activity");
    let column = match sort {
        "posts" => "post_count",
        "followers" => "followers",
        "subscribers" => "subscribers",
        _ => "last_activity",
    };
    let asc = q.dir.as_deref() == Some("asc");
    let (users, blogs, posts, recent, subscribers, followers): (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
           (SELECT count(*) FROM \"user\"),
           (SELECT count(*) FROM blog),
           (SELECT count(*) FROM post WHERE published IS NOT NULL AND deleted IS NULL),
           (SELECT count(*) FROM post WHERE first_published >= now() - interval '7 days' AND deleted IS NULL),
           (SELECT count(*) FROM mailing_list_subscription),
           (SELECT COALESCE(sum(followers_count), 0)::bigint FROM actor WHERE blog_id IS NOT NULL)",
    )
    .fetch_one(db)
    .await?;
    // The column and direction come from the lists above, never the query.
    let rows: Vec<BlogRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT b.slug, b.user_id, u.email, u.is_admin,
           (SELECT count(*) FROM post p WHERE p.blog_id = b.id AND p.published IS NOT NULL AND p.deleted IS NULL) AS post_count,
           GREATEST(u.created, COALESCE(
             (SELECT max(s.expires) FROM session s WHERE s.user_id = u.id) - interval '30 days', u.created
           )) AS last_activity,
           COALESCE(a.followers_count, 0) AS followers,
           (SELECT count(*) FROM mailing_list_subscription m WHERE m.blog_id = b.id AND m.confirmed_at IS NOT NULL) AS subscribers,
           latest.id AS latest_post_id, latest.title AS latest_post_title
         FROM blog b JOIN \"user\" u ON u.id = b.user_id
         LEFT JOIN actor a ON a.blog_id = b.id
         LEFT JOIN LATERAL (
           SELECT id, title FROM post p WHERE p.blog_id = b.id AND p.published IS NOT NULL AND p.deleted IS NULL
           ORDER BY p.published DESC LIMIT 1
         ) latest ON true
         ORDER BY {column} {} NULLS LAST",
        if asc { "ASC" } else { "DESC" }
    )))
    .fetch_all(db)
    .await?;
    let sorts: Vec<Value> = [("activity", "최근 활동"), ("posts", "글 수"), ("followers", "연합 팔로워"), ("subscribers", "구독자")]
        .into_iter()
        .map(|(key, label)| {
            let active = key == sort;
            let next = if active && !asc { "asc" } else { "desc" };
            let arrow = if active { if asc { " ↑" } else { " ↓" } } else { "" };
            context! { href => format!("/admin?sort={key}&dir={next}"), label => format!("{label}{arrow}"), active }
        })
        .collect();
    let blogs_list: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            context! {
                slug => row.slug.clone(),
                email => row.email,
                user_id => row.user_id.to_string(),
                is_admin => row.is_admin,
                is_self => row.user_id == admin.user.id,
                post_count => row.post_count,
                last_activity => dates::format_iso_day(row.last_activity),
                followers => row.followers,
                subscribers => row.subscribers,
                latest_post_url => row.latest_post_id.map(|id| format!("/@{}/{id}", row.slug)),
                latest_post_title => row.latest_post_title.filter(|t| !t.is_empty()).unwrap_or_else(|| "무제".to_owned()),
            }
        })
        .collect();
    page.render(
        "admin/dashboard.html",
        context! {
            nav => nav("dashboard"),
            metrics => context! { users, blogs, posts, recent, subscribers, followers },
            sorts,
            blogs => blogs_list,
        },
    )
    .await
}

#[derive(sqlx::FromRow)]
struct UserRow {
    id: Uuid,
    email: String,
    created: DateTime<Utc>,
    is_admin: bool,
    slug: Option<String>,
    last_login: Option<DateTime<Utc>>,
}

async fn users(page: Page, Admin(admin): Admin) -> Result<Response> {
    let rows: Vec<UserRow> = sqlx::query_as(
        "SELECT u.id, u.email, u.created, u.is_admin, b.slug,
           (SELECT max(s.expires) FROM session s WHERE s.user_id = u.id) - interval '30 days' AS last_login
         FROM \"user\" u LEFT JOIN blog b ON b.user_id = u.id ORDER BY u.created DESC",
    )
    .fetch_all(&page.app.db)
    .await?;
    let users: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            context! {
                id => row.id.to_string(),
                email => row.email,
                joined => dates::format_iso_day(row.created),
                is_admin => row.is_admin,
                is_self => row.id == admin.user.id,
                slug => row.slug,
                last_login => row.last_login.map(dates::format_iso_day),
            }
        })
        .collect();
    page.render("admin/users.html", context! { nav => nav("users"), users })
        .await
}

#[derive(sqlx::FromRow)]
struct FailureRow {
    subscriber_email: String,
    #[sqlx(rename = "type")]
    kind: String,
    retry_count: i32,
    max_retries: i32,
    error_message: Option<String>,
    created_at: DateTime<Utc>,
}

async fn email_queue(page: Page, _admin: Admin) -> Result<Response> {
    let db = &page.app.db;
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, count(*) FROM email_queue GROUP BY status")
            .fetch_all(db)
            .await?;
    let count = |status: &str| {
        counts
            .iter()
            .find(|(s, _)| s == status)
            .map_or(0, |(_, n)| *n)
    };
    let failures: Vec<FailureRow> = sqlx::query_as(
        "SELECT subscriber_email, type, retry_count, max_retries, error_message, created_at
         FROM email_queue WHERE status = 'failed' ORDER BY created_at DESC LIMIT 20",
    )
    .fetch_all(db)
    .await?;
    let failures: Vec<Value> = failures
        .into_iter()
        .map(|row| {
            context! {
                at => dates::in_seoul(row.created_at).format("%Y-%m-%d %H:%M").to_string(),
                email => row.subscriber_email,
                kind => row.kind,
                retries => format!("{}/{}", row.retry_count, row.max_retries),
                error => row.error_message,
            }
        })
        .collect();
    page.render(
        "admin/email_queue.html",
        context! {
            nav => nav("email"),
            pending => count("pending"),
            processing => count("processing"),
            completed => count("completed"),
            failed => count("failed"),
            failures,
        },
    )
    .await
}

#[derive(Deserialize)]
struct UserForm {
    user_id: String,
}

/// Signs in as the user, keeping the admin's own session aside to come back
/// to.
async fn impersonate(
    page: Page,
    Admin(admin): Admin,
    jar: CookieJar,
    Form(form): Form<UserForm>,
) -> Result<Response> {
    let app = &page.app;
    let id = crate::db::parse_uuid(&form.user_id).ok_or(Error::NotFound)?;
    let exists: Option<Uuid> = sqlx::query_scalar("SELECT id FROM \"user\" WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.db)
        .await?;
    exists.ok_or(Error::NotFound)?;
    let mut out = CookieJar::new();
    if let Some(current) = jar.get(SESSION_COOKIE) {
        out = out.add(auth::cookie(
            app,
            ADMIN_SESSION_COOKIE,
            current.value().to_owned(),
            admin.session.expires,
        ));
    }
    let token = auth::generate_session_token();
    // Acting as someone is not proof of being them, so it cannot change
    // their password or email without verifying.
    let session = auth::create_session(&app.db, &token, id, false).await?;
    out = out.add(auth::cookie(app, SESSION_COOKIE, token, session.expires));
    Ok((out, Redirect::to("/")).into_response())
}

async fn exit_impersonation(page: Page, jar: CookieJar) -> Result<Response> {
    let app = &page.app;
    let Some(admin_token) = jar.get(ADMIN_SESSION_COOKIE).map(|c| c.value().to_owned()) else {
        return Ok(Redirect::to("/").into_response());
    };
    if let Some(current) = jar.get(SESSION_COOKIE)
        && current.value() != admin_token
    {
        auth::invalidate_session_by_token(&app.db, current.value()).await?;
    }
    let out = CookieJar::new().add(auth::removal(app, ADMIN_SESSION_COOKIE));
    match auth::validate_session_token(&app.db, &admin_token).await? {
        Some((session, _)) => {
            let out = out.add(auth::cookie(
                app,
                SESSION_COOKIE,
                admin_token,
                session.expires,
            ));
            Ok((out, Redirect::to("/admin")).into_response())
        }
        None => {
            let out = out.add(auth::removal(app, SESSION_COOKIE));
            Ok((out, Redirect::to("/auth/signin")).into_response())
        }
    }
}

#[derive(Deserialize)]
struct SetAdmin {
    user_id: String,
    /// The value to set rather than a flip, so that a double click does not
    /// undo itself.
    is_admin: String,
    #[serde(default)]
    back: String,
}

async fn set_admin(
    page: Page,
    Admin(admin): Admin,
    Form(form): Form<SetAdmin>,
) -> Result<Response> {
    let id = crate::db::parse_uuid(&form.user_id).ok_or(Error::NotFound)?;
    if id == admin.user.id {
        return Err(Error::BadRequest(
            "자신의 관리자 권한은 바꿀 수 없습니다.".into(),
        ));
    }
    sqlx::query("UPDATE \"user\" SET is_admin = $2, updated = now() WHERE id = $1")
        .bind(id)
        .bind(form.is_admin == "true")
        .execute(&page.app.db)
        .await?;
    let back = if form.back == "/admin/users" {
        "/admin/users"
    } else {
        "/admin"
    };
    Ok(Redirect::to(back).into_response())
}
