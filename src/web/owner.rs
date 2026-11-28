//! A blog's owner's pages: the posts and the editor, settings, subscribers,
//! the fediverse, notifications, the publishing calendar and analytics.
//! The editor saves through the JSON endpoints here.

use super::{Error, Page, Result, flash_redirect, json_error, owned_blog};
use crate::dates::{self, DateStyle};
use crate::db::{self, Blog, POST_COLUMNS, Post};
use crate::federation::outbox::{self, NoteAction};
use crate::{App, AppState};
use axum::Json;
use axum::Router;
use axum::extract::{Form, Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/{handle}/posts", get(posts))
        .route("/{handle}/posts/new", get(new_post))
        .route("/{handle}/posts/autosave", post(autosave))
        .route("/{handle}/posts/save", post(save))
        .route("/{handle}/posts/{post_id}/edit", get(edit_post))
        .route("/{handle}/posts/{post_id}/unpublish", post(unpublish))
        .route("/{handle}/posts/{post_id}/delete", post(delete_post))
        .route("/{handle}/posts/{post_id}/email", post(send_email))
        .route("/{handle}/settings", get(settings).post(save_settings))
        .route("/{handle}/settings/delete", post(delete_blog))
        .route("/{handle}/subscribers", get(subscribers))
        .route("/{handle}/fediverse", get(fediverse))
        .route("/{handle}/fediverse/enable", post(enable_federation))
        .route(
            "/{handle}/fediverse/disable",
            post(disable_federation_route),
        )
        .route("/{handle}/notifications", get(notifications))
        .route("/{handle}/notifications/read-all", post(read_all))
        .route("/{handle}/notifications/{id}/read", post(read_one))
        .route(
            "/{handle}/notifications/{id}/delete",
            post(delete_notification),
        )
        .route("/{handle}/calendar", get(calendar))
        .route("/{handle}/analytics", get(analytics))
}

/// What the owner's layout shows: the blog and the nav, with the current
/// page marked.
async fn owner_context(app: &App, blog: &Blog, current: &str) -> Result<Value> {
    let federated = db::actor_of_blog(&app.db, blog.id).await?.is_some();
    let unread = if federated {
        db::unread_notification_count(&app.db, blog.id).await?
    } else {
        0
    };
    let slug = &blog.slug;
    let mut nav = vec![
        ("posts", format!("/@{slug}/posts"), "글 목록".to_owned()),
        (
            "new",
            format!("/@{slug}/posts/new"),
            "새 글 쓰기".to_owned(),
        ),
        ("calendar", format!("/@{slug}/calendar"), "달력".to_owned()),
        (
            "subscribers",
            format!("/@{slug}/subscribers"),
            "구독자".to_owned(),
        ),
    ];
    if federated {
        let label = if unread > 0 {
            format!("알림 ({unread})")
        } else {
            "알림".to_owned()
        };
        nav.push(("notifications", format!("/@{slug}/notifications"), label));
    }
    nav.push((
        "fediverse",
        format!("/@{slug}/fediverse"),
        "연합우주".to_owned(),
    ));
    nav.push(("settings", format!("/@{slug}/settings"), "설정".to_owned()));
    nav.push(("home", format!("/@{slug}"), "블로그 보기".to_owned()));
    let nav: Vec<Value> = nav
        .into_iter()
        .map(|(key, href, label)| context! { href, label, current => key == current })
        .collect();
    Ok(context! {
        blog => context! {
            slug => blog.slug.clone(),
            name => blog.display_name(),
        },
        nav,
    })
}

async fn render_owner(
    page: &Page,
    blog: &Blog,
    current: &str,
    name: &str,
    ctx: Value,
) -> Result<Response> {
    let owner = owner_context(&page.app, blog, current).await?;
    page.render(name, context! { ..ctx, ..owner }).await
}

#[derive(Serialize)]
struct OwnerPostRow {
    title: String,
    edit_url: String,
    url: String,
    date: String,
    email_sent: bool,
}

fn owner_row(blog: &Blog, post: &Post) -> OwnerPostRow {
    let style = DateStyle {
        relative: true,
        time: true,
        ..DateStyle::default()
    };
    let date = match post.published {
        Some(published) => dates::format_date(post.first_published.unwrap_or(published), style),
        None => format!("{} 저장", dates::format_date(post.updated, style)),
    };
    OwnerPostRow {
        title: post.title_or_untitled(),
        edit_url: format!("/@{}/posts/{}/edit", blog.slug, post.id),
        url: format!("/@{}/{}", blog.slug, post.id),
        date,
        email_sent: post.email_sent.is_some(),
    }
}

async fn posts(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let all: Vec<Post> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post WHERE blog_id = $1 AND deleted IS NULL
         ORDER BY published DESC NULLS LAST, updated DESC"
    )))
    .bind(blog.id)
    .fetch_all(&page.app.db)
    .await?;
    let mut drafts: Vec<&Post> = all.iter().filter(|post| post.published.is_none()).collect();
    drafts.sort_by_key(|post| std::cmp::Reverse(post.updated));
    let drafts: Vec<_> = drafts
        .into_iter()
        .map(|post| owner_row(&blog, post))
        .collect();
    let published: Vec<_> = all
        .iter()
        .filter(|post| post.published.is_some())
        .map(|post| owner_row(&blog, post))
        .collect();
    render_owner(
        &page,
        &blog,
        "posts",
        "owner/posts.html",
        context! { drafts => super::ser(&drafts), published => super::ser(&published) },
    )
    .await
}

