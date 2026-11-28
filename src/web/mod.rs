//! What a browser sees: pages rendered from templates, and the forms and
//! JSON endpoints behind them. Ojak answers ActivityPub requests before any
//! of these routes; a browser asking for an actor's or a note's IRI is
//! passed on here and redirected to the page.

mod account;
mod admin;
mod api;
mod blog;
mod owner;
mod site;

use crate::auth::Viewer;
use crate::{App, AppState};
use axum::Router;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use minijinja::{Value, context};
use serde::Serialize;

#[derive(Debug)]
pub enum Error {
    NotFound,
    SignInRequired,
    BadRequest(String),
    Redirect(String),
    Internal(anyhow::Error),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<minijinja::Error> for Error {
    fn from(error: minijinja::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "페이지를 찾을 수 없습니다."),
            Self::SignInRequired => return Redirect::to("/auth/signin").into_response(),
            Self::Redirect(to) => return Redirect::to(&to).into_response(),
            Self::BadRequest(message) => {
                return (StatusCode::BAD_REQUEST, error_page(&message)).into_response();
            }
            Self::Internal(error) => {
                tracing::error!("{error:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "알 수 없는 오류가 발생했습니다.",
                )
            }
        };
        (status, error_page(message)).into_response()
    }
}

/// A plain page for errors, which needs nothing from the database.
fn error_page(message: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>타이포 블루</title><link rel=\"stylesheet\" href=\"/static/style.css\"></head><body><div class=\"container\"><header class=\"logo\"><h1><a href=\"/\">typo <span class=\"blue\">blue</span></a></h1></header><main><p>{}</p><p><a class=\"blue\" href=\"/\">홈으로 돌아가기</a></p></main></div></body></html>",
        crate::text::escape_html(message)
    ))
}

/// A value for a template, from anything serde can serialize.
pub fn ser(value: impl Serialize) -> Value {
    Value::from(minijinja::value::Serde(value))
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

const FLASH_COOKIE: &str = "flash";

/// The viewer and the message left for them, for rendering a page.
pub struct Page {
    pub app: AppState,
    pub viewer: Viewer,
    flash: Option<String>,
}

impl FromRequestParts<AppState> for Page {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self> {
        let viewer = Viewer::from_request_parts(parts, app).await?;
        let flash = CookieJar::from_headers(&parts.headers)
            .get(FLASH_COOKIE)
            .and_then(|cookie| {
                percent_encoding::percent_decode_str(cookie.value())
                    .decode_utf8()
                    .ok()
                    .map(|s| s.into_owned())
            })
            .filter(|message| !message.is_empty());
        Ok(Page {
            app: app.clone(),
            viewer,
            flash,
        })
    }
}

#[derive(Serialize)]
struct ViewerContext {
    email: String,
    is_admin: bool,
    blogs: Vec<String>,
    masquerading: bool,
}

impl Page {
    /// The context every page has: who is viewing, their blogs for the
    /// header, and the message left for them.
    pub async fn base(&self) -> Result<Value> {
        let viewer = match &self.viewer.user {
            Some(user) => Some(ViewerContext {
                email: user.email.clone(),
                is_admin: user.is_admin,
                blogs: crate::db::blogs_of_user(&self.app.db, user.id)
                    .await?
                    .into_iter()
                    .map(|blog| blog.slug)
                    .collect(),
                masquerading: self.viewer.masquerading,
            }),
            None => None,
        };
        Ok(context! { viewer => ser(viewer), flash => self.flash.clone() })
    }

    pub async fn render(&self, name: &str, ctx: Value) -> Result<Response> {
        let base = self.base().await?;
        let html = self
            .app
            .templates
            .get_template(name)?
            .render(context! { ..ctx, ..base })?;
        Ok(Html(html).into_response())
    }

    pub async fn render_status(
        &self,
        status: StatusCode,
        name: &str,
        ctx: Value,
    ) -> Result<Response> {
        let mut response = self.render(name, ctx).await?;
        *response.status_mut() = status;
        Ok(response)
    }
}

/// A redirect that leaves a message to show on the next page.
pub fn flash_redirect(app: &App, to: &str, message: &str) -> Response {
    let value = percent_encoding::utf8_percent_encode(message, percent_encoding::NON_ALPHANUMERIC)
        .to_string();
    let mut cookie = Cookie::new(FLASH_COOKIE, value);
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_same_site(axum_extra::extract::cookie::SameSite::Lax);
    cookie.set_secure(app.config.secure_cookies);
    (CookieJar::new().add(cookie), Redirect::to(to)).into_response()
}

/// Once a page has shown the message left for it, it is forgotten.
async fn clear_flash(request: Request, next: Next) -> Response {
    let had_flash = CookieJar::from_headers(request.headers())
        .get(FLASH_COOKIE)
        .is_some();
    let mut response = next.run(request).await;
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    if had_flash && html && !response.status().is_redirection() {
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_static("flash=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"),
        );
    }
    response
}

