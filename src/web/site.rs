//! The service's own pages: the front page, about, design, making a blog,
//! and confirming or ending a subscription.

use super::{Error, Page, Result};
use crate::AppState;
use crate::dates::{self, DateStyle};
use axum::Router;
use axum::extract::{Form, Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use minijinja::context;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(home))
        .route("/about", get(about))
        .route("/design", get(design))
        .route("/blogs/new", get(new_blog).post(create_blog))
        .route("/subscribe/confirm", get(confirm_page).post(confirm))
        .route("/unsubscribe", get(unsubscribe_page).post(unsubscribe))
        // Browsers asking for an ActivityPub IRI get its page.
        .route(
            "/ap/users/{slug}",
            get(|Path(slug): Path<String>| async move { Redirect::to(&format!("/@{slug}")) }),
        )
        .route("/ap/actors/{id}", get(actor_page))
        .route("/ap/notes/{id}", get(note_page))
}

#[derive(sqlx::FromRow)]
struct RecentPost {
    id: Uuid,
    title: Option<String>,
    first_published: DateTime<Utc>,
    content: Option<String>,
    slug: String,
    name: Option<String>,
}

#[derive(Serialize)]
struct RecentItem {
    url: String,
    title: String,
    blog_url: String,
    blog_name: String,
    date: String,
    preview: String,
}

#[derive(Serialize)]
struct GroupView<T> {
    relative: Option<&'static str>,
    label: String,
    month: bool,
    items: Vec<T>,
}

async fn home(page: Page) -> Result<Response> {
    let posts: Vec<RecentPost> = sqlx::query_as(
        "SELECT p.id, p.title, p.first_published, p.content, b.slug, b.name
         FROM post p JOIN blog b ON b.id = p.blog_id
         WHERE p.published IS NOT NULL AND p.deleted IS NULL AND b.discoverable
           AND p.first_published IS NOT NULL
         ORDER BY p.first_published DESC LIMIT 100",
    )
    .fetch_all(&page.app.db)
    .await?;
    let posts: Vec<(RecentPost, String)> = posts
        .into_iter()
        .filter_map(|post| {
            let preview = crate::text::preview(post.content.as_deref())?;
            Some((post, preview))
        })
        .collect();
    let groups: Vec<GroupView<RecentItem>> =
        dates::group_by_recency(posts, |(post, _)| post.first_published, 7)
            .into_iter()
            .map(|group| {
                let (relative, label) = if group.month {
                    (None, dates::format_month(group.date))
                } else {
                    dates::day_label(group.date)
                };
                GroupView {
                    relative,
                    label,
                    month: group.month,
                    items: group
                        .items
                        .into_iter()
                        .map(|(post, preview)| RecentItem {
                            url: format!("/@{}/{}", post.slug, post.id),
                            title: post
                                .title
                                .filter(|t| !t.is_empty())
                                .unwrap_or_else(|| "무제".into()),
                            blog_url: format!("/@{}", post.slug),
                            blog_name: post
                                .name
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| format!("@{}", post.slug)),
                            date: dates::format_date(
                                post.first_published,
                                DateStyle {
                                    year: Some(false),
                                    ..DateStyle::default()
                                },
                            ),
                            preview,
                        })
                        .collect(),
                }
            })
            .collect();
    let has_no_blog = match page.viewer.user_id() {
        Some(id) => crate::db::blogs_of_user(&page.app.db, id).await?.is_empty(),
        None => false,
    };
    page.render(
        "site/home.html",
        context! { groups => super::ser(&groups), has_no_blog },
    )
    .await
}

async fn about(page: Page) -> Result<Response> {
    page.render("site/about.html", context! {}).await
}

async fn design(page: Page) -> Result<Response> {
    page.render("site/design.html", context! {}).await
}

async fn new_blog(page: Page) -> Result<Response> {
    let Some(user) = &page.viewer.user else {
        return Err(Error::SignInRequired);
    };
    if let Some(blog) = crate::db::blogs_of_user(&page.app.db, user.id)
        .await?
        .first()
    {
        return Ok(Redirect::to(&format!("/@{}", blog.slug)).into_response());
    }
    page.render("site/blog_new.html", context! { slug => "" })
        .await
}

#[derive(Deserialize)]
struct NewBlog {
    slug: String,
}

