//! Actors in the `actor` table: blogs' own, made when a blog joins the
//! fediverse, and remote ones, kept as they interact with blogs.

use super::{BLOG, Kinds};
use crate::App;
use crate::db::{Blog, LocalActor};
use chrono::{DateTime, Utc};
use ojak::federation::Context;
use serde_json::{Map, Value};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

/// The blog's actor, made if it has none. A new actor's IRI is
/// `/ap/actors/{its uuid}`: its identity does not depend on the blog's
/// slug, and an actor deleted and made again is a new actor, as a server
/// that saw the old one deleted needs it to be.
pub async fn get_or_create(app: &App, blog: &Blog) -> anyhow::Result<LocalActor> {
    if let Some(actor) = crate::db::actor_of_blog(&app.db, blog.id).await? {
        return Ok(actor);
    }
    let (public, private) = tokio::task::spawn_blocking(super::keys::generate).await??;
    let id = Uuid::new_v4();
    let domain = &app.config.domain;
    let uris = app.federation.uris(app.config.federation_origin());
    let identifier = id.to_string();
    let kinds = Kinds::of(BLOG, &identifier);
    let iri = uris.actor_uri(BLOG, &identifier).to_string();
    sqlx::query("INSERT INTO instance (host, updated) VALUES ($1, now()) ON CONFLICT DO NOTHING")
        .bind(domain)
        .execute(&app.db)
        .await?;
    sqlx::query(
        "INSERT INTO actor (id, iri, type, username, instance_host, handle_host, blog_id, name,
           bio_html, automatically_approves_followers, inbox_url, shared_inbox_url,
           followers_url, url, public_key_pem, private_key_pem, published)
         VALUES ($1, $2, 'Person', $3, $4, $4, $5, $6, $7, true, $8, $9, $10, $11, $12, $13, now())",
    )
    .bind(id)
    .bind(&iri)
    .bind(&blog.slug)
    .bind(domain)
    .bind(blog.id)
    .bind(blog.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| blog.slug.clone()))
    .bind(&blog.description)
    .bind(uris.inbox_uri(kinds.actor, &identifier).as_str())
    .bind(uris.shared_inbox_uri().as_str())
    .bind(uris.collection_uri(kinds.followers, &identifier).as_str())
    .bind(app.config.url(&format!("/@{}", blog.slug)))
    .bind(public)
    .bind(private)
    .execute(&app.db)
    .await?;
    crate::db::actor_of_blog(&app.db, blog.id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the actor just made is gone"))
}

/// A remote actor's row, as far as the server needs it.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct RemoteActor {
    pub id: Uuid,
    pub inbox_url: String,
}

const ACTOR_TYPES: &[&str] = &["Person", "Service", "Group", "Application", "Organization"];

/// The URL a property gives: a string, a `Link` or object with `href` or
/// `url`, or the first of an array of those.
fn url_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(url_of),
        Value::Object(object) => object
            .get("href")
            .and_then(url_of)
            .or_else(|| object.get("url").and_then(url_of)),
        _ => None,
    }
}

fn str_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(str_of),
        _ => None,
    }
}

fn items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

