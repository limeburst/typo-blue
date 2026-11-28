//! A blog's public pages: its posts, a post, its Atom feed, and the ways to
//! follow it.

use super::{Error, Page, Result, slug_of};
use crate::App;
use crate::AppState;
use crate::dates::{self, DateStyle};
use crate::db::{self, Blog, POST_COLUMNS, Post};
use axum::Router;
use axum::extract::{Form, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{Duration, Utc};
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/{handle}", get(home))
        .route("/{handle}/feed.xml", get(feed))
        .route("/{handle}/subscribe", get(subscribe_page).post(subscribe))
        .route("/{handle}/{post_id}", get(post))
}

async fn find_blog(app: &App, handle: &str) -> Result<Blog> {
    let slug = slug_of(handle).ok_or(Error::NotFound)?;
    db::blog_by_slug(&app.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

/// What the blog's layout shows: its name and description, the footer, and
/// the links to its feed and its actor.
pub async fn blog_context(app: &App, blog: &Blog) -> Result<Value> {
    let actor = db::actor_of_blog(&app.db, blog.id).await?;
    Ok(context! {
        blog => context! {
            id => blog.id.to_string(),
            slug => blog.slug.clone(),
            name => blog.display_name(),
            description => blog.description.clone(),
            visitor_count => blog.visitor_count,
        },
        actor_iri => actor.as_ref().map(|actor| actor.iri.clone()),
    })
}

#[derive(Serialize)]
pub struct PostRow {
    url: String,
    title: String,
    draft: bool,
    date: String,
}

#[derive(Serialize)]
pub struct Year {
    year: String,
    posts: Vec<PostRow>,
}

/// Posts under a heading for each year: a blog rarely posts twice in a day.
pub fn by_year(blog: &Blog, posts: &[Post]) -> Vec<Year> {
    let mut years: Vec<Year> = Vec::new();
    for post in posts {
        let date = post.list_date();
        let year = dates::seoul_day(date).format("%Y").to_string();
        let row = PostRow {
            url: format!("/@{}/{}", blog.slug, post.id),
            title: post.title_or_untitled(),
            draft: post.published.is_none(),
            date: dates::format_date(
                date,
                DateStyle {
                    year: Some(false),
                    ..DateStyle::default()
                },
            ),
        };
        match years.last_mut() {
            Some(last) if last.year == year => last.posts.push(row),
            _ => years.push(Year {
                year,
                posts: vec![row],
            }),
        }
    }
    years
}

async fn home(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let app = &page.app;
    let blog = find_blog(app, &handle).await?;
    let posts: Vec<Post> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post WHERE blog_id = $1 AND deleted IS NULL
           AND published IS NOT NULL ORDER BY first_published DESC NULLS LAST"
    )))
    .bind(blog.id)
    .fetch_all(&app.db)
    .await?;
    let is_owner = page.viewer.user_id() == Some(blog.user_id);
    let ctx = blog_context(app, &blog).await?;
    page.render(
        "blog/home.html",
        context! {
            years => super::ser(by_year(&blog, &posts)),
            is_owner,
            ..ctx
        },
    )
    .await
}

async fn post(page: Page, Path((handle, post_id)): Path<(String, String)>) -> Result<Response> {
    let app = &page.app;
    let blog = find_blog(app, &handle).await?;
    let id = db::parse_uuid(&post_id).ok_or(Error::NotFound)?;
    let post = db::live_post_of_blog(&app.db, blog.id, id)
        .await?
        .ok_or(Error::NotFound)?;
    let is_owner = page.viewer.user_id() == Some(blog.user_id);
    if post.published.is_none() && !is_owner {
        return Err(Error::NotFound);
    }
    let note_iri = match db::actor_of_blog(&app.db, blog.id).await? {
        Some(_) if post.published.is_some() => Some(
            app.federation
                .uris(app.config.federation_origin())
                .object_uri(crate::federation::NOTE, &[("id", &post.id.to_string())])
                .to_string(),
        ),
        _ => None,
    };
    let date = post
        .first_published
        .or(post.published)
        .unwrap_or(post.updated);
    let ctx = blog_context(app, &blog).await?;
    page.render("blog/post.html", context! {
        post => context! {
            id => post.id.to_string(),
            url => format!("/@{}/{}", blog.slug, post.id),
            title => post.title_or_untitled(),
            // Absolute, never 오늘: a permalink gets quoted elsewhere.
            date => dates::format_date(date, DateStyle { weekday: true, time: true, ..DateStyle::default() }),
            draft => post.published.is_none(),
            content => crate::text::sanitize_post_html(post.content.as_deref().unwrap_or("")),
            edit_url => format!("/@{}/posts/{}/edit", blog.slug, post.id),
        },
        description => match &blog.description {
            Some(d) if !d.is_empty() => format!("{} — {d}", blog.display_name()),
            _ => blog.display_name(),
        },
        note_iri,
        is_owner,
        ..ctx
    })
    .await
}

