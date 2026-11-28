//! The database migrations, `migrations/*.sql`, applied by sqlx's migrator
//! and recorded in `_sqlx_migrations`.

use anyhow::Context as _;
use sqlx::PgPool;
use sqlx::migrate::Migrator;

static MIGRATOR: Migrator = sqlx::migrate!();

/// Apply what has not been applied.
pub async fn run(pool: &PgPool) -> anyhow::Result<()> {
    MIGRATOR.run(pool).await.context("migrating")?;
    Ok(())
}