async fn new_post(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let editor = context! {
        slug => blog.slug.clone(),
        post_id => Option::<String>::None,
        title => "",
        content => "",
        published => Option::<String>::None,
        published_label => Option::<String>::None,
        email_sent => false,
    };
    render_owner(
        &page,
        &blog,
        "new",
        "owner/editor.html",
        context! { heading => "새 글 쓰기", editor },
    )
    .await
}

async fn edit_post(
    page: Page,
    Path((handle, post_id)): Path<(String, String)>,
) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let id = db::parse_uuid(&post_id).ok_or(Error::NotFound)?;
    let post = db::live_post_of_blog(&page.app.db, blog.id, id)
        .await?
        .ok_or(Error::Redirect("/".to_owned()))?;
    let editor = context! {
        slug => blog.slug.clone(),
        post_id => post.id.to_string(),
        title => post.title.clone().unwrap_or_default(),
        content => post.content.clone().unwrap_or_default(),
        published => post.published.map(|d| d.to_rfc3339()),
        published_label => post.published.map(published_label),
        email_sent => post.email_sent.is_some(),
    };
    render_owner(
        &page,
        &blog,
        "edit",
        "owner/editor.html",
        context! { heading => "글 수정", editor },
    )
    .await
}

fn published_label(date: DateTime<Utc>) -> String {
    dates::format_date(
        date,
        DateStyle {
            relative: true,
            time: true,
            ..DateStyle::default()
        },
    )
}

/// The owner's blog, for a JSON endpoint: errors as JSON rather than pages.
async fn editor_blog(page: &Page, handle: &str) -> std::result::Result<Blog, Response> {
    match owned_blog(page, handle).await {
        Ok(blog) => Ok(blog),
        Err(Error::Internal(error)) => {
            tracing::error!("{error:#}");
            Err(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "알 수 없는 오류가 발생했습니다.",
            ))
        }
        Err(_) => Err(json_error(StatusCode::FORBIDDEN, "권한이 없습니다.")),
    }
}

async fn editor_post(app: &App, blog: &Blog, id: &str) -> std::result::Result<Post, Response> {
    let not_found = || json_error(StatusCode::NOT_FOUND, "글을 찾을 수 없습니다.");
    let id = db::parse_uuid(id).ok_or_else(not_found)?;
    match db::live_post_of_blog(&app.db, blog.id, id).await {
        Ok(Some(post)) => Ok(post),
        Ok(None) => Err(not_found()),
        Err(error) => Err(internal(error.into())),
    }
}

fn internal(error: anyhow::Error) -> Response {
    tracing::error!("{error:#}");
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "알 수 없는 오류가 발생했습니다.",
    )
}

/// Tells followers, logging a failure: the post is saved either way.
async fn federate(app: &App, blog: &Blog, post: &Post, action: NoteAction) {
    if let Err(error) = outbox::send_note(app, blog, post, action).await {
        tracing::error!("sending post {} to followers: {error:#}", post.id);
    }
}

#[derive(Deserialize)]
struct Autosave {
    post_id: Option<String>,
    title: String,
    content: String,
}

/// Saves a draft as it is typed, never a published post.
async fn autosave(page: Page, Path(handle): Path<String>, Json(body): Json<Autosave>) -> Response {
    let blog = match editor_blog(&page, &handle).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    let app = &page.app;
    let result = match body.post_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => {
            let post = match editor_post(app, &blog, id).await {
                Ok(post) => post,
                Err(response) => return response,
            };
            if post.published.is_some() {
                return json_error(
                    StatusCode::CONFLICT,
                    "이미 발행된 글은 자동저장할 수 없습니다.",
                );
            }
            sqlx::query("UPDATE post SET title = $2, content = $3, updated = now() WHERE id = $1 AND published IS NULL")
                .bind(post.id)
                .bind(&body.title)
                .bind(&body.content)
                .execute(&app.db)
                .await
                .map(|_| post.id)
        }
        None => insert_post(app, &blog, &body.title, &body.content, None).await,
    };
    match result {
        Ok(id) => Json(serde_json::json!({ "post_id": id })).into_response(),
        Err(error) => internal(error.into()),
    }
}

async fn insert_post(
    app: &App,
    blog: &Blog,
    title: &str,
    content: &str,
    published: Option<DateTime<Utc>>,
) -> sqlx::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO post (id, blog_id, title, content, published, first_published, updated)
         VALUES ($1, $2, $3, $4, $5, $5, now())",
    )
    .bind(id)
    .bind(blog.id)
    .bind(title)
    .bind(content)
    .bind(published)
    .execute(&app.db)
    .await?;
    Ok(id)
}

#[derive(Deserialize)]
struct Save {
    post_id: Option<String>,
    title: String,
    content: String,
    /// Published after saving: to publish a draft, or to keep a published
    /// post published. False saves it as a draft.
    publish: bool,
}

