//! The instance actor: typo.blue itself, an `Application` at `/ap/actor`,
//! which anyone may fetch unsigned. Its key signs the fetches of other
//! servers' keys that checking their signatures needs: a server in secure
//! mode, as Mastodon's authorized fetch and eunha are, refuses an unsigned
//! fetch of its actors, and with it every activity they send here.

use super::keys;
use anyhow::{Context as _, anyhow};
use ojak::federation::ActorKind;
use ojak::sig::PrivateKey;
use sqlx::PgPool;
use std::sync::Arc;

pub const INSTANCE: ActorKind = ActorKind::new("instance");
pub const PATH: &str = "/ap/actor";

pub struct InstanceKey {
    /// SPKI PEM, as `publicKeyPem` publishes it.
    pub public_pem: String,
    pub private: Arc<PrivateKey>,
}

impl InstanceKey {
    /// The key kept, or a new one, kept for good. Both colours may start at
    /// once; whichever keeps one first, the other reads it.
    pub async fn load(db: &PgPool) -> anyhow::Result<Self> {
        let (public, private) = match stored(db).await? {
            Some(pair) => pair,
            None => {
                let (public, private) = keys::generate()?;
                sqlx::query(
                    "INSERT INTO instance_key (id, public_key, private_key) VALUES (1, $1, $2)
                     ON CONFLICT (id) DO NOTHING",
                )
                .bind(&public)
                .bind(&private)
                .execute(db)
                .await?;
                stored(db).await?.context("the instance key was not kept")?
            }
        };
        let private = PrivateKey::from_pem(&keys::private_key_pem(&private)?)
            .map_err(|error| anyhow!("reading the instance key: {error}"))?;
        Ok(Self {
            public_pem: keys::public_key_pem(&public)?,
            private: Arc::new(private),
        })
    }
}

async fn stored(db: &PgPool) -> anyhow::Result<Option<(String, String)>> {
    sqlx::query_as("SELECT public_key, private_key FROM instance_key WHERE id = 1")
        .fetch_optional(db)
        .await
        .context("reading the instance key (has `typo-blue migrate` run?)")
}
