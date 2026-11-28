-- The tables Ojak keeps the fediverse's work in, as ojak-postgres creates
-- them (PostgresQueue::schema, PostgresKvStore::schema): deliveries waiting to
-- go out, activities received and waiting to be processed, and its caches of
-- remote keys and of activities already seen. Fedify's fedify_kv_v2 and
-- fedify_message_v2 are no longer used and are left for a later cleanup.
CREATE TABLE IF NOT EXISTS ojak_delivery (
  id BIGSERIAL PRIMARY KEY,
  queue TEXT NOT NULL,
  payload JSONB NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  run_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_error TEXT,
  failed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  ordering_key TEXT
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS ojak_delivery_due ON ojak_delivery (queue, run_at) WHERE failed_at IS NULL;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS ojak_delivery_ordering ON ojak_delivery (ordering_key, id) WHERE ordering_key IS NOT NULL AND failed_at IS NULL;
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS ojak_inbox (
  id BIGSERIAL PRIMARY KEY,
  queue TEXT NOT NULL,
  payload JSONB NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  run_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_error TEXT,
  failed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  ordering_key TEXT
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS ojak_inbox_due ON ojak_inbox (queue, run_at) WHERE failed_at IS NULL;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS ojak_inbox_ordering ON ojak_inbox (ordering_key, id) WHERE ordering_key IS NOT NULL AND failed_at IS NULL;
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS ojak_kv (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  expires_at TIMESTAMPTZ
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS ojak_kv_expires ON ojak_kv (expires_at) WHERE expires_at IS NOT NULL;
