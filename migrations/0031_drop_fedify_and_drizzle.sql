-- What the Next.js app kept and nothing reads any more: Fedify's key-value
-- store and message queue, which ojak's tables (0030) replaced, and
-- drizzle's record of the migrations it applied, which src/migrate.rs has
-- already copied into _sqlx_migrations by the time this runs.
DROP TABLE IF EXISTS fedify_kv_v2;
DROP TABLE IF EXISTS fedify_message_v2;
DROP SCHEMA IF EXISTS drizzle CASCADE;