fn date_of(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

/// The actor at `iri`, fetched and kept, or as kept when it was fetched in
/// the last hour. One of the server's own is read, not fetched. Fetches are
/// signed with `key`, for servers that require it.
pub async fn persist(
    ctx: &Context<crate::AppState>,
    iri: &Url,
    key: Option<&ojak::sig::SenderKey>,
) -> anyhow::Result<Option<RemoteActor>> {
    let app = ctx.data();
    let db = &app.db;
    let recent: Option<RemoteActor> = sqlx::query_as(
        "SELECT id, iri, inbox_url FROM actor
         WHERE iri = $1 AND (blog_id IS NOT NULL OR updated > now() - interval '1 hour')",
    )
    .bind(iri.as_str())
    .fetch_optional(db)
    .await?;
    if recent.is_some() {
        return Ok(recent);
    }
    let document = app.fetcher.lookup(iri, key).await?;
    let json = &document.json;
    if document.id != iri.as_str() {
        anyhow::bail!("{iri} is {}", document.id);
    }
    let kind = str_of(&json["type"]).unwrap_or_default();
    if !ACTOR_TYPES.contains(&kind.as_str()) {
        return Ok(None);
    }
    let Some(inbox) = str_of(&json["inbox"]) else {
        return Ok(None);
    };
    // With the port, as Fedify stored it (a URL's `host`).
    let host = iri[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
    let username = str_of(&json["preferredUsername"]).unwrap_or_else(|| {
        iri.path_segments()
            .and_then(|mut segments| segments.next_back().map(str::to_owned))
            .unwrap_or_default()
    });
    if username.is_empty() || username.contains('@') {
        return Ok(None);
    }
    persist_instance(app, &host).await?;

    let mut fields = Map::new();
    let mut tags = Map::new();
    let mut emojis = Map::new();
    for attachment in items(&json["attachment"]) {
        if attachment["type"] == "PropertyValue" {
            fields.insert(
                str_of(&attachment["name"]).unwrap_or_default(),
                Value::String(str_of(&attachment["value"]).unwrap_or_default()),
            );
        }
    }
    for tag in items(&json["tag"]) {
        match tag["type"].as_str() {
            Some("Hashtag") => {
                if let (Some(name), Some(href)) = (str_of(&tag["name"]), str_of(&tag["href"])) {
                    tags.insert(name.to_lowercase(), Value::String(href));
                }
            }
            Some("Emoji") => {
                if let (Some(name), Some(url)) = (str_of(&tag["name"]), url_of(&tag["icon"])) {
                    emojis.insert(name, Value::String(url));
                }
            }
            _ => {}
        }
    }
    let aliases: Vec<String> = items(&json["alsoKnownAs"])
        .into_iter()
        .filter_map(str_of)
        .collect();

    let actor: sqlx::Result<RemoteActor> = sqlx::query_as(
        "INSERT INTO actor (id, iri, type, username, instance_host, handle_host, name, bio_html,
           automatically_approves_followers, inbox_url, shared_inbox_url, followers_url,
           featured_url, avatar_url, header_url, field_htmls, emojis, tags, url, aliases,
           updated, published)
         VALUES ($1, $2, $3::actor_type, $4, $5, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
           $15, $16, $17, $18, $19, now(), $20)
         ON CONFLICT (iri) DO UPDATE SET
           type = EXCLUDED.type, username = EXCLUDED.username, name = EXCLUDED.name,
           bio_html = EXCLUDED.bio_html,
           automatically_approves_followers = EXCLUDED.automatically_approves_followers,
           inbox_url = EXCLUDED.inbox_url, shared_inbox_url = EXCLUDED.shared_inbox_url,
           followers_url = EXCLUDED.followers_url, featured_url = EXCLUDED.featured_url,
           avatar_url = EXCLUDED.avatar_url, header_url = EXCLUDED.header_url,
           field_htmls = EXCLUDED.field_htmls, emojis = EXCLUDED.emojis, tags = EXCLUDED.tags,
           url = EXCLUDED.url, aliases = EXCLUDED.aliases, updated = now(),
           published = EXCLUDED.published
         WHERE actor.blog_id IS NULL
         RETURNING id, iri, inbox_url",
    )
    .bind(Uuid::new_v4())
    .bind(iri.as_str())
    .bind(&kind)
    .bind(&username)
    .bind(&host)
    .bind(str_of(&json["name"]))
    .bind(str_of(&json["summary"]))
    .bind(json["manuallyApprovesFollowers"].as_bool() != Some(true))
    .bind(&inbox)
    .bind(str_of(&json["endpoints"]["sharedInbox"]))
    .bind(str_of(&json["followers"]))
    .bind(str_of(&json["featured"]))
    .bind(url_of(&json["icon"]))
    .bind(url_of(&json["image"]))
    .bind(sqlx::types::Json(Value::Object(fields)))
    .bind(sqlx::types::Json(Value::Object(emojis)))
    .bind(sqlx::types::Json(Value::Object(tags)))
    .bind(url_of(&json["url"]))
    .bind(&aliases)
    .bind(date_of(&json["published"]))
    .fetch_one(db)
    .await;
    match actor {
        Ok(actor) => Ok(Some(actor)),
        // Activities from an actor new to us arrive together, and the
        // inserts race: ON CONFLICT covers only the IRI's index, so the
        // loser can trip over another unique index instead. The winner's
        // row is the same actor.
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            let actor = sqlx::query_as("SELECT id, iri, inbox_url FROM actor WHERE iri = $1")
                .bind(iri.as_str())
                .fetch_optional(db)
                .await?;
            match actor {
                Some(actor) => Ok(Some(actor)),
                None => Err(sqlx::Error::Database(error).into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// The instance at `host`, with what software it runs, refreshed at most
/// daily.
async fn persist_instance(app: &App, host: &str) -> anyhow::Result<()> {
    let fresh: Option<bool> = sqlx::query_scalar(
        "SELECT updated > now() - interval '1 day' FROM instance WHERE host = $1",
    )
    .bind(host)
    .fetch_optional(&app.db)
    .await?;
    if fresh == Some(true) {
        return Ok(());
    }
    let (software, version) = match Url::parse(&format!("https://{host}/")) {
        Ok(origin) => match app.fetcher.nodeinfo(&origin).await {
            Ok(info) => {
                let version = format_semver(&info.software.version);
                (
                    Some(info.software.name),
                    (version != "0.0.0").then_some(version),
                )
            }
            Err(_) => (None, None),
        },
        Err(_) => (None, None),
    };
    sqlx::query(
        "INSERT INTO instance (host, software, software_version, updated) VALUES ($1, $2, $3, now())
         ON CONFLICT (host) DO UPDATE SET software = EXCLUDED.software,
           software_version = EXCLUDED.software_version, updated = now()",
    )
    .bind(host)
    .bind(software)
    .bind(version)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub fn format_semver(version: &str) -> String {
    if version.is_empty() {
        return "0.0.0".to_owned();
    }
    let mut parts: Vec<&str> = version.split('.').take(3).collect();
    while parts.len() < 3 {
        parts.push("0");
    }
    parts.join(".")
}

/// The remote actor kept for `iri`, without fetching it.
pub async fn known(db: &PgPool, iri: &str) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT id FROM actor WHERE iri = $1")
        .bind(iri)
        .fetch_optional(db)
        .await
}

/// Keeps a blog actor's followers count in step with its accepted follows,
/// and a remote follower's followees count moving by `delta`.
pub async fn update_counts(
    db: &PgPool,
    follower: Uuid,
    followee: Uuid,
    delta: i32,
) -> sqlx::Result<()> {
    for (id, column, side) in [
        (followee, "followers_count", "followee_id"),
        (follower, "followees_count", "follower_id"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE actor SET {column} = CASE WHEN blog_id IS NULL THEN {column} + $2
               ELSE (SELECT count(*) FROM following WHERE {side} = $1 AND accepted IS NOT NULL) END
             WHERE id = $1"
        )))
        .bind(id)
        .bind(delta)
        .execute(db)
        .await?;
    }
    Ok(())
}
