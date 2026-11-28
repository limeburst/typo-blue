//! JSON and tracking endpoints: the editor's images, the links and pixel in
//! emails, page views, and one-click unsubscribing.

use super::json_error;
use crate::auth::Viewer;
use crate::images::{MAX_IMAGE_SIZE, extension_for};
use crate::{App, AppState};
use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use serde::Deserialize;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/images", get(list_images))
        .route("/api/images/upload-url", post(upload_url))
        .route("/api/images/confirm", post(confirm_image))
        .route("/api/images/{id}", delete(delete_image))
        .route("/api/email-click", get(email_click))
        .route("/api/email-open", get(email_open))
        .route("/api/track-page-view", post(track_page_view))
        .route("/api/unsubscribe", post(unsubscribe))
}

fn internal(error: impl Into<anyhow::Error>) -> Response {
    tracing::error!("{:#}", error.into());
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "알 수 없는 오류가 발생했습니다.",
    )
}

/// The post, if the viewer owns its blog.
async fn owned_post(app: &App, viewer: &Viewer, post_id: &str) -> Result<Uuid, Response> {
    let Some(user_id) = viewer.user_id() else {
        return Err(json_error(StatusCode::UNAUTHORIZED, "Unauthorized"));
    };
    let Some(post_id) = crate::db::parse_uuid(post_id) else {
        return Err(json_error(StatusCode::BAD_REQUEST, "Invalid postId"));
    };
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT b.user_id FROM post p JOIN blog b ON b.id = p.blog_id WHERE p.id = $1",
    )
    .bind(post_id)
    .fetch_optional(&app.db)
    .await
    .map_err(internal)?;
    match owner {
        None => Err(json_error(StatusCode::NOT_FOUND, "Post not found")),
        Some(owner) if owner != user_id => {
            Err(json_error(StatusCode::FORBIDDEN, "권한이 없습니다."))
        }
        Some(_) => Ok(post_id),
    }
}

#[derive(Deserialize)]
struct PostQuery {
    #[serde(rename = "postId")]
    post_id: String,
}

#[derive(sqlx::FromRow)]
struct ImageRow {
    id: Uuid,
    width: i32,
    height: i32,
    filename: String,
    key: String,
}

fn image_json(app: &App, image: &ImageRow) -> serde_json::Value {
    json!({
        "id": image.id,
        "url": app.config.image_url(&image.key),
        "width": image.width,
        "height": image.height,
        "filename": image.filename,
        "key": image.key,
    })
}