async fn save(page: Page, Path(handle): Path<String>, Json(body): Json<Save>) -> Response {
    let blog = match editor_blog(&page, &handle).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    let app = &page.app;
    let now = Utc::now();
    let published = body.publish.then_some(now);
    let (id, was_published) = match body.post_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => {
            let post = match editor_post(app, &blog, id).await {
                Ok(post) => post,
                Err(response) => return response,
            };
            let updated = sqlx::query(
                "UPDATE post SET title = $2, content = $3, published = $4, updated = now(),
                   first_published = COALESCE(first_published, $4)
                 WHERE id = $1",
            )
            .bind(post.id)
            .bind(&body.title)
            .bind(&body.content)
            .bind(published)
            .execute(&app.db)
            .await;
            if let Err(error) = updated {
                return internal(error.into());
            }
            (post.id, post.published.is_some())
        }
        None => match insert_post(app, &blog, &body.title, &body.content, published).await {
            Ok(id) => (id, false),
            Err(error) => return internal(error.into()),
        },
    };
    let post = match db::post_by_id(&app.db, id).await {
        Ok(Some(post)) => post,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "글을 찾을 수 없습니다."),
        Err(error) => return internal(error.into()),
    };
    let has_body = post.title.as_deref().is_some_and(|t| !t.is_empty())
        && post.content.as_deref().is_some_and(|c| !c.is_empty());
    if published.is_some() && has_body {
        let action = if was_published {
            NoteAction::Update
        } else {
            NoteAction::Create
        };
        federate(app, &blog, &post, action).await;
    } else if was_published && published.is_none() {
        // Unpublished by saving it as a draft.
        federate(app, &blog, &post, NoteAction::Delete).await;
    }
    Json(serde_json::json!({
        "post_id": post.id,
        "published": post.published.map(|d| d.to_rfc3339()),
        "published_label": post.published.map(published_label),
        "saved_at": dates::format_time(now),
        "message": format!(
            "{} {} 완료 ✅",
            dates::in_seoul(now).format("%Y년 %m월 %d일 %H시 %M분"),
            if body.publish && !was_published { "발행" } else { "저장" }
        ),
    }))
    .into_response()
}

async fn unpublish(page: Page, Path((handle, post_id)): Path<(String, String)>) -> Response {
    let blog = match editor_blog(&page, &handle).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    let app = &page.app;
    let post = match editor_post(app, &blog, &post_id).await {
        Ok(post) => post,
        Err(response) => return response,
    };
    if let Err(error) = sqlx::query("UPDATE post SET published = NULL WHERE id = $1")
        .bind(post.id)
        .execute(&app.db)
        .await
    {
        return internal(error.into());
    }
    if post.published.is_some() {
        federate(app, &blog, &post, NoteAction::Delete).await;
    }
    Json(serde_json::json!({ "message": "발행 취소 완료 ✅" })).into_response()
}

