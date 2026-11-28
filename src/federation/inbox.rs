//! What the server does with the activities it receives.
//!
//! Each runs only once Ojak has authenticated the sender, and
//! `received.sender` is that sender. Activities are read as their senders
//! wrote them, from `received.vouched`, where whatever the sender could not
//! vouch for is a bare reference. Interactions are kept only with published
//! posts.

use super::{BLOG, LEGACY_BLOG, NOTE, actors, resolve, sender_key};
use crate::AppState;
use crate::db::{Blog, LocalActor, Post};
use ojak::federation::{Context, Error, Received};
use ojak_vocab::AnyObject;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

fn types(value: &Value) -> Vec<&str> {
    match &value["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is(value: &Value, kind: &str) -> bool {
    types(value).contains(&kind)
}

/// An object's `id`: the string itself for a reference, else its `id`.
fn id_of(value: &Value) -> Option<&str> {
    match value {
        Value::String(id) => Some(id),
        Value::Object(object) => object.get("id").and_then(Value::as_str),
        Value::Array(items) => items.first().and_then(id_of),
        _ => None,
    }
}

fn string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(string),
        Value::Object(object) => object.get("href").and_then(string),
        _ => None,
    }
}

/// Every activity comes here, and goes to its handler by type.
pub async fn dispatch(ctx: Context<AppState>, received: Received<AnyObject>) -> Result<(), Error> {
    let activity = &received.vouched;
    let sender = &received.sender;
    for kind in types(activity) {
        match kind {
            "Follow" => return follow(&ctx, activity, sender, &received.document).await,
            "Undo" => return undo(&ctx, activity, sender).await,
            "Create" => return create(&ctx, activity, sender).await,
            "Announce" => return interaction(&ctx, activity, sender, "announce", None).await,
            "Like" => return interaction(&ctx, activity, sender, "like", None).await,
            "EmojiReact" => {
                let content = string(&activity["content"]).unwrap_or_default();
                return interaction(&ctx, activity, sender, "emoji_react", Some(content)).await;
            }
            "Delete" => return delete(&ctx, activity, sender).await,
            _ => {}
        }
    }
    Ok(())
}

/// The blog and actor an IRI is, if it is one of ours.
async fn our_actor(
    ctx: &Context<AppState>,
    iri: &str,
) -> Result<Option<(Blog, LocalActor)>, Error> {
    for kind in [BLOG, LEGACY_BLOG] {
        if let Some(identifier) = ctx.parse_actor(kind, iri) {
            return resolve(ctx, kind, &identifier).await;
        }
    }
    Ok(None)
}

/// Our published post an IRI is, if it is one.
async fn our_post(ctx: &Context<AppState>, iri: Option<&str>) -> Result<Option<Post>, Error> {
    let Some(values) = iri.and_then(|iri| ctx.parse_object(NOTE, iri)) else {
        return Ok(None);
    };
    let Some(id) = crate::db::parse_uuid(&values["id"]) else {
        return Ok(None);
    };
    Ok(crate::db::published_post(&ctx.data().db, id).await?)
}

/// The key of the blog `post` belongs to, to sign fetches with.
async fn key_of_post_blog(ctx: &Context<AppState>, post: &Post) -> Option<ojak::sig::SenderKey> {
    let actor = crate::db::actor_of_blog(&ctx.data().db, post.blog_id)
        .await
        .ok()??;
    sender_key(&actor)
}

/// Someone follows a blog: keep them, and accept.
async fn follow(
    ctx: &Context<AppState>,
    activity: &Value,
    sender: &Url,
    document: &Value,
) -> Result<(), Error> {
    let (Some(follow_id), Some(object)) = (id_of(&activity["id"]), id_of(&activity["object"]))
    else {
        return Ok(());
    };
    // Federation may have been turned off for the blog since.
    let Some((_, followee)) = our_actor(ctx, object).await? else {
        return Ok(());
    };
    let key = sender_key(&followee);
    let Some(follower) = actors::persist(ctx, sender, key.as_ref()).await? else {
        return Ok(());
    };
    let app = ctx.data();
    let inserted: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "INSERT INTO following (iri, follower_id, followee_id, accepted)
         VALUES ($1, $2, $3, now()) ON CONFLICT DO NOTHING RETURNING accepted",
    )
    .bind(follow_id)
    .bind(follower.id)
    .bind(followee.id)
    .fetch_optional(&app.db)
    .await?
    .flatten();
    if inserted.is_some() {
        actors::update_counts(&app.db, follower.id, followee.id, 1).await?;
    }
    // Accepted again when already following, as when an earlier Undo was
    // lost, or the follower stays pending.
    let accepted = inserted.unwrap_or_else(chrono::Utc::now);
    let accept = json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{}#accept/{}/{}", followee.iri, follower.id, accepted.timestamp_millis()),
        "type": "Accept",
        "actor": followee.iri,
        "object": document,
    });
    let inbox: Url = follower.inbox_url.parse()?;
    app.deliverer.send(&followee.iri, &accept, [inbox]).await?;
    Ok(())
}

