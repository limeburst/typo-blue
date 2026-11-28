//! The fediverse, through Ojak: each blog that has joined is an actor,
//! each published post a `Note`, and what other servers send about them
//! becomes notifications.
//!
//! A blog's actor is identified by a UUID: new actors are at
//! `/ap/actors/{actor id}`, so that their identity outlives their blog's
//! slug. Actors the Fedify version made are at `/ap/users/{slug}`, where
//! their followers' servers know them, and stay there: changing an actor's
//! IRI would lose its followers. Each kind has its own templates, and an
//! actor is served only at the IRI kept in its row, so neither is ever
//! reachable at the other's.

pub mod actors;
pub mod inbox;
pub mod instance;
pub mod keys;
pub mod outbox;

use crate::db::{Blog, LocalActor, Post};
use crate::{App, AppState};
use ojak::deliverer::SenderKeys;
use ojak::federation::{
    ActorKind, ActorRef, BuildError, Collection, CollectionKind, Context, Error, Federation, First,
    Found, NodeInfo, ObjectKind, Page, PublicKey, Software, Uris, Values, with_keys,
};
use ojak::fetch::Fetcher;
use ojak::queue::QueueError;
use ojak::sig::{PrivateKey, SenderKey};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

pub const PUBLIC: &str = "https://www.w3.org/ns/activitystreams#Public";

/// A blog's actor, by its actor UUID.
pub const BLOG: ActorKind = ActorKind::new("blog");
/// A blog's actor made by the Fedify version, by its blog's slug.
pub const LEGACY_BLOG: ActorKind = ActorKind::new("legacy-blog");
pub const NOTE: ObjectKind = ObjectKind::new("note");
const OUTBOX: CollectionKind = CollectionKind::new("outbox");
const FOLLOWERS: CollectionKind = CollectionKind::new("followers");
const FOLLOWING: CollectionKind = CollectionKind::new("following");
const LEGACY_OUTBOX: CollectionKind = CollectionKind::new("legacy-outbox");
const LEGACY_FOLLOWERS: CollectionKind = CollectionKind::new("legacy-followers");
const LEGACY_FOLLOWING: CollectionKind = CollectionKind::new("legacy-following");

/// An actor kind and the collections that go with it.
#[derive(Clone, Copy)]
pub struct Kinds {
    pub actor: ActorKind,
    pub outbox: CollectionKind,
    pub followers: CollectionKind,
    pub following: CollectionKind,
}

const UUID_KINDS: Kinds = Kinds {
    actor: BLOG,
    outbox: OUTBOX,
    followers: FOLLOWERS,
    following: FOLLOWING,
};
const LEGACY_KINDS: Kinds = Kinds {
    actor: LEGACY_BLOG,
    outbox: LEGACY_OUTBOX,
    followers: LEGACY_FOLLOWERS,
    following: LEGACY_FOLLOWING,
};

impl Kinds {
    pub fn of(kind: ActorKind, _identifier: &str) -> Self {
        if kind == LEGACY_BLOG {
            LEGACY_KINDS
        } else {
            UUID_KINDS
        }
    }
}

/// How a blog's actor is addressed: its kinds and identifier, worked out
/// from the IRI kept in its row.
#[derive(Clone)]
pub struct Addressed {
    pub kinds: Kinds,
    pub identifier: String,
}

impl Addressed {
    pub fn of(uris: &Uris, blog: &Blog, actor: &LocalActor) -> Option<Self> {
        let by_id = actor.id.to_string();
        if uris.actor_uri(BLOG, &by_id).as_str() == actor.iri {
            return Some(Self {
                kinds: UUID_KINDS,
                identifier: by_id,
            });
        }
        if uris.actor_uri(LEGACY_BLOG, &blog.slug).as_str() == actor.iri {
            return Some(Self {
                kinds: LEGACY_KINDS,
                identifier: blog.slug.clone(),
            });
        }
        None
    }

