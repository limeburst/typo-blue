-- The instance actor's key (src/federation/instance.rs): one row, made the
-- first time the server starts, kept as the blogs' keys are (JWK).
CREATE TABLE IF NOT EXISTS instance_key (
  id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1),
  public_key text NOT NULL,
  private_key text NOT NULL,
  created timestamptz NOT NULL DEFAULT now()
);