async fn delete_post(page: Page, Path((handle, post_id)): Path<(String, String)>) -> Response {
    let blog = match editor_blog(&page, &handle).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    let app = &page.app;
    let post = match editor_post(app, &blog, &post_id).await {
        Ok(post) => post,
        Err(response) => return response,
    };
    // The image rows and the post together, before R2, so that a failure
    // leaves everything in place.
    let deleted: anyhow::Result<Vec<String>> = async {
        let mut tx = app.db.begin().await?;
        let keys: Vec<String> = sqlx::query_scalar(
            "DELETE FROM image WHERE id IN (SELECT image_id FROM post_image WHERE post_id = $1)
             RETURNING key",
        )
        .bind(post.id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("UPDATE post SET title = NULL, content = NULL, deleted = now() WHERE id = $1")
            .bind(post.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(keys)
    }
    .await;
    let keys = match deleted {
        Ok(keys) => keys,
        Err(error) => return internal(error),
    };
    crate::images::delete_objects(app, &keys).await;
    if post.published.is_some() {
        federate(app, &blog, &post, NoteAction::Delete).await;
    }
    Json(serde_json::json!({ "message": "삭제되었습니다.", "redirect": format!("/@{}/posts", blog.slug) }))
        .into_response()
}

async fn send_email(page: Page, Path((handle, post_id)): Path<(String, String)>) -> Response {
    let blog = match editor_blog(&page, &handle).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    let app = &page.app;
    let post = match editor_post(app, &blog, &post_id).await {
        Ok(post) => post,
        Err(response) => return response,
    };
    match crate::email::queue_post_notification(app, blog.id, post.id).await {
        Ok(Ok(message)) => Json(serde_json::json!({ "message": message })).into_response(),
        Ok(Err(message)) => json_error(
            StatusCode::CONFLICT,
            &format!("이메일 발송 실패: {message}"),
        ),
        Err(error) => {
            tracing::error!("queueing the post's email: {error:#}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "이메일 발송 예약 중 오류가 발생했습니다.",
            )
        }
    }
}

async fn settings(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let post_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM post WHERE blog_id = $1 AND deleted IS NULL")
            .bind(blog.id)
            .fetch_one(&page.app.db)
            .await?;
    render_owner(
        &page,
        &blog,
        "settings",
        "owner/settings.html",
        context! {
            name => blog.name.clone().unwrap_or_default(),
            description => blog.description.clone().unwrap_or_default(),
            discoverable => blog.discoverable,
            post_count,
        },
    )
    .await
}

#[derive(Deserialize)]
struct Settings {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    discoverable: Option<String>,
}

async fn save_settings(
    page: Page,
    Path(handle): Path<String>,
    Form(form): Form<Settings>,
) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let app = &page.app;
    sqlx::query("UPDATE blog SET name = $2, description = $3, discoverable = $4, updated = now() WHERE id = $1")
        .bind(blog.id)
        .bind(form.name.trim())
        .bind(form.description.trim())
        .bind(form.discoverable.is_some())
        .execute(&app.db)
        .await?;
    if let Some(blog) = db::blog_by_id(&app.db, blog.id).await?
        && let Err(error) = outbox::send_actor_update(app, &blog).await
    {
        tracing::error!("sending the blog's profile to followers: {error:#}");
    }
    Ok(flash_redirect(
        app,
        &format!("/@{}/settings", blog.slug),
        "블로그 정보가 수정되었습니다.",
    ))
}

#[derive(Deserialize)]
struct DeleteBlog {
    confirm: String,
}

async fn delete_blog(
    page: Page,
    Path(handle): Path<String>,
    Form(form): Form<DeleteBlog>,
) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let app = &page.app;
    if form.confirm.trim() != blog.slug {
        return Ok(flash_redirect(
            app,
            &format!("/@{}/settings", blog.slug),
            "블로그 이름을 정확히 입력해주세요.",
        ));
    }
    disable_federation(app, &blog).await;
    let mut tx = app.db.begin().await?;
    let keys = crate::images::delete_rows_for_blogs(&mut tx, &[blog.id]).await?;
    sqlx::query("DELETE FROM blog WHERE id = $1")
        .bind(blog.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::images::delete_objects(app, &keys).await;
    Ok(flash_redirect(app, "/account", "블로그가 삭제되었습니다."))
}

#[derive(sqlx::FromRow)]
struct SubscriberRow {
    email: String,
    created: DateTime<Utc>,
    sent: i64,
    opened: i64,
    failed: i64,
    last_sent: Option<DateTime<Utc>>,
}

async fn subscribers(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let db = &page.app.db;
    let rows: Vec<SubscriberRow> = sqlx::query_as(
        "SELECT s.email, s.created,
           count(q.id) AS sent,
           count(q.id) FILTER (WHERE q.opened_at IS NOT NULL) AS opened,
           count(q.id) FILTER (WHERE q.status = 'failed') AS failed,
           max(q.sent_at) AS last_sent
         FROM mailing_list_subscription s
         LEFT JOIN email_queue q ON q.subscriber_email = s.email AND q.blog_id = s.blog_id
         WHERE s.blog_id = $1 AND s.confirmed_at IS NOT NULL
         GROUP BY s.id ORDER BY s.created DESC",
    )
    .bind(blog.id)
    .fetch_all(db)
    .await?;
    // Signed up but not confirmed, who get no posts until they confirm.
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mailing_list_subscription WHERE blog_id = $1 AND confirmed_at IS NULL",
    )
    .bind(blog.id)
    .fetch_one(db)
    .await?;
    let total_sent: i64 = rows.iter().map(|row| row.sent).sum();
    let total_opened: i64 = rows.iter().map(|row| row.opened).sum();
    let open_rate = if total_sent > 0 {
        (total_opened * 100 + total_sent / 2) / total_sent
    } else {
        0
    };
    let relative = DateStyle {
        relative: true,
        ..DateStyle::default()
    };
    let relative_time = DateStyle {
        relative: true,
        time: true,
        ..DateStyle::default()
    };
    let subscribers: Vec<Value> = rows
        .iter()
        .map(|row| {
            context! {
                email => row.email.clone(),
                since => dates::format_date(row.created, relative),
                sent => row.sent,
                opened => row.opened,
                failed => row.failed,
                last_sent => row.last_sent.map(|d| dates::format_date(d, relative_time)),
            }
        })
        .collect();
    render_owner(
        &page,
        &blog,
        "subscribers",
        "owner/subscribers.html",
        context! {
            subscribers,
            pending,
            total_sent,
            open_rate,
        },
    )
    .await
}

#[derive(sqlx::FromRow)]
struct FollowerRow {
    name: Option<String>,
    handle: String,
    url: Option<String>,
    iri: String,
    accepted: Option<DateTime<Utc>>,
}