async fn list_images(
    State(app): State<AppState>,
    viewer: Viewer,
    Query(q): Query<PostQuery>,
) -> Response {
    let post_id = match owned_post(&app, &viewer, &q.post_id).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let images: Vec<ImageRow> = match sqlx::query_as(
        "SELECT i.id, i.width, i.height, i.filename, i.key FROM post_image pi
         JOIN image i ON i.id = pi.image_id
         WHERE pi.post_id = $1 AND i.deleted_at IS NULL AND i.status = 'completed'
         ORDER BY i.created_at",
    )
    .bind(post_id)
    .fetch_all(&app.db)
    .await
    {
        Ok(images) => images,
        Err(error) => return internal(error),
    };
    Json(
        images
            .iter()
            .map(|image| image_json(&app, image))
            .collect::<Vec<_>>(),
    )
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadUrl {
    post_id: String,
    filename: String,
    width: i64,
    height: i64,
    content_type: String,
    size: i64,
}

const MAX_DIMENSION: i64 = 50_000;
const MAX_FILENAME_LENGTH: usize = 255;

async fn upload_url(
    State(app): State<AppState>,
    viewer: Viewer,
    Json(body): Json<UploadUrl>,
) -> Response {
    let post_id = match owned_post(&app, &viewer, &body.post_id).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let dimension = |n: i64| n > 0 && n <= MAX_DIMENSION;
    if body.filename.is_empty() || !dimension(body.width) || !dimension(body.height) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Missing or invalid fields: filename, width, height",
        );
    }
    let Some(ext) = extension_for(&body.content_type) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Invalid file type. Only JPEG, PNG, WebP, and GIF are allowed.",
        );
    };
    // The link is signed for exactly this size, so R2 takes no bigger file.
    if body.size <= 0 || body.size > MAX_IMAGE_SIZE {
        return json_error(StatusCode::BAD_REQUEST, "File size exceeds 10MB limit");
    }
    let Some(r2) = &app.r2 else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "이미지 저장소가 설정되지 않았습니다.",
        );
    };
    let image_id = Uuid::new_v4();
    let id = image_id.to_string();
    let key = format!("images/{}/{id}.{ext}", &id[..2]);
    let filename: String = body.filename.chars().take(MAX_FILENAME_LENGTH).collect();
    // Pending, and tied to its post already, so that only the post's owner
    // can confirm it, and deleting the post, blog or account finds it.
    let inserted: anyhow::Result<()> = async {
        let mut tx = app.db.begin().await?;
        sqlx::query(
            "INSERT INTO image (id, width, height, filename, key, status) VALUES ($1, $2, $3, $4, $5, 'pending')",
        )
        .bind(image_id)
        .bind(body.width as i32)
        .bind(body.height as i32)
        .bind(&filename)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO post_image (post_id, image_id) VALUES ($1, $2)")
            .bind(post_id)
            .bind(image_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    if let Err(error) = inserted {
        return internal(error);
    }
    Json(json!({
        "presignedUrl": r2.presigned_upload(&key, &body.content_type, body.size),
        "imageId": image_id,
        "key": key,
        "publicUrl": app.config.image_url(&key),
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Confirm {
    image_id: String,
    post_id: String,
}

async fn confirm_image(
    State(app): State<AppState>,
    viewer: Viewer,
    Json(body): Json<Confirm>,
) -> Response {
    let post_id = match owned_post(&app, &viewer, &body.post_id).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(image_id) = crate::db::parse_uuid(&body.image_id) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid imageId");
    };
    // Only while pending, and only for the post it was made for.
    let image: Option<ImageRow> = match sqlx::query_as(
        "UPDATE image SET status = 'completed'
         WHERE id = $1 AND status = 'pending'
           AND EXISTS (SELECT 1 FROM post_image WHERE image_id = $1 AND post_id = $2)
         RETURNING id, width, height, filename, key",
    )
    .bind(image_id)
    .bind(post_id)
    .fetch_optional(&app.db)
    .await
    {
        Ok(image) => image,
        Err(error) => return internal(error),
    };
    match image {
        Some(image) => Json(image_json(&app, &image)).into_response(),
        None => json_error(
            StatusCode::NOT_FOUND,
            "Image not found or already confirmed",
        ),
    }
}

async fn delete_image(
    State(app): State<AppState>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    let Some(user_id) = viewer.user_id() else {
        return json_error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let Some(id) = crate::db::parse_uuid(&id) else {
        return json_error(StatusCode::NOT_FOUND, "Image not found");
    };
    let found: Option<(String, Uuid, Option<String>)> = match sqlx::query_as(
        "SELECT i.key, b.user_id, p.content FROM image i
         JOIN post_image pi ON pi.image_id = i.id JOIN post p ON p.id = pi.post_id
         JOIN blog b ON b.id = p.blog_id WHERE i.id = $1 LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&app.db)
    .await
    {
        Ok(found) => found,
        Err(error) => return internal(error),
    };
    let Some((key, owner, content)) = found else {
        return json_error(StatusCode::NOT_FOUND, "Image not found");
    };
    if owner != user_id {
        return json_error(StatusCode::FORBIDDEN, "권한이 없습니다.");
    }
    if content.is_some_and(|content| content.contains(&key)) {
        return json_error(
            StatusCode::CONFLICT,
            "본문에 들어 있는 이미지입니다. 본문에서 먼저 지운 뒤 저장해 주세요.",
        );
    }
    if let Err(error) = sqlx::query("DELETE FROM image WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await
    {
        return internal(error);
    }
    crate::images::delete_objects(&app, &[key]).await;
    Json(json!({ "success": true })).into_response()
}

#[derive(Deserialize)]
struct Click {
    id: Option<String>,
    url: Option<String>,
}

/// Counts a click on a post's link in an email, then follows it, only ever
/// to this site.
async fn email_click(State(app): State<AppState>, Query(q): Query<Click>) -> Response {
    let (Some(id), Some(url)) = (q.id, q.url) else {
        return json_error(StatusCode::BAD_REQUEST, "Missing required parameters");
    };
    let site = &app.config.site_url;
    let target = match site.join(&url) {
        Ok(target) if target.origin() == site.origin() => target,
        _ => return json_error(StatusCode::BAD_REQUEST, "Invalid url"),
    };
    if let Some(id) = crate::db::parse_uuid(&id)
        && let Err(error) = sqlx::query("UPDATE email_queue SET clicked_at = now() WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
    {
        tracing::error!("counting an email click: {error}");
    }
    Redirect::to(target.as_str()).into_response()
}

const PIXEL: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0xf8, 0x5f,
    0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[derive(Deserialize)]
struct Open {
    id: Option<String>,
}

async fn email_open(State(app): State<AppState>, Query(q): Query<Open>) -> Response {
    if let Some(id) = q.id.as_deref().and_then(crate::db::parse_uuid)
        && let Err(error) = sqlx::query("UPDATE email_queue SET opened_at = now() WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
    {
        tracing::error!("counting an email open: {error}");
    }
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-cache, no-store, must-revalidate"),
            (header::PRAGMA, "no-cache"),
            (header::EXPIRES, "0"),
        ],
        PIXEL,
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageView {
    blog_id: String,
    post_id: Option<String>,
    user_agent: Option<String>,
    referrer: Option<String>,
    path: String,
}

/// The visitor's address, as the proxies in front say, IPv4 written as
/// IPv6 the way the column has always held it.
fn visitor_ip(headers: &HeaderMap, peer: SocketAddr) -> String {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };
    let ip = header("cf-connecting-ip")
        .or_else(|| header("x-real-ip"))
        .or_else(|| {
            header("x-forwarded-for")
                .and_then(|v| v.split(',').next())
                .map(str::trim)
        })
        .and_then(|v| v.parse::<IpAddr>().ok())
        .unwrap_or(peer.ip());
    match ip {
        IpAddr::V4(v4) => format!("::ffff:{v4}"),
        IpAddr::V6(v6) => v6.to_string(),
    }
}

async fn track_page_view(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PageView>,
) -> Response {
    let Some(blog_id) = crate::db::parse_uuid(&body.blog_id) else {
        return json_error(StatusCode::BAD_REQUEST, "Missing required fields");
    };
    if body.path.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Missing required fields");
    }
    let post_id = body.post_id.as_deref().and_then(crate::db::parse_uuid);
    let ip = visitor_ip(&headers, peer);
    let recorded: sqlx::Result<()> = async {
        let inserted = sqlx::query(
            "INSERT INTO page_views (id, blog_id, post_id, ip_address, user_agent, referrer, path)
             SELECT $1, $2, $3, $4, $5, $6, $7 WHERE EXISTS (SELECT 1 FROM blog WHERE id = $2)",
        )
        .bind(Uuid::new_v4())
        .bind(blog_id)
        .bind(post_id)
        .bind(&ip)
        .bind(&body.user_agent)
        .bind(&body.referrer)
        .bind(&body.path)
        .execute(&app.db)
        .await;
        // A post_id that names no post: count the visit to the blog anyway.
        if inserted.is_err() && post_id.is_some() {
            tracing::debug!("page view with an unknown post");
        }
        sqlx::query("UPDATE blog SET visitor_count = visitor_count + 1 WHERE id = $1")
            .bind(blog_id)
            .execute(&app.db)
            .await?;
        Ok(())
    }
    .await;
    match recorded {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(error) => internal(error),
    }
}

#[derive(Deserialize)]
struct Token {
    token: Option<String>,
}

/// RFC 8058 one-click unsubscribing, POSTed by mail clients.
async fn unsubscribe(State(app): State<AppState>, Query(q): Query<Token>) -> Response {
    let Some(token) = q.token else {
        return json_error(StatusCode::BAD_REQUEST, "Missing token");
    };
    match super::site::delete_subscription(&app, &token).await {
        Ok(_) => StatusCode::OK.into_response(),
        Err(error) => internal(error),
    }
}