    pub fn actor_ref(&self) -> ActorRef {
        ActorRef::new(self.kinds.actor, self.identifier.clone())
    }

    pub fn followers(&self, uris: &Uris) -> String {
        uris.collection_uri(self.kinds.followers, &self.identifier)
            .to_string()
    }
}

/// The blog and actor an `(kind, identifier)` names, if the actor is served
/// there.
pub async fn resolve(
    ctx: &Context<AppState>,
    kind: ActorKind,
    identifier: &str,
) -> Result<Option<(Blog, LocalActor)>, Error> {
    let db = &ctx.data().db;
    let found = if kind == LEGACY_BLOG {
        match crate::db::blog_by_slug(db, identifier).await? {
            Some(blog) => crate::db::actor_of_blog(db, blog.id)
                .await?
                .map(|actor| (blog, actor)),
            None => None,
        }
    } else {
        let Some(id) = crate::db::parse_uuid(identifier) else {
            return Ok(None);
        };
        let actor: Option<LocalActor> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM actor WHERE id = $1 AND blog_id IS NOT NULL",
            crate::db::LOCAL_ACTOR_COLUMNS
        )))
        .bind(id)
        .fetch_optional(db)
        .await?;
        match actor {
            Some(actor) => crate::db::blog_by_id(db, actor.blog_id.unwrap_or_default())
                .await?
                .map(|blog| (blog, actor)),
            None => None,
        }
    };
    Ok(found.filter(|(_, actor)| ctx.actor_uri(kind, identifier).as_str() == actor.iri))
}