async fn fediverse(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let app = &page.app;
    let actor = db::actor_of_blog(&app.db, blog.id).await?;
    let followers: Vec<Value> = match &actor {
        Some(actor) => sqlx::query_as::<_, FollowerRow>(
            "SELECT a.name, a.handle, a.url, a.iri, f.accepted
             FROM following f JOIN actor a ON a.id = f.follower_id
             WHERE f.followee_id = $1 AND f.accepted IS NOT NULL ORDER BY f.accepted DESC",
        )
        .bind(actor.id)
        .fetch_all(&app.db)
        .await?
        .into_iter()
        .map(|row| {
            context! {
                name => row.name.filter(|n| !n.is_empty()),
                handle => row.handle,
                url => row.url.unwrap_or(row.iri),
                since => row.accepted.map(|d| dates::format_date(d, DateStyle { relative: true, ..DateStyle::default() })),
            }
        })
        .collect(),
        None => Vec::new(),
    };
    let profile = actor.as_ref().map(|actor| {
        context! {
            handle => actor.handle.clone(),
            iri => actor.iri.clone(),
            name => actor.name.clone(),
            summary => actor.bio_html.clone(),
        }
    });
    render_owner(
        &page,
        &blog,
        "fediverse",
        "owner/fediverse.html",
        context! { profile, followers },
    )
    .await
}

async fn enable_federation(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let app = &page.app;
    let to = format!("/@{}/fediverse", blog.slug);
    match crate::federation::actors::get_or_create(app, &blog).await {
        Ok(_) => Ok(flash_redirect(app, &to, "연합우주에 연결되었습니다.")),
        Err(error) => {
            tracing::error!("creating the blog's actor: {error:#}");
            Ok(flash_redirect(app, &to, "연합우주 연결에 실패했습니다."))
        }
    }
}

/// Takes the blog off the fediverse: tells its followers the actor is gone,
/// then deletes the actor and who follows it. Failures are logged; the blog
/// leaves either way.
pub async fn disable_federation(app: &App, blog: &Blog) -> bool {
    let result: anyhow::Result<bool> = async {
        let Some(actor) = db::actor_of_blog(&app.db, blog.id).await? else {
            return Ok(false);
        };
        if let Err(error) = outbox::send_actor_delete(app, &actor).await {
            tracing::error!("sending the actor's Delete: {error:#}");
        }
        sqlx::query("DELETE FROM following WHERE followee_id = $1 OR follower_id = $1")
            .bind(actor.id)
            .execute(&app.db)
            .await?;
        sqlx::query("DELETE FROM actor WHERE id = $1")
            .bind(actor.id)
            .execute(&app.db)
            .await?;
        Ok(true)
    }
    .await;
    result.unwrap_or_else(|error| {
        tracing::error!("disabling federation for @{}: {error:#}", blog.slug);
        false
    })
}

async fn disable_federation_route(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let app = &page.app;
    let message = if disable_federation(app, &blog).await {
        "연합우주 기능이 성공적으로 비활성화되었습니다."
    } else {
        "연합우주 비활성화에 실패했습니다."
    };
    Ok(flash_redirect(
        app,
        &format!("/@{}/fediverse", blog.slug),
        message,
    ))
}

#[derive(sqlx::FromRow)]
struct NotificationRow {
    id: Uuid,
    #[sqlx(rename = "type")]
    kind: String,
    content: Option<String>,
    url: Option<String>,
    read: Option<DateTime<Utc>>,
    created: DateTime<Utc>,
    post_id: Uuid,
    post_title: Option<String>,
    actor_name: Option<String>,
    actor_username: String,
    actor_handle: String,
}

async fn notifications(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let rows: Vec<NotificationRow> = sqlx::query_as(
        "SELECT n.id, n.type::text AS type, n.content, n.url, n.read, n.created, n.post_id,
           p.title AS post_title, a.name AS actor_name, a.username AS actor_username,
           a.handle AS actor_handle
         FROM notification n JOIN actor a ON a.id = n.actor_id JOIN post p ON p.id = n.post_id
         WHERE p.blog_id = $1 ORDER BY n.created DESC LIMIT 50",
    )
    .bind(blog.id)
    .fetch_all(&page.app.db)
    .await?;
    let unread = rows.iter().filter(|row| row.read.is_none()).count();
    let mut groups: Vec<(String, DateTime<Utc>, Vec<Value>)> = Vec::new();
    for row in rows {
        let day = dates::format_iso_day(row.created);
        let label = match row.kind.as_str() {
            "mention" => "멘션".to_owned(),
            "reply" => "답글".to_owned(),
            "quote" => "인용".to_owned(),
            "announce" => "공유".to_owned(),
            "like" => "좋아요 ♥️".to_owned(),
            "emoji_react" => format!("리액션 {}", row.content.clone().unwrap_or_default()),
            _ => "알림".to_owned(),
        };
        let show_content = !matches!(row.kind.as_str(), "emoji_react" | "like" | "announce");
        let item = context! {
            id => row.id.to_string(),
            label,
            read => row.read.is_some(),
            actor => row.actor_name.filter(|n| !n.is_empty()).unwrap_or(row.actor_username),
            handle => row.actor_handle,
            time => dates::format_time(row.created),
            reply_url => if row.kind == "reply" { row.url.clone() } else { None },
            post_url => format!("/@{}/{}", blog.slug, row.post_id),
            post_title => row.post_title.filter(|t| !t.is_empty()).unwrap_or_else(|| "무제".to_owned()),
            content => if show_content {
                row.content.as_deref().map(crate::text::sanitize_remote_html)
            } else {
                None
            },
        };
        match groups.last_mut() {
            Some((key, _, items)) if *key == day => items.push(item),
            _ => groups.push((day, row.created, vec![item])),
        }
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(_, date, items)| {
            let (relative, label) = dates::day_label(date);
            context! { relative, label, items }
        })
        .collect();
    render_owner(
        &page,
        &blog,
        "notifications",
        "owner/notifications.html",
        context! { groups, unread },
    )
    .await
}

