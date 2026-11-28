//! The tables, as rows, and the queries more than one part of the server
//! asks.

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgExecutor};
use uuid::Uuid;

#[derive(Clone, Debug, FromRow)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub created: DateTime<Utc>,
    pub password_hash: Option<String>,
    pub is_admin: bool,
}

#[derive(Clone, Debug, FromRow)]
pub struct Session {
    pub id: String,
    pub user_id: Uuid,
    pub expires: DateTime<Utc>,
    pub reauthenticated_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, FromRow, serde::Serialize)]
pub struct Blog {
    pub id: Uuid,
    pub created: DateTime<Utc>,
    pub slug: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub user_id: Uuid,
    pub visitor_count: i32,
    pub discoverable: bool,
}

impl Blog {
    /// What the blog is called: its name, or its handle without one.
    pub fn display_name(&self) -> String {
        match self.name.as_deref() {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => format!("@{}", self.slug),
        }
    }
}

#[derive(Clone, Debug, FromRow)]
pub struct Post {
    pub id: Uuid,
    pub updated: DateTime<Utc>,
    pub published: Option<DateTime<Utc>>,
    pub first_published: Option<DateTime<Utc>>,
    pub title: Option<String>,
    pub content: Option<String>,
    pub blog_id: Uuid,
    pub email_sent: Option<DateTime<Utc>>,
}

impl Post {
    pub fn title_or_untitled(&self) -> String {
        match self.title.as_deref() {
            Some(title) if !title.is_empty() => title.to_owned(),
            _ => "무제".to_owned(),
        }
    }

    /// The date a list shows: when it was first published, or when it was
    /// last saved if it never was.
    pub fn list_date(&self) -> DateTime<Utc> {
        if self.published.is_some() {
            self.first_published
                .or(self.published)
                .unwrap_or(self.updated)
        } else {
            self.updated
        }
    }
}

/// A blog's own actor: the columns the server reads of it.
#[derive(Clone, Debug, FromRow)]
pub struct LocalActor {
    pub id: Uuid,
    pub iri: String,
    pub handle: String,
    pub name: Option<String>,
    pub bio_html: Option<String>,
    pub public_key_pem: Option<String>,
    pub private_key_pem: Option<String>,
    pub blog_id: Option<Uuid>,
}

pub const BLOG_COLUMNS: &str =
    "id, created, slug, name, description, user_id, visitor_count, discoverable";
pub const POST_COLUMNS: &str =
    "id, updated, published, first_published, title, content, blog_id, deleted, email_sent";
pub const USER_COLUMNS: &str = "id, email, created, password_hash, is_admin";
pub const LOCAL_ACTOR_COLUMNS: &str =
    "id, iri, handle, name, bio_html, public_key_pem, private_key_pem, blog_id";

pub async fn blog_by_slug(db: impl PgExecutor<'_>, slug: &str) -> sqlx::Result<Option<Blog>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {BLOG_COLUMNS} FROM blog WHERE slug = $1"
    )))
    .bind(slug)
    .fetch_optional(db)
    .await
}

pub async fn blog_by_id(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Blog>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {BLOG_COLUMNS} FROM blog WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
}

pub async fn blogs_of_user(db: impl PgExecutor<'_>, user_id: Uuid) -> sqlx::Result<Vec<Blog>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {BLOG_COLUMNS} FROM blog WHERE user_id = $1 ORDER BY created"
    )))
    .bind(user_id)
    .fetch_all(db)
    .await
}

pub async fn post_by_id(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Post>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
}

/// A post of the blog that is not deleted.
pub async fn live_post_of_blog(
    db: impl PgExecutor<'_>,
    blog_id: Uuid,
    id: Uuid,
) -> sqlx::Result<Option<Post>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post WHERE id = $1 AND blog_id = $2 AND deleted IS NULL"
    )))
    .bind(id)
    .bind(blog_id)
    .fetch_optional(db)
    .await
}

/// A post that is published and not deleted: the only kind anyone outside
/// can see or interact with.
pub async fn published_post(db: impl PgExecutor<'_>, id: Uuid) -> sqlx::Result<Option<Post>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post
         WHERE id = $1 AND published IS NOT NULL AND deleted IS NULL"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
}

pub async fn actor_of_blog(
    db: impl PgExecutor<'_>,
    blog_id: Uuid,
) -> sqlx::Result<Option<LocalActor>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LOCAL_ACTOR_COLUMNS} FROM actor WHERE blog_id = $1"
    )))
    .bind(blog_id)
    .fetch_optional(db)
    .await
}

pub async fn local_actor_by_iri(
    db: impl PgExecutor<'_>,
    iri: &str,
) -> sqlx::Result<Option<LocalActor>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LOCAL_ACTOR_COLUMNS} FROM actor WHERE iri = $1 AND blog_id IS NOT NULL"
    )))
    .bind(iri)
    .fetch_optional(db)
    .await
}

pub async fn unread_notification_count(
    db: impl PgExecutor<'_>,
    blog_id: Uuid,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM notification n JOIN post p ON p.id = n.post_id
         WHERE p.blog_id = $1 AND n.read IS NULL",
    )
    .bind(blog_id)
    .fetch_one(db)
    .await
}

/// Postgres rejects anything else in a uuid column, so route parameters are
/// checked first.
pub fn parse_uuid(value: &str) -> Option<Uuid> {
    // Only the hyphenated form, as the app writes them.
    (value.len() == 36)
        .then(|| Uuid::parse_str(value).ok())
        .flatten()
}