/// The federation, built once.
pub fn federation(
    app_origin: url::Url,
    fetcher: Arc<Fetcher>,
    kv: ojak_postgres::PostgresKvStore,
) -> Result<Federation<AppState>, BuildError> {
    let mut builder = Federation::builder()
        .origin(app_origin)
        .actor(BLOG, "/ap/actors/{identifier}", |ctx, id| {
            person(ctx, BLOG, id)
        })
        .actor(LEGACY_BLOG, "/ap/users/{identifier}", |ctx, slug| {
            person(ctx, LEGACY_BLOG, slug)
        })
        .actor(instance::INSTANCE, instance::PATH, |ctx, _: String| {
            instance_actor(ctx)
        })
        .key_pairs(|ctx: Context<AppState>, actor: ActorRef| async move {
            if actor.kind == instance::INSTANCE {
                return Ok(vec![PublicKey::Rsa {
                    id: ctx.key_id(instance::INSTANCE, "").to_string(),
                    pem: ctx.data().instance_key.public_pem.clone(),
                }]);
            }
            let Some((_, local)) = resolve(&ctx, actor.kind, &actor.identifier).await? else {
                return Ok::<_, Error>(Vec::new());
            };
            let Some(stored) = &local.public_key_pem else {
                return Ok(Vec::new());
            };
            Ok(vec![PublicKey::Rsa {
                id: ctx.key_id(actor.kind, &actor.identifier).to_string(),
                pem: keys::public_key_pem(stored)?,
            }])
        })
        .handle(|ctx: Context<AppState>, username: String| async move {
            let db = &ctx.data().db;
            let Some(blog) = crate::db::blog_by_slug(db, &username.to_lowercase()).await? else {
                return Ok::<_, Error>(None);
            };
            let Some(actor) = crate::db::actor_of_blog(db, blog.id).await? else {
                return Ok(None);
            };
            Ok(Addressed::of(&ctx.uris(), &blog, &actor).map(|a| a.actor_ref()))
        })
        .object(
            NOTE,
            "/ap/notes/{id}",
            |ctx: Context<AppState>, values: Values| async move {
                let Some(id) = crate::db::parse_uuid(&values["id"]) else {
                    return Ok::<_, Error>(Found::NotFound);
                };
                let app = ctx.data();
                let Some(post) = crate::db::published_post(&app.db, id).await? else {
                    return Ok(Found::NotFound);
                };
                let Some(blog) = crate::db::blog_by_id(&app.db, post.blog_id).await? else {
                    return Ok(Found::NotFound);
                };
                let Some(actor) = crate::db::actor_of_blog(&app.db, blog.id).await? else {
                    return Ok(Found::NotFound);
                };
                match note(app, &ctx.uris(), &blog, &actor, &post) {
                    Some(note) => Ok(Found::Found(note)),
                    None => Ok(Found::NotFound),
                }
            },
        );
    for (kinds, prefix) in [(UUID_KINDS, "/ap/actors"), (LEGACY_KINDS, "/ap/users")] {
        builder = builder
            .collection(
                kinds.outbox,
                &format!("{prefix}/{{identifier}}/outbox"),
                outbox(kinds),
            )
            .collection(
                kinds.followers,
                &format!("{prefix}/{{identifier}}/followers"),
                followers(kinds),
            )
            .collection(
                kinds.following,
                &format!("{prefix}/{{identifier}}/following"),
                following(kinds),
            )
            .inbox(kinds.actor, &format!("{prefix}/{{identifier}}/inbox"));
    }
    builder
        .shared_inbox("/inbox")
        .nodeinfo(|ctx: Context<AppState>| async move {
            let db = &ctx.data().db;
            let mut info = NodeInfo::new(Software {
                name: "typo-blue".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                repository: Some("https://github.com/yangnaru/typo-blue".to_owned()),
                homepage: Some(ctx.data().config.url("/")),
            });
            let users: i64 =
                sqlx::query_scalar("SELECT count(*) FROM actor WHERE blog_id IS NOT NULL")
                    .fetch_one(db)
                    .await?;
            let posts: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM post p JOIN actor a ON a.blog_id = p.blog_id
                 WHERE p.published IS NOT NULL AND p.deleted IS NULL",
            )
            .fetch_one(db)
            .await?;
            info.usage.users_total = Some(users.unsigned_abs());
            info.usage.local_posts = Some(posts.unsigned_abs());
            Ok::<_, Error>(info)
        })
        .signed_fetch(
            fetcher,
            kv,
            Duration::from_secs(60 * 60),
            // Fetches of other servers' keys, to check their signatures, are
            // signed as the instance actor, for servers in secure mode.
            |ctx: Context<AppState>| async move {
                Ok::<_, Error>(Some(SenderKey {
                    key_id: ctx.key_id(instance::INSTANCE, "").to_string(),
                    private_key: ctx.data().instance_key.private.clone(),
                }))
            },
        )
        .inbox_queue(|app: &AppState| Some(app.inbox_queue.clone()))
        .read_inbox_as_written()
        .on_any(inbox::dispatch)
        .on_error(|error| tracing::warn!("ActivityPub: {error}"))
        .build()
}

/// The instance actor (instance.rs), as an `Application`.
async fn instance_actor(ctx: Context<AppState>) -> Result<Found<Value>, Error> {
    let app = ctx.data();
    let mut actor = json!({
        "id": ctx.actor_uri(instance::INSTANCE, "").as_str(),
        "type": "Application",
        "preferredUsername": app.config.domain,
        "name": "타이포 블루",
        "url": app.config.url("/"),
        "inbox": ctx.shared_inbox_uri().as_str(),
        "endpoints": {"sharedInbox": ctx.shared_inbox_uri().as_str()},
        "manuallyApprovesFollowers": true,
    });
    let keys = ctx
        .actor_keys(&ActorRef::new(instance::INSTANCE, String::new()))
        .await?;
    with_keys(&mut actor, &keys);
    Ok(Found::Found(actor))
}