async fn read_all(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    sqlx::query(
        "UPDATE notification SET read = now(), updated = now()
         WHERE read IS NULL AND post_id IN (SELECT id FROM post WHERE blog_id = $1)",
    )
    .bind(blog.id)
    .execute(&page.app.db)
    .await?;
    Ok(Redirect::to(&format!("/@{}/notifications", blog.slug)).into_response())
}

async fn read_one(page: Page, Path((handle, id)): Path<(String, String)>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    if let Some(id) = db::parse_uuid(&id) {
        sqlx::query(
            "UPDATE notification SET read = now(), updated = now()
             WHERE id = $1 AND post_id IN (SELECT id FROM post WHERE blog_id = $2)",
        )
        .bind(id)
        .bind(blog.id)
        .execute(&page.app.db)
        .await?;
    }
    Ok(Redirect::to(&format!("/@{}/notifications", blog.slug)).into_response())
}

async fn delete_notification(
    page: Page,
    Path((handle, id)): Path<(String, String)>,
) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    if let Some(id) = db::parse_uuid(&id) {
        sqlx::query("DELETE FROM notification WHERE id = $1 AND post_id IN (SELECT id FROM post WHERE blog_id = $2)")
            .bind(id)
            .bind(blog.id)
            .execute(&page.app.db)
            .await?;
    }
    Ok(Redirect::to(&format!("/@{}/notifications", blog.slug)).into_response())
}

#[derive(Deserialize)]
struct CalendarQuery {
    month: Option<String>,
    day: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

#[derive(sqlx::FromRow)]
struct CalendarPost {
    id: Uuid,
    title: Option<String>,
    first_published: DateTime<Utc>,
}

fn parse_day(value: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value?, "%Y-%m-%d").ok()
}

fn ko_day(day: NaiveDate) -> String {
    format!("{}년 {}월 {}일", day.year(), day.month(), day.day())
}

/// The longest run of consecutive days, and the run that reaches today or
/// yesterday.
fn streaks(days: &BTreeSet<NaiveDate>, today: NaiveDate) -> (i64, i64) {
    let mut longest = 0;
    let mut run = 0;
    let mut previous: Option<NaiveDate> = None;
    for &day in days {
        run = match previous {
            Some(p) if day - p == Duration::days(1) => run + 1,
            _ => 1,
        };
        longest = longest.max(run);
        previous = Some(day);
    }
    let mut current = 0;
    let mut day = if days.contains(&today) {
        today
    } else {
        today - Duration::days(1)
    };
    while days.contains(&day) {
        current += 1;
        day -= Duration::days(1);
    }
    (longest, current)
}

