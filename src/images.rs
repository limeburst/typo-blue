//! Images in posts: stored in R2, uploaded by the browser straight to a
//! signed link, and deleted with their posts.

use crate::App;
use crate::config::R2Config;
use rusty_s3::{Bucket, Credentials, S3Action as _, UrlStyle};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// The image types a post may carry, and the extension each is stored
/// under. The extension comes from here and never from the uploaded file's
/// name, so an upload cannot be stored as .html or .svg.
pub fn extension_for(content_type: &str) -> Option<&'static str> {
    match content_type {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

pub const MAX_IMAGE_SIZE: i64 = 10 * 1024 * 1024;

pub struct R2 {
    bucket: Bucket,
    credentials: Credentials,
    http: reqwest::Client,
}

impl R2 {
    pub fn new(config: &R2Config, http: reqwest::Client) -> anyhow::Result<Self> {
        Ok(Self {
            bucket: Bucket::new(
                config.endpoint.clone(),
                UrlStyle::Path,
                config.bucket.clone(),
                "auto",
            )?,
            credentials: Credentials::new(&config.access_key_id, &config.secret_access_key),
            http,
        })
    }

    /// A link the browser PUTs one image to. The type, the exact size and
    /// `If-None-Match: *` are signed, so R2 refuses a different type (HTML,
    /// say), a different size, or a second upload over the first; it lasts
    /// five minutes. The browser has to send the same headers.
    pub fn presigned_upload(&self, key: &str, content_type: &str, size: i64) -> String {
        let mut action = self.bucket.put_object(Some(&self.credentials), key);
        let headers = action.headers_mut();
        headers.insert("content-type", content_type.to_owned());
        headers.insert("content-length", size.to_string());
        headers.insert("if-none-match", "*");
        action.sign(Duration::from_secs(5 * 60)).to_string()
    }

    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), key)
            .sign(Duration::from_secs(60));
        let response = self.http.delete(url).send().await?;
        if !response.status().is_success() && response.status() != reqwest::StatusCode::NOT_FOUND {
            anyhow::bail!("R2 answered {}", response.status());
        }
        Ok(())
    }
}

/// Deletes the image rows of every post in these blogs, returning their R2
/// keys for [`delete_objects`] once the transaction has committed.
pub async fn delete_rows_for_blogs(
    tx: &mut Transaction<'_, Postgres>,
    blog_ids: &[Uuid],
) -> sqlx::Result<Vec<String>> {
    if blog_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        "DELETE FROM image WHERE id IN (
           SELECT pi.image_id FROM post_image pi JOIN post p ON p.id = pi.post_id
           WHERE p.blog_id = ANY($1)
         ) RETURNING key",
    )
    .bind(blog_ids)
    .fetch_all(&mut **tx)
    .await
}

/// Deletes objects from R2 after their rows are gone. A failure only leaves
/// an object nothing points to, so it is logged rather than returned.
pub async fn delete_objects(app: &App, keys: &[String]) {
    let Some(r2) = &app.r2 else {
        if !keys.is_empty() {
            tracing::warn!("R2 is not set up; leaving {} objects", keys.len());
        }
        return;
    };
    for key in keys {
        if let Err(error) = r2.delete(key).await {
            tracing::error!("deleting image {key} from R2: {error:#}");
        }
    }
}

/// Deletes images left behind for a day: uploads never confirmed, and
/// images whose post is gone.
pub async fn delete_abandoned(app: &App) -> anyhow::Result<usize> {
    let keys = abandoned(&app.db).await?;
    delete_objects(app, &keys).await;
    Ok(keys.len())
}

async fn abandoned(db: &PgPool) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "DELETE FROM image
         WHERE created_at < now() - interval '1 day'
           AND (status = 'pending'
                OR NOT EXISTS (SELECT 1 FROM post_image pi WHERE pi.image_id = image.id))
         RETURNING key",
    )
    .fetch_all(db)
    .await
}