/// A blog's actor, as a `Person`.
async fn person(
    ctx: Context<AppState>,
    kind: ActorKind,
    identifier: String,
) -> Result<Found<Value>, Error> {
    let Some((blog, local)) = resolve(&ctx, kind, &identifier).await? else {
        return Ok(Found::NotFound);
    };
    let kinds = Kinds::of(kind, &identifier);
    let app = ctx.data();
    let mut actor = json!({
        "id": local.iri,
        "type": "Person",
        "preferredUsername": blog.slug,
        "name": blog.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| blog.slug.clone()),
        "summary": blog.description.as_deref().filter(|d| !d.is_empty())
            .map(|d| format!("<p>{}</p>", crate::text::escape_html(d))),
        "url": app.config.url(&format!("/@{}", blog.slug)),
        "inbox": ctx.inbox_uri(kind, &identifier).as_str(),
        "outbox": ctx.collection_uri(kinds.outbox, &identifier).as_str(),
        "followers": ctx.collection_uri(kinds.followers, &identifier).as_str(),
        "following": ctx.collection_uri(kinds.following, &identifier).as_str(),
        "endpoints": {"sharedInbox": ctx.shared_inbox_uri().as_str()},
        "manuallyApprovesFollowers": false,
        "discoverable": blog.discoverable,
        "published": blog.created.to_rfc3339(),
    });
    let keys = ctx.actor_keys(&ActorRef::new(kind, identifier)).await?;
    with_keys(&mut actor, &keys);
    Ok(Found::Found(actor))
}

/// A post as a `Note`: its title as a first paragraph, then its content.
/// `None` for a post that is not published, which is not served.
pub fn note(app: &App, uris: &Uris, blog: &Blog, actor: &LocalActor, post: &Post) -> Option<Value> {
    let published = post.first_published.or(post.published)?;
    let addressed = Addressed::of(uris, blog, actor)?;
    let id = uris.object_uri(NOTE, &[("id", &post.id.to_string())]);
    let content = format!(
        "<p>{}</p>{}",
        crate::text::escape_html(post.title.as_deref().unwrap_or_default()),
        crate::text::sanitize_post_html(post.content.as_deref().unwrap_or_default())
    );
    let mut note = json!({
        "id": id.as_str(),
        "type": "Note",
        "attributedTo": actor.iri,
        "to": [PUBLIC],
        "cc": [addressed.followers(uris)],
        "content": content,
        "url": app.config.url(&format!("/@{}/{}", blog.slug, post.id)),
        "published": published.to_rfc3339(),
    });
    // `published` moves on every edit of a published post.
    if let Some(updated) = post.published.filter(|updated| *updated > published) {
        note["updated"] = json!(updated.to_rfc3339());
    }
    Some(note)
}

/// The blog's newest twenty posts, as the `Create`s that published them.
fn outbox(kinds: Kinds) -> Collection<AppState> {
    Collection::new(
        move |ctx: Context<AppState>, identifier: String, _cursor| async move {
            let Some((blog, actor)) = resolve(&ctx, kinds.actor, &identifier).await? else {
                return Ok::<_, Error>(None);
            };
            let app = ctx.data();
            let posts: Vec<Post> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT {} FROM post WHERE blog_id = $1 AND published IS NOT NULL
               AND content IS NOT NULL AND deleted IS NULL
             ORDER BY published DESC LIMIT 20",
                crate::db::POST_COLUMNS
            )))
            .bind(blog.id)
            .fetch_all(&app.db)
            .await?;
            let uris = ctx.uris();
            let items = posts
                .iter()
                .filter_map(|post| note(app, &uris, &blog, &actor, post))
                .map(|note| {
                    json!({
                        "id": format!("{}#create", note["id"].as_str().unwrap_or_default()),
                        "type": "Create",
                        "actor": actor.iri,
                        "to": note["to"],
                        "cc": note["cc"],
                        "published": note["published"],
                        "object": note,
                    })
                })
                .collect();
            Ok(Some(Page {
                items,
                next: None,
                prev: None,
            }))
        },
    )
    .first_cursor(|_, _| async { Ok::<_, Error>(Some(First::At("first".to_owned()))) })
}