/// The publishing calendar: a month of days marked by what was published,
/// and the posts of a chosen day or range of days.
async fn calendar(
    page: Page,
    Path(handle): Path<String>,
    Query(q): Query<CalendarQuery>,
) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let posts: Vec<CalendarPost> = sqlx::query_as(
        "SELECT id, title, first_published FROM post
         WHERE blog_id = $1 AND deleted IS NULL AND published IS NOT NULL
           AND first_published IS NOT NULL
         ORDER BY first_published DESC",
    )
    .bind(blog.id)
    .fetch_all(&page.app.db)
    .await?;
    let today = dates::seoul_day(Utc::now());
    let mut by_day: BTreeMap<NaiveDate, usize> = BTreeMap::new();
    for post in &posts {
        *by_day
            .entry(dates::seoul_day(post.first_published))
            .or_default() += 1;
    }
    let days: BTreeSet<NaiveDate> = by_day.keys().copied().collect();
    let (longest, current) = streaks(&days, today);

    let selected_day = parse_day(q.day.as_deref());
    let range = match (parse_day(q.from.as_deref()), parse_day(q.to.as_deref())) {
        (Some(a), Some(b)) => Some((a.min(b), a.max(b))),
        (Some(a), None) => Some((a, a)),
        _ => None,
    };
    let month_start = q
        .month
        .as_deref()
        .and_then(|m| NaiveDate::parse_from_str(&format!("{m}-01"), "%Y-%m-%d").ok())
        .or_else(|| {
            selected_day
                .or(range.map(|r| r.0))
                .and_then(|d| d.with_day(1))
        })
        .unwrap_or_else(|| today.with_day(1).expect("the first exists"));
    let next_month = month_start
        .checked_add_months(chrono::Months::new(1))
        .expect("a next month");
    let previous_month = month_start
        .checked_sub_months(chrono::Months::new(1))
        .expect("a previous month");
    let month_param = |d: NaiveDate| d.format("%Y-%m").to_string();

    // Weeks from Sunday, as the calendar the posts were written by reads.
    let mut weeks: Vec<Vec<Value>> = Vec::new();
    let lead = month_start.weekday().num_days_from_sunday() as i64;
    let mut day = month_start - Duration::days(lead);
    while day < next_month || weeks.last().is_some_and(|week| week.len() < 7) {
        if weeks.last().is_none_or(|week| week.len() == 7) {
            if day >= next_month {
                break;
            }
            weeks.push(Vec::new());
        }
        let in_month = day >= month_start && day < next_month;
        let selected =
            selected_day == Some(day) || range.is_some_and(|(a, b)| day >= a && day <= b);
        weeks.last_mut().expect("a week").push(context! {
            day => day.day(),
            in_month,
            count => by_day.get(&day).copied().unwrap_or(0),
            today => day == today,
            selected,
            href => format!("?month={}&day={}", month_param(month_start), day.format("%Y-%m-%d")),
        });
        day += Duration::days(1);
    }

    let this_month = posts
        .iter()
        .filter(|post| {
            let d = dates::seoul_day(post.first_published);
            d >= month_start && d < next_month
        })
        .count();
    let selection = selected_day.map(|d| (d, d)).or(range);
    let selected = selection.map(|(from, to)| {
        let chosen: Vec<&CalendarPost> = posts
            .iter()
            .filter(|post| {
                let d = dates::seoul_day(post.first_published);
                d >= from && d <= to
            })
            .collect();
        let is_range = selected_day.is_none();
        let span = (to - from).num_days() + 1;
        let active: BTreeSet<NaiveDate> = chosen.iter().map(|p| dates::seoul_day(p.first_published)).collect();
        let heading = if is_range {
            format!("{} ~ {}에 발행된 글", ko_day(from), ko_day(to))
        } else {
            format!("{} {}에 발행된 글", ko_day(from), dates::weekday_ko(from))
        };
        context! {
            heading,
            is_range,
            summary => is_range.then(|| format!(
                "{span}일간 {}개 · 하루 평균 {:.1}개 · 활성일 {}일",
                chosen.len(),
                chosen.len() as f64 / span as f64,
                active.len()
            )),
            posts => chosen.iter().map(|post| context! {
                title => post.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "무제".to_owned()),
                edit_url => format!("/@{}/posts/{}/edit", blog.slug, post.id),
                url => format!("/@{}/{}", blog.slug, post.id),
                time => if is_range {
                    dates::in_seoul(post.first_published).format("%-m월 %-d일 %H:%M").to_string()
                } else {
                    dates::format_time(post.first_published)
                },
            }).collect::<Vec<_>>(),
        }
    });
    render_owner(
        &page,
        &blog,
        "calendar",
        "owner/calendar.html",
        context! {
            month_label => format!("{}년 {}월", month_start.year(), month_start.month()),
            month => month_param(month_start),
            previous => month_param(previous_month),
            next => month_param(next_month),
            current_month => month_param(today),
            weekdays => ["일", "월", "화", "수", "목", "금", "토"],
            weeks,
            stats => context! {
                this_month,
                total => posts.len(),
                days => days.len(),
                longest,
                current,
            },
            from => range.map(|r| r.0.format("%Y-%m-%d").to_string()),
            to => range.map(|r| r.1.format("%Y-%m-%d").to_string()),
            selected,
        },
    )
    .await
}

#[derive(sqlx::FromRow)]
struct DayVisits {
    day: NaiveDate,
    visits: i64,
    unique_visitors: i64,
}

#[derive(sqlx::FromRow)]
struct PostPerformance {
    id: Uuid,
    title: Option<String>,
    first_published: Option<DateTime<Utc>>,
    views: i64,
    emails_sent: i64,
    emails_opened: i64,
}

#[derive(sqlx::FromRow)]
struct DayEmails {
    day: NaiveDate,
    sent: i64,
    opened: i64,
    clicked: i64,
}

fn percentage(part: i64, whole: i64) -> String {
    if whole == 0 {
        "0%".to_owned()
    } else {
        format!("{:.1}%", part as f64 * 100.0 / whole as f64)
    }
}

fn short_day(day: NaiveDate) -> String {
    format!("{} ({})", day.format("%m/%d"), dates::weekday_ko(day))
}