async fn create_blog(page: Page, Form(form): Form<NewBlog>) -> Result<Response> {
    let Some(user) = &page.viewer.user else {
        return Err(Error::SignInRequired);
    };
    let db = &page.app.db;
    let error = |message: &str| {
        page.render(
            "site/blog_new.html",
            context! { slug => form.slug.clone(), error => message },
        )
    };
    // One blog per user, which the blog_user_id_key unique index also
    // enforces.
    if !crate::db::blogs_of_user(db, user.id).await?.is_empty() {
        return error("블로그는 하나만 만들 수 있습니다.").await;
    }
    let slug = form.slug.trim();
    let valid = (1..20).contains(&slug.len())
        && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return error("블로그 ID는 1자 이상 20자 이하의 영문, 숫자, 밑줄만 사용할 수 있습니다.")
            .await;
    }
    let slug = slug.to_lowercase();
    if crate::db::blog_by_slug(db, &slug).await?.is_some() {
        return error("이미 존재하는 블로그 ID입니다.").await;
    }
    let created =
        sqlx::query("INSERT INTO blog (id, slug, user_id, updated) VALUES ($1, $2, $3, now())")
            .bind(Uuid::new_v4())
            .bind(&slug)
            .bind(user.id)
            .execute(db)
            .await;
    if created.is_err() {
        return error("알 수 없는 오류가 발생했습니다.").await;
    }
    Ok(Redirect::to(&format!("/@{slug}")).into_response())
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct TokenForm {
    token: String,
}

/// The subscription a token is for, with its blog's name.
async fn subscription(page: &Page, token: Option<&str>) -> Result<Option<(String, String)>> {
    let Some(token) = token else { return Ok(None) };
    let found: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT s.email, b.slug, b.name FROM mailing_list_subscription s
         JOIN blog b ON b.id = s.blog_id WHERE s.unsubscribe_token = $1",
    )
    .bind(token)
    .fetch_optional(&page.app.db)
    .await?;
    Ok(found.map(|(email, slug, name)| {
        (
            email,
            name.filter(|n| !n.is_empty()).unwrap_or(format!("@{slug}")),
        )
    }))
}

async fn token_page(page: Page, token: Option<String>, confirm: bool) -> Result<Response> {
    let found = subscription(&page, token.as_deref()).await?;
    page.render(
        "site/subscription_token.html",
        context! {
            confirm,
            token,
            email => found.as_ref().map(|(email, _)| email.clone()),
            blog_name => found.as_ref().map(|(_, name)| name.clone()),
        },
    )
    .await
}

/// Mail scanners open the links in emails, so the link only shows a button,
/// and the button confirms.
async fn confirm_page(page: Page, Query(query): Query<TokenQuery>) -> Result<Response> {
    token_page(page, query.token, true).await
}

async fn confirm(page: Page, Form(form): Form<TokenForm>) -> Result<Response> {
    let db = &page.app.db;
    let confirmed = sqlx::query(
        "UPDATE mailing_list_subscription SET confirmed_at = now()
         WHERE unsubscribe_token = $1 AND confirmed_at IS NULL",
    )
    .bind(&form.token)
    .execute(db)
    .await?;
    let exists =
        confirmed.rows_affected() > 0 || subscription(&page, Some(&form.token)).await?.is_some();
    page.render("site/subscription_token.html", context! {
        confirm => true,
        done => exists,
        message => if exists { "구독이 확인되었습니다." } else { "유효하지 않거나 만료된 링크입니다." },
    })
    .await
}

async fn unsubscribe_page(page: Page, Query(query): Query<TokenQuery>) -> Result<Response> {
    token_page(page, query.token, false).await
}

pub async fn delete_subscription(app: &crate::App, token: &str) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM mailing_list_subscription WHERE unsubscribe_token = $1")
        .bind(token)
        .execute(&app.db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

async fn unsubscribe(page: Page, Form(form): Form<TokenForm>) -> Result<Response> {
    let done = delete_subscription(&page.app, &form.token).await?;
    page.render("site/subscription_token.html", context! {
        confirm => false,
        done,
        message => if done { "메일링 리스트 구독이 해지되었습니다." } else { "유효하지 않은 구독해지 링크입니다." },
    })
    .await
}

async fn actor_page(State(app): State<AppState>, Path(id): Path<String>) -> Result<Response> {
    let id = crate::db::parse_uuid(&id).ok_or(Error::NotFound)?;
    let slug: Option<String> = sqlx::query_scalar(
        "SELECT b.slug FROM actor a JOIN blog b ON b.id = a.blog_id WHERE a.id = $1",
    )
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    let slug = slug.ok_or(Error::NotFound)?;
    Ok(Redirect::to(&format!("/@{slug}")).into_response())
}

async fn note_page(State(app): State<AppState>, Path(id): Path<String>) -> Result<Response> {
    let id = crate::db::parse_uuid(&id).ok_or(Error::NotFound)?;
    let post = crate::db::published_post(&app.db, id)
        .await?
        .ok_or(Error::NotFound)?;
    let blog = crate::db::blog_by_id(&app.db, post.blog_id)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Redirect::to(&format!("/@{}/{}", blog.slug, post.id)).into_response())
}