/// Who follows the blog: listed, as the Fedify version listed them.
fn followers(kinds: Kinds) -> Collection<AppState> {
    Collection::new(
        move |ctx: Context<AppState>, identifier: String, _cursor| async move {
            let Some((_, actor)) = resolve(&ctx, kinds.actor, &identifier).await? else {
                return Ok::<_, Error>(None);
            };
            let iris: Vec<String> = sqlx::query_scalar(
                "SELECT a.iri FROM following f JOIN actor a ON a.id = f.follower_id
             WHERE f.followee_id = $1 AND f.accepted IS NOT NULL ORDER BY f.accepted",
            )
            .bind(actor.id)
            .fetch_all(&ctx.data().db)
            .await?;
            Ok(Some(Page {
                items: iris.into_iter().map(Value::String).collect(),
                next: None,
                prev: None,
            }))
        },
    )
    .count(
        move |ctx: Context<AppState>, identifier: String| async move {
            let Some((_, actor)) = resolve(&ctx, kinds.actor, &identifier).await? else {
                return Ok::<_, Error>(None);
            };
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM following WHERE followee_id = $1 AND accepted IS NOT NULL",
            )
            .bind(actor.id)
            .fetch_one(&ctx.data().db)
            .await?;
            Ok(Some(count.unsigned_abs()))
        },
    )
    .first_cursor(|_, _| async { Ok::<_, Error>(Some(First::At("first".to_owned()))) })
}

/// Blogs follow no one.
fn following(kinds: Kinds) -> Collection<AppState> {
    Collection::new(
        move |ctx: Context<AppState>, identifier: String, _cursor| async move {
            let found = resolve(&ctx, kinds.actor, &identifier).await?;
            Ok::<_, Error>(found.map(|_| Page::default()))
        },
    )
    .count(|_, _| async { Ok::<_, Error>(Some(0)) })
}

/// The keys deliveries are signed with: the sending blog's, found by its
/// actor IRI.
pub struct DbSenderKeys {
    pub db: PgPool,
}

/// Where a deleted actor's key is kept while its `Delete` is delivered.
pub fn retired_key_name(iri: &str) -> String {
    format!("typo-blue/retired-key/{iri}")
}

impl DbSenderKeys {
    async fn stored(&self, sender: &str) -> sqlx::Result<Option<String>> {
        if let Some(actor) = crate::db::local_actor_by_iri(&self.db, sender).await? {
            return Ok(actor.private_key_pem);
        }
        sqlx::query_scalar(
            "SELECT value FROM ojak_kv WHERE key = $1 AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(retired_key_name(sender))
        .fetch_optional(&self.db)
        .await
    }
}

impl SenderKeys for DbSenderKeys {
    async fn key(&self, sender: &str) -> Result<Option<SenderKey>, QueueError> {
        let stored = self
            .stored(sender)
            .await
            .map_err(|error| QueueError(error.to_string()))?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let pem = keys::private_key_pem(&stored).map_err(|error| QueueError(error.to_string()))?;
        let private_key =
            PrivateKey::from_pem(&pem).map_err(|error| QueueError(error.to_string()))?;
        Ok(Some(SenderKey {
            key_id: format!("{sender}#main-key"),
            private_key: Arc::new(private_key),
        }))
    }

    async fn gone(&self, sender: &str) -> bool {
        matches!(self.stored(sender).await, Ok(None))
    }
}

/// The key a blog's actor signs fetches with.
pub fn sender_key(actor: &LocalActor) -> Option<SenderKey> {
    let pem = keys::private_key_pem(actor.private_key_pem.as_deref()?).ok()?;
    Some(SenderKey {
        key_id: format!("{}#main-key", actor.iri),
        private_key: Arc::new(PrivateKey::from_pem(&pem).ok()?),
    })
}