async fn analytics(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = owned_blog(&page, &handle).await?;
    let db = &page.app.db;
    let (visits, unique_visitors): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT ip_address) FROM page_views WHERE blog_id = $1",
    )
    .bind(blog.id)
    .fetch_one(db)
    .await?;
    let (total_posts, published_posts): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE published IS NOT NULL)
         FROM post WHERE blog_id = $1 AND deleted IS NULL",
    )
    .bind(blog.id)
    .fetch_one(db)
    .await?;
    let subscribers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mailing_list_subscription WHERE blog_id = $1 AND confirmed_at IS NOT NULL",
    )
    .bind(blog.id)
    .fetch_one(db)
    .await?;
    let (emails_sent, emails_opened): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'completed'), count(*) FILTER (WHERE opened_at IS NOT NULL)
         FROM email_queue WHERE blog_id = $1",
    )
    .bind(blog.id)
    .fetch_one(db)
    .await?;
    let fediverse = match db::actor_of_blog(db, blog.id).await? {
        Some(actor) => {
            let (followers, following): (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE followee_id = $1), count(*) FILTER (WHERE follower_id = $1)
                 FROM following WHERE accepted IS NOT NULL AND (followee_id = $1 OR follower_id = $1)",
            )
            .bind(actor.id)
            .fetch_one(db)
            .await?;
            let (total, unread, likes, shares, replies): (i64, i64, i64, i64, i64) = sqlx::query_as(
                "SELECT count(*), count(*) FILTER (WHERE n.read IS NULL),
                   count(*) FILTER (WHERE n.type = 'like'), count(*) FILTER (WHERE n.type = 'announce'),
                   count(*) FILTER (WHERE n.type = 'reply')
                 FROM notification n JOIN post p ON p.id = n.post_id WHERE p.blog_id = $1",
            )
            .bind(blog.id)
            .fetch_one(db)
            .await?;
            (followers > 0 || following > 0 || total > 0).then(|| {
                context! {
                    followers, following, total, unread, likes, shares,
                    interactions => likes + shares + replies,
                }
            })
        }
        None => None,
    };
    let trends: Vec<DayVisits> = sqlx::query_as(
        "SELECT (created_at AT TIME ZONE 'Asia/Seoul')::date AS day, count(*) AS visits,
           count(DISTINCT ip_address) AS unique_visitors
         FROM page_views WHERE blog_id = $1 AND created_at > now() - interval '30 days'
         GROUP BY 1 ORDER BY 1 DESC LIMIT 10",
    )
    .bind(blog.id)
    .fetch_all(db)
    .await?;
    let trends: Vec<Value> = trends
        .iter()
        .rev()
        .map(|t| context! {
            day => short_day(t.day),
            visits => t.visits,
            unique_visitors => t.unique_visitors,
            ratio => if t.unique_visitors > 0 { format!("{:.1}", t.visits as f64 / t.unique_visitors as f64) } else { "0".to_owned() },
        })
        .collect();
    let performance: Vec<PostPerformance> = sqlx::query_as(
        "SELECT p.id, p.title, p.first_published,
           (SELECT count(*) FROM page_views v WHERE v.post_id = p.id) AS views,
           (SELECT count(*) FROM email_queue q WHERE q.post_id = p.id AND q.status = 'completed') AS emails_sent,
           (SELECT count(*) FROM email_queue q WHERE q.post_id = p.id AND q.opened_at IS NOT NULL) AS emails_opened
         FROM post p WHERE p.blog_id = $1 AND p.deleted IS NULL AND p.published IS NOT NULL
         ORDER BY views DESC, p.first_published DESC LIMIT 20",
    )
    .bind(blog.id)
    .fetch_all(db)
    .await?;
    let performance: Vec<Value> = performance
        .iter()
        .map(|p| context! {
            title => p.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "무제".to_owned()),
            url => format!("/@{}/{}", blog.slug, p.id),
            date => p.first_published.map(dates::format_iso_day),
            views => p.views,
            emails_sent => p.emails_sent,
            emails_opened => p.emails_opened,
            open_rate => percentage(p.emails_opened, p.emails_sent),
        })
        .collect();
    let emails: Vec<DayEmails> = sqlx::query_as(
        "SELECT (sent_at AT TIME ZONE 'Asia/Seoul')::date AS day, count(*) AS sent,
           count(*) FILTER (WHERE opened_at IS NOT NULL) AS opened,
           count(*) FILTER (WHERE clicked_at IS NOT NULL) AS clicked
         FROM email_queue WHERE blog_id = $1 AND sent_at > now() - interval '30 days'
         GROUP BY 1 ORDER BY 1 DESC",
    )
    .bind(blog.id)
    .fetch_all(db)
    .await?;
    let email_sent: i64 = emails.iter().map(|d| d.sent).sum();
    let email_opened: i64 = emails.iter().map(|d| d.opened).sum();
    let email_clicked: i64 = emails.iter().map(|d| d.clicked).sum();
    let email_days: Vec<Value> = emails
        .iter()
        .take(10)
        .rev()
        .map(|d| {
            context! {
                day => short_day(d.day),
                sent => d.sent,
                opened => d.opened,
                clicked => d.clicked,
                open_rate => percentage(d.opened, d.sent),
                click_rate => percentage(d.clicked, d.sent),
            }
        })
        .collect();
    render_owner(
        &page,
        &blog,
        "analytics",
        "owner/analytics.html",
        context! {
            overview => context! {
                visits, unique_visitors, total_posts, published_posts, subscribers,
                emails_sent, emails_opened,
                open_rate => percentage(emails_opened, emails_sent),
            },
            fediverse,
            trends,
            performance,
            email => context! {
                sent => email_sent,
                clicked => email_clicked,
                open_rate => percentage(email_opened, email_sent),
                click_rate => percentage(email_clicked, email_sent),
                days => email_days,
            },
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaks_count_runs_of_days() {
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let days: BTreeSet<_> = [
            "2026-01-01",
            "2026-01-02",
            "2026-01-03",
            "2026-01-10",
            "2026-01-11",
        ]
        .into_iter()
        .map(d)
        .collect();
        assert_eq!(streaks(&days, d("2026-01-11")), (3, 2));
        assert_eq!(streaks(&days, d("2026-01-12")), (3, 2));
        assert_eq!(streaks(&days, d("2026-01-13")), (3, 0));
    }
}