async fn feed(State(app): State<AppState>, Path(handle): Path<String>) -> Result<Response> {
    let blog = find_blog(&app, &handle).await?;
    let posts: Vec<Post> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POST_COLUMNS} FROM post WHERE blog_id = $1 AND deleted IS NULL
           AND published IS NOT NULL ORDER BY published DESC LIMIT 10"
    )))
    .bind(blog.id)
    .fetch_all(&app.db)
    .await?;
    let base = app
        .config
        .site_url
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    let entries: Vec<_> = posts
        .iter()
        .map(|post| {
            context! {
                title => post.title_or_untitled(),
                url => format!("{base}/@{}/{}", blog.slug, post.id),
                published => post.first_published.or(post.published).map(|d| d.to_rfc3339()),
                updated => post.updated.to_rfc3339(),
                content => crate::text::sanitize_post_html(post.content.as_deref().unwrap_or("")),
            }
        })
        .collect();
    let xml = app
        .templates
        .get_template("blog/feed.xml")?
        .render(context! {
            base,
            slug => blog.slug.clone(),
            title => blog.display_name(),
            subtitle => blog.description.clone().unwrap_or_default(),
            updated => posts.first().and_then(|post| post.published).map(|d| d.to_rfc3339()),
            entries,
        })?;
    Ok((
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        xml,
    )
        .into_response())
}

async fn subscribe_context(page: &Page, blog: &Blog) -> Result<Value> {
    let actor = db::actor_of_blog(&page.app.db, blog.id).await?;
    let handle = actor.map(|_| format!("@{}@{}", blog.slug, page.app.config.domain));
    let ctx = blog_context(&page.app, blog).await?;
    Ok(context! { fediverse_handle => handle, ..ctx })
}

async fn subscribe_page(page: Page, Path(handle): Path<String>) -> Result<Response> {
    let blog = find_blog(&page.app, &handle).await?;
    let ctx = subscribe_context(&page, &blog).await?;
    page.render("blog/subscribe.html", ctx).await
}

#[derive(Deserialize)]
struct Subscribe {
    email: String,
}

// Not sooner than this, so the form cannot flood someone's inbox.
const CONFIRMATION_RESEND_INTERVAL: Duration = Duration::hours(1);
const UNCONFIRMED_LIFETIME: Duration = Duration::days(7);

async fn subscribe(
    page: Page,
    Path(handle): Path<String>,
    Form(form): Form<Subscribe>,
) -> Result<Response> {
    let app = &page.app;
    let blog = find_blog(app, &handle).await?;
    let ctx = subscribe_context(&page, &blog).await?;
    let email = crate::text::normalize_email(&form.email);
    let (ok, message) = match subscribe_email(app, &blog, &email).await {
        Ok(result) => result,
        Err(error) => {
            tracing::error!("subscribing: {error:#}");
            (false, "구독 중 오류가 발생했습니다.")
        }
    };
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    page.render_status(
        status,
        "blog/subscribe.html",
        context! {
            email => if ok { String::new() } else { email },
            ok,
            message,
            ..ctx
        },
    )
    .await
}

async fn subscribe_email(
    app: &App,
    blog: &Blog,
    email: &str,
) -> anyhow::Result<(bool, &'static str)> {
    if !crate::text::is_valid_email(email) {
        return Ok((false, "올바른 이메일 주소가 아닙니다."));
    }
    sqlx::query(
        "DELETE FROM mailing_list_subscription WHERE confirmed_at IS NULL AND created < $1",
    )
    .bind(Utc::now() - UNCONFIRMED_LIFETIME)
    .execute(&app.db)
    .await?;
    sqlx::query(
        "INSERT INTO mailing_list_subscription (id, email, blog_id, unsubscribe_token)
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(email)
    .bind(blog.id)
    .bind(crate::text::random_string(32, crate::text::ALPHANUMERIC))
    .execute(&app.db)
    .await?;
    // The same answer whether or not the address was already subscribed, so
    // the form does not tell who subscribes to what.
    let message = "확인 메일을 보냈습니다. 메일의 링크를 눌러 구독을 완료해 주세요.";
    // Claims the right to send, so that two requests at once send one mail.
    let token: Option<String> = sqlx::query_scalar(
        "UPDATE mailing_list_subscription SET confirmation_sent_at = now()
         WHERE email = $1 AND blog_id = $2 AND confirmed_at IS NULL
           AND (confirmation_sent_at IS NULL OR confirmation_sent_at < $3)
         RETURNING unsubscribe_token",
    )
    .bind(email)
    .bind(blog.id)
    .bind(Utc::now() - CONFIRMATION_RESEND_INTERVAL)
    .fetch_optional(&app.db)
    .await?;
    if let Some(token) = token {
        crate::email::send_subscription_confirmation(app, email, &token, &blog.display_name())
            .await?;
    }
    Ok((true, message))
}
