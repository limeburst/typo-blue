//! What blogs send their followers: posts published, edited and taken
//! down, the blog's profile changing, and the blog leaving the fediverse.
//! Each goes through the deliverer's queue, so a failure here is a failure
//! to queue, and delivery is retried in the background.

use super::{Addressed, PUBLIC, note};
use crate::db::{Blog, LocalActor, Post};
use crate::{App, AppState};
use chrono::Utc;
use ojak::deliverer::Batch;
use serde_json::{Value, json};
use url::Url;

const CONTEXT: &str = "https://www.w3.org/ns/activitystreams";

/// Where the blog's followers are delivered to: each server's shared inbox
/// when it has one, once each, and never this server.
async fn follower_inboxes(app: &App, actor: &LocalActor) -> sqlx::Result<Vec<Url>> {
    let inboxes: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT COALESCE(a.shared_inbox_url, a.inbox_url)
         FROM following f JOIN actor a ON a.id = f.follower_id
         WHERE f.followee_id = $1 AND f.accepted IS NOT NULL",
    )
    .bind(actor.id)
    .fetch_all(&app.db)
    .await?;
    let domain = &app.config.domain;
    Ok(inboxes
        .iter()
        .filter_map(|inbox| inbox.parse::<Url>().ok())
        .filter(|inbox| inbox.host_str() != Some(domain.as_str()))
        .collect())
}

async fn send(
    app: &App,
    actor: &LocalActor,
    activity: &Value,
    ordering: Option<&str>,
) -> anyhow::Result<()> {
    let inboxes = follower_inboxes(app, actor).await?;
    if inboxes.is_empty() {
        return Ok(());
    }
    // A post's Delete waits for its Create, rather than overtaking it while
    // it is retried.
    let batch = Batch {
        ordering_key: ordering.map(str::to_owned),
        ..Batch::default()
    };
    app.deliverer
        .send_batch(&actor.iri, activity, inboxes, &batch)
        .await?;
    Ok(())
}

pub enum NoteAction {
    Create,
    Update,
    Delete,
}

/// Tells the blog's followers about a post, if the blog is on the
/// fediverse.
pub async fn send_note(
    app: &App,
    blog: &Blog,
    post: &Post,
    action: NoteAction,
) -> anyhow::Result<()> {
    let Some(actor) = crate::db::actor_of_blog(&app.db, blog.id).await? else {
        return Ok(());
    };
    let uris = app.federation.uris(app.config.federation_origin());
    let note_id = uris
        .object_uri(super::NOTE, &[("id", &post.id.to_string())])
        .to_string();
    let now = Utc::now().timestamp_millis();
    let activity = match action {
        NoteAction::Delete => {
            let followers = Addressed::of(&uris, blog, &actor).map(|a| a.followers(&uris));
            json!({
                "@context": CONTEXT,
                "id": format!("{note_id}#delete/{now}"),
                "type": "Delete",
                "actor": actor.iri,
                "to": [PUBLIC],
                "cc": followers.into_iter().collect::<Vec<_>>(),
                "object": {"id": note_id, "type": "Tombstone"},
            })
        }
        NoteAction::Create | NoteAction::Update => {
            let Some(note) = note(app, &uris, blog, &actor, post) else {
                return Ok(());
            };
            let (kind, fragment) = match action {
                NoteAction::Create => ("Create", "create"),
                _ => ("Update", "update"),
            };
            json!({
                "@context": CONTEXT,
                "id": format!("{note_id}#{fragment}/{now}"),
                "type": kind,
                "actor": actor.iri,
                "to": note["to"],
                "cc": note["cc"],
                "object": note,
            })
        }
    };
    send(app, &actor, &activity, Some(&note_id)).await
}

/// Tells the blog's followers its name or description changed, and keeps
/// the actor's row in step.
pub async fn send_actor_update(app: &AppState, blog: &Blog) -> anyhow::Result<()> {
    let Some(actor) = crate::db::actor_of_blog(&app.db, blog.id).await? else {
        return Ok(());
    };
    sqlx::query("UPDATE actor SET name = $2, bio_html = $3, updated = now() WHERE id = $1")
        .bind(actor.id)
        .bind(&blog.name)
        .bind(&blog.description)
        .execute(&app.db)
        .await?;
    let origin = app.config.federation_origin();
    let uris = app.federation.uris(origin.clone());
    let Some(addressed) = Addressed::of(&uris, blog, &actor) else {
        return Ok(());
    };
    // The actor as it is now served.
    let ctx = app.federation.context(origin, app.clone());
    let person = match super::person(ctx, addressed.kinds.actor, addressed.identifier.clone()).await
    {
        Ok(ojak::federation::Found::Found(person)) => person,
        Ok(_) => return Ok(()),
        Err(error) => anyhow::bail!("{error}"),
    };
    let activity = json!({
        "@context": [CONTEXT, "https://w3id.org/security/v1"],
        "id": format!("{}#update/{}", actor.iri, Utc::now().to_rfc3339()),
        "type": "Update",
        "actor": actor.iri,
        "to": [PUBLIC],
        "object": person,
    });
    send(app, &actor, &activity, None).await
}

/// Tells the blog's followers it is leaving, before its actor is deleted.
/// The deliveries are signed when they go out, after the actor's row is
/// gone, so its key is kept aside for a week to sign them with
/// ([`super::DbSenderKeys`]).
pub async fn send_actor_delete(app: &App, actor: &LocalActor) -> anyhow::Result<()> {
    if let Some(private) = &actor.private_key_pem {
        sqlx::query(
            "INSERT INTO ojak_kv (key, value, expires_at) VALUES ($1, $2, now() + interval '7 days')
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = EXCLUDED.expires_at",
        )
        .bind(super::retired_key_name(&actor.iri))
        .bind(private)
        .execute(&app.db)
        .await?;
    }
    let activity = json!({
        "@context": CONTEXT,
        "id": format!("{}#delete-actor/{}", actor.iri, Utc::now().to_rfc3339()),
        "type": "Delete",
        "actor": actor.iri,
        "to": [PUBLIC],
        "object": actor.iri,
    });
    send(app, actor, &activity, None).await
}
