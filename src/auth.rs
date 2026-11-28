//! Sessions: a random token in a cookie, and its SHA-256 in the `session`
//! table, as before, so that sessions made by the Next.js app carry on.

use crate::AppState;
use crate::db::{Session, USER_COLUMNS, User};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

pub const SESSION_COOKIE: &str = "session";
/// The admin's own session, kept aside while they act as another user.
pub const ADMIN_SESSION_COOKIE: &str = "admin_session";

const SESSION_LIFETIME: Duration = Duration::days(30);
/// A session this close to expiring is extended on use.
const RENEW_WITHIN: Duration = Duration::days(15);
/// How recently a session has to have proved who its user is to change the
/// password or email.
const REAUTHENTICATION_WINDOW: Duration = Duration::minutes(10);

pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    data_encoding::BASE32_NOPAD.encode(&bytes).to_lowercase()
}

fn session_id(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// `reauthenticated`: whether the user just proved who they are, by a
/// password or a code sent to their email; not so for an admin acting as
/// them.
pub async fn create_session(
    db: &PgPool,
    token: &str,
    user_id: Uuid,
    reauthenticated: bool,
) -> sqlx::Result<Session> {
    let now = Utc::now();
    let session = Session {
        id: session_id(token),
        user_id,
        expires: now + SESSION_LIFETIME,
        reauthenticated_at: reauthenticated.then_some(now),
    };
    sqlx::query(
        "INSERT INTO session (id, user_id, expires, reauthenticated_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(&session.id)
    .bind(session.user_id)
    .bind(session.expires)
    .bind(session.reauthenticated_at)
    .execute(db)
    .await?;
    Ok(session)
}

pub async fn validate_session_token(
    db: &PgPool,
    token: &str,
) -> sqlx::Result<Option<(Session, User)>> {
    let id = session_id(token);
    let Some(mut session) = sqlx::query_as::<_, Session>(
        "SELECT id, user_id, expires, reauthenticated_at FROM session WHERE id = $1",
    )
    .bind(&id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };
    let now = Utc::now();
    if now >= session.expires {
        invalidate_session(db, &session.id).await?;
        return Ok(None);
    }
    if now >= session.expires - RENEW_WITHIN {
        session.expires = now + SESSION_LIFETIME;
        sqlx::query("UPDATE session SET expires = $1 WHERE id = $2")
            .bind(session.expires)
            .bind(&session.id)
            .execute(db)
            .await?;
    }
    let user: Option<User> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM \"user\" WHERE id = $1"
    )))
    .bind(session.user_id)
    .fetch_optional(db)
    .await?;
    Ok(user.map(|user| (session, user)))
}

pub async fn invalidate_session(db: &PgPool, id: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM session WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn invalidate_session_by_token(db: &PgPool, token: &str) -> sqlx::Result<()> {
    invalidate_session(db, &session_id(token)).await
}

/// Signs the user out everywhere but here, after a password or email change.
pub async fn invalidate_other_sessions(db: &PgPool, user_id: Uuid, keep: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM session WHERE user_id = $1 AND id <> $2")
        .bind(user_id)
        .bind(keep)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn mark_session_reauthenticated(db: &PgPool, id: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE session SET reauthenticated_at = now() WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub fn is_recently_authenticated(session: &Session) -> bool {
    session
        .reauthenticated_at
        .is_some_and(|at| Utc::now() - at < REAUTHENTICATION_WINDOW)
}

pub fn cookie(
    app: &AppState,
    name: &'static str,
    value: String,
    expires: DateTime<Utc>,
) -> Cookie<'static> {
    let mut cookie = Cookie::build((name, value))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(app.config.secure_cookies)
        .path("/")
        .expires(axum_extra::extract::cookie::Expiration::DateTime(
            time_from_chrono(expires),
        ));
    if let Some(domain) = &app.config.session_cookie_domain {
        cookie = cookie.domain(domain.clone());
    }
    cookie.build()
}

/// A cookie that tells the browser to forget `name`.
pub fn removal(app: &AppState, name: &'static str) -> Cookie<'static> {
    let mut cookie = Cookie::build((name, ""))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(app.config.secure_cookies)
        .path("/")
        .max_age(time::Duration::ZERO);
    if let Some(domain) = &app.config.session_cookie_domain {
        cookie = cookie.domain(domain.clone());
    }
    cookie.build()
}

fn time_from_chrono(date: DateTime<Utc>) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(date.timestamp())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

/// Whoever is making the request: their session and user if they are
/// signed in.
#[derive(Clone)]
pub struct Viewer {
    pub session: Option<Session>,
    pub user: Option<User>,
    /// Whether an admin is acting as this user.
    pub masquerading: bool,
}

impl Viewer {
    pub fn user_id(&self) -> Option<Uuid> {
        self.user.as_ref().map(|user| user.id)
    }
}

impl FromRequestParts<AppState> for Viewer {
    type Rejection = crate::web::Error;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(viewer) = parts.extensions.get::<Viewer>() {
            return Ok(viewer.clone());
        }
        let jar = CookieJar::from_headers(&parts.headers);
        let masquerading = jar.get(ADMIN_SESSION_COOKIE).is_some();
        let found = match jar.get(SESSION_COOKIE) {
            Some(cookie) if !cookie.value().is_empty() => {
                validate_session_token(&app.db, cookie.value()).await?
            }
            _ => None,
        };
        let viewer = match found {
            Some((session, user)) => Viewer {
                session: Some(session),
                user: Some(user),
                masquerading,
            },
            None => Viewer {
                session: None,
                user: None,
                masquerading: false,
            },
        };
        parts.extensions.insert(viewer.clone());
        Ok(viewer)
    }
}

/// A signed-in viewer; a request without one is sent to sign in.
pub struct SignedIn {
    pub session: Session,
    pub user: User,
}

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = crate::web::Error;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let viewer = Viewer::from_request_parts(parts, app).await?;
        match (&viewer.session, &viewer.user) {
            (Some(session), Some(user)) => Ok(SignedIn {
                session: session.clone(),
                user: user.clone(),
            }),
            _ => Err(crate::web::Error::SignInRequired),
        }
    }
}

/// An admin; anyone else is sent home.
pub struct Admin(pub SignedIn);

impl FromRequestParts<AppState> for Admin {
    type Rejection = crate::web::Error;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let signed_in = SignedIn::from_request_parts(parts, app).await?;
        if !signed_in.user.is_admin {
            return Err(crate::web::Error::Redirect("/".to_owned()));
        }
        Ok(Admin(signed_in))
    }
}

/// Hashes a password as argon2id, in the PHC string format @node-rs/argon2
/// wrote, which verifies those too.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    use argon2::PasswordHasher as _;
    use argon2::password_hash::SaltString;
    use argon2::password_hash::rand_core::OsRng;
    let salt = SaltString::generate(&mut OsRng);
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| anyhow::anyhow!("hashing a password: {error}"))
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    use argon2::PasswordVerifier as _;
    argon2::password_hash::PasswordHash::new(hash).is_ok_and(|parsed| {
        argon2::Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// A hash to verify against when there is no account, so that the time a
/// sign-in takes does not tell which emails have accounts.
pub fn dummy_password_hash() -> &'static str {
    static HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        hash_password(&Uuid::new_v4().to_string()).expect("hashing works")
    });
    &HASH
}