/// Forms and JSON endpoints change things only for requests from the site
/// itself: a browser says where a request came from in `Origin`, or in
/// `Sec-Fetch-Site`. Cookies are `SameSite=Lax` too.
async fn same_origin(State(app): State<AppState>, request: Request, next: Next) -> Response {
    let unsafe_method = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    // Mail clients POST here from their own servers (RFC 8058).
    let exempt = request.uri().path() == "/api/unsubscribe";
    if unsafe_method && !exempt && !is_same_origin(&app, request.headers()) {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(request).await
}

fn is_same_origin(app: &App, headers: &HeaderMap) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let ours = app.config.site_url.origin().ascii_serialization();
        return origin == ours;
    }
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some(site) => site == "same-origin" || site == "none",
        // Neither header: not a browser, which carries no one's cookies.
        None => true,
    }
}

async fn static_file(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    let (body, content_type): (&'static [u8], &str) = match name.as_str() {
        "style.css" => (
            include_bytes!("../../static/style.css"),
            "text/css; charset=utf-8",
        ),
        "app.js" => (
            include_bytes!("../../static/app.js"),
            "text/javascript; charset=utf-8",
        ),
        "editor.js" => (
            include_bytes!("../../static/editor.js"),
            "text/javascript; charset=utf-8",
        ),
        "favicon.ico" => (include_bytes!("../../static/favicon.ico"), "image/x-icon"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

async fn not_found(page: Page) -> Result<Response> {
    page.render_status(
        StatusCode::NOT_FOUND,
        "error.html",
        context! {
            message => "페이지를 찾을 수 없습니다.",
        },
    )
    .await
}

pub fn router(app: AppState) -> Router {
    let pages = Router::new()
        .merge(site::routes())
        .merge(account::routes())
        .merge(admin::routes())
        .merge(api::routes())
        .merge(owner::routes())
        .merge(blog::routes())
        .route("/static/{name}", axum::routing::get(static_file))
        .route(
            "/favicon.ico",
            axum::routing::get(|| static_file(axum::extract::Path("favicon.ico".to_owned()))),
        )
        .fallback(not_found)
        .layer(middleware::from_fn(clear_flash))
        .layer(middleware::from_fn_with_state(app.clone(), same_origin))
        .with_state(app.clone());
    let federation = app.federation.clone();
    ojak_axum::wrap(pages, federation, move |_| Some(app.clone()))
}

/// The blog `@slug` names in a path segment, such as `@typo`.
pub fn slug_of(handle: &str) -> Option<&str> {
    handle.strip_prefix('@').filter(|slug| !slug.is_empty())
}

/// The viewer's own blog `@slug`, or a redirect home.
pub async fn owned_blog(page: &Page, handle: &str) -> Result<crate::db::Blog> {
    let Some(user) = &page.viewer.user else {
        return Err(Error::Redirect("/".to_owned()));
    };
    let slug = slug_of(handle).ok_or(Error::NotFound)?;
    let blog = crate::db::blog_by_slug(&page.app.db, slug)
        .await?
        .ok_or(Error::NotFound)?;
    if blog.user_id != user.id {
        return Err(Error::Redirect("/".to_owned()));
    }
    Ok(blog)
}

/// A JSON error, for the endpoints the editor calls.
pub fn json_error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(serde_json::json!({ "error": message }))).into_response()
}