async fn undo(ctx: &Context<AppState>, activity: &Value, sender: &Url) -> Result<(), Error> {
    let object = &activity["object"];
    let Some(object_id) = id_of(object) else {
        return Ok(());
    };
    let db = &ctx.data().db;
    let Some(actor) = actors::known(db, sender.as_str()).await? else {
        return Ok(());
    };
    // An unfollow: only the sender's own follow.
    let unfollowed: Option<(Uuid, Uuid)> = sqlx::query_as(
        "DELETE FROM following WHERE iri = $1 AND follower_id = $2
         RETURNING follower_id, followee_id",
    )
    .bind(object_id)
    .bind(actor)
    .fetch_optional(db)
    .await?;
    if let Some((follower, followee)) = unfollowed {
        actors::update_counts(db, follower, followee, -1).await?;
        return Ok(());
    }
    // A like, share or reaction taken back, by the activity it was.
    let removed = sqlx::query("DELETE FROM notification WHERE activity_id = $1 AND actor_id = $2")
        .bind(object_id)
        .bind(actor)
        .execute(db)
        .await?;
    if removed.rows_affected() > 0 {
        return Ok(());
    }
    // Else by what it was of, when the undone activity says.
    let kind = if is(object, "Like") {
        "like"
    } else if is(object, "Announce") {
        "announce"
    } else if is(object, "EmojiReact") {
        "emoji_react"
    } else {
        return Ok(());
    };
    let Some(post) = our_post(ctx, id_of(&object["object"])).await? else {
        return Ok(());
    };
    let content = string(&object["content"]);
    sqlx::query(
        "DELETE FROM notification WHERE type = $1::notification_type AND post_id = $2
           AND actor_id = $3 AND ($4::text IS NULL OR content = $4)",
    )
    .bind(kind)
    .bind(post.id)
    .bind(actor)
    .bind(if kind == "emoji_react" { content } else { None })
    .execute(db)
    .await?;
    Ok(())
}

/// A reply to, or a quote of, one of our posts.
async fn create(ctx: &Context<AppState>, activity: &Value, sender: &Url) -> Result<(), Error> {
    let object = &activity["object"];
    if !(is(object, "Note") || is(object, "Article")) {
        return Ok(());
    }
    let Some(object_id) = id_of(object) else {
        return Ok(());
    };
    let quote = ["quoteUrl", "quoteUri", "_misskey_quote", "quote"]
        .iter()
        .find_map(|name| string(&object[*name]));
    let (kind, target) = match quote {
        Some(quote) => ("quote", Some(quote)),
        None => ("reply", id_of(&object["inReplyTo"]).map(str::to_owned)),
    };
    let Some(post) = our_post(ctx, target.as_deref()).await? else {
        return Ok(());
    };
    let key = key_of_post_blog(ctx, &post).await;
    let Some(actor) = actors::persist(ctx, sender, key.as_ref()).await? else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO notification (type, actor_id, activity_id, object_id, post_id, content, url)
         VALUES ($1::notification_type, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
    )
    .bind(kind)
    .bind(actor.id)
    .bind(id_of(&activity["id"]).unwrap_or(object_id))
    .bind(object_id)
    .bind(post.id)
    .bind(string(&object["content"]).unwrap_or_default())
    .bind(string(&object["url"]))
    .execute(&ctx.data().db)
    .await?;
    Ok(())
}

/// A share, like or reaction of one of our posts.
async fn interaction(
    ctx: &Context<AppState>,
    activity: &Value,
    sender: &Url,
    kind: &str,
    content: Option<String>,
) -> Result<(), Error> {
    let (Some(activity_id), Some(object_id)) = (id_of(&activity["id"]), id_of(&activity["object"]))
    else {
        return Ok(());
    };
    let Some(post) = our_post(ctx, Some(object_id)).await? else {
        return Ok(());
    };
    let key = key_of_post_blog(ctx, &post).await;
    let Some(actor) = actors::persist(ctx, sender, key.as_ref()).await? else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO notification (type, actor_id, activity_id, object_id, post_id, content)
         VALUES ($1::notification_type, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(kind)
    .bind(actor.id)
    .bind(activity_id)
    .bind(object_id)
    .bind(post.id)
    .bind(content.unwrap_or_default())
    .execute(&ctx.data().db)
    .await?;
    Ok(())
}

/// Something deleted where it was written: its notifications go too. The
/// object is usually gone by now, so it goes by its id, and only what the
/// sender made, or anyone could delete others' notifications by naming our
/// own Note, which likes and shares point at.
async fn delete(ctx: &Context<AppState>, activity: &Value, sender: &Url) -> Result<(), Error> {
    let Some(object_id) = id_of(&activity["object"]) else {
        return Ok(());
    };
    let db = &ctx.data().db;
    let Some(actor) = actors::known(db, sender.as_str()).await? else {
        return Ok(());
    };
    sqlx::query("DELETE FROM notification WHERE object_id = $1 AND actor_id = $2")
        .bind(object_id)
        .bind(actor)
        .execute(db)
        .await?;
    Ok(())
}
