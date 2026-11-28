//! The database migrations, `migrations/*.sql`, applied by sqlx's migrator
//! and recorded in `_sqlx_migrations`.
//!
//! The Next.js app applied the same files with drizzle-orm, which recorded
//! them in `drizzle.__drizzle_migrations` instead. A database it migrated
//! is adopted first: the migrations drizzle applied are recorded as applied
//! for sqlx, which then carries on from there, and 0031 drops drizzle's
//! record.

use anyhow::Context as _;
use sqlx::PgPool;
use sqlx::migrate::{Migrate, Migrator};

pub static MIGRATOR: Migrator = sqlx::migrate!();

const TABLE: &str = "_sqlx_migrations";

/// Each migration's version and the `when` of its entry in drizzle's
/// journal. drizzle applied a migration when the newest one it had recorded
/// was older, so the ones applied are those no newer than that.
const DRIZZLE_WHEN: &[(i64, i64)] = &[
    (0, 1744843535669),
    (1, 1745122700665),
    (2, 1745123910214),
    (3, 1745128813754),
    (4, 1745129518905),
    (5, 1745129876488),
    (6, 1745132007344),
    (7, 1745134348451),
    (8, 1752565558064),
    (9, 1752572663745),
    (10, 1752574080154),
    (11, 1752574222807),
    (12, 1753000512061),
    (13, 1753002251438),
    (14, 1753592409410),
    (15, 1753680000000),
    (16, 1753680800000),
    (17, 1753681600000),
    (18, 1753706962081),
    (19, 1753707027374),
    (20, 1753708799700),
    (21, 1754026678036),
    (22, 1754027510365),
    (23, 1754209816827),
    (24, 1761206633780),
    (25, 1761210474722),
    (26, 1776575693074),
    (27, 1790235629855),
    (28, 1790237173022),
    (29, 1790463155635),
    (30, 1795900000000),
];

/// Apply what has not been applied.
pub async fn run(pool: &PgPool) -> anyhow::Result<()> {
    adopt_drizzle(pool)
        .await
        .context("adopting drizzle's migrations")?;
    MIGRATOR.run(pool).await.context("migrating")?;
    Ok(())
}

/// Records the migrations drizzle applied as applied for sqlx, once: only
/// while sqlx has recorded none.
async fn adopt_drizzle(pool: &PgPool) -> anyhow::Result<()> {
    let mut conn = pool.acquire().await?;
    let drizzle: bool =
        sqlx::query_scalar("SELECT to_regclass('drizzle.__drizzle_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !drizzle {
        return Ok(());
    }
    conn.lock().await?;
    let result = adopt_locked(&mut conn).await;
    conn.unlock().await?;
    result
}

async fn adopt_locked(conn: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    conn.ensure_migrations_table(TABLE).await?;
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&mut *conn)
        .await?;
    if recorded > 0 {
        return Ok(());
    }
    let last: Option<i64> =
        sqlx::query_scalar("SELECT max(created_at) FROM drizzle.__drizzle_migrations")
            .fetch_one(&mut *conn)
            .await?;
    let Some(last) = last else {
        return Ok(());
    };
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let mut adopted = 0;
    for migration in MIGRATOR.iter() {
        let Some(&(_, when)) = DRIZZLE_WHEN.iter().find(|(v, _)| *v == migration.version) else {
            continue;
        };
        if when > last {
            continue;
        }
        // As sqlx records one it applied, but with no execution time.
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES ($1, $2, TRUE, $3, -1)",
        )
        .bind(migration.version)
        .bind(&*migration.description)
        .bind(&*migration.checksum)
        .execute(&mut *tx)
        .await?;
        adopted += 1;
    }
    tx.commit().await?;
    tracing::info!("adopted {adopted} migrations drizzle applied");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_drizzle_migration_is_compiled_in() {
        for (version, _) in DRIZZLE_WHEN {
            assert!(MIGRATOR.iter().any(|m| m.version == *version), "{version}");
        }
    }
}
