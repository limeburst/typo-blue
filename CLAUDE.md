typo-blue is a Rust server: axum, minijinja templates (`templates/`), sqlx on
PostgreSQL, ojak for ActivityPub, and Cloudflare Email Service for email.
Templates, `static/` and `migrations/` are compiled into the binary.

- Check with `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test`; CI runs all three.
- The post editor is TypeScript in `editor/`, bundled into the checked-in
  `static/editor.js`. We use `pnpm` there: after changing `editor/`, run
  `pnpm run check` and `pnpm run build` in it and commit the bundle.
- Migrations are sqlx's, in `migrations/`, compiled in with
  `sqlx::migrate!`: a new one takes the number after the highest there, as
  `migrations/0033_name.sql` follows `0032_instance_key.sql`.
  Never edit an applied one; `_sqlx_migrations` records its checksum.
  They run with the previous release still serving. Put the line
  `-- deploy: downtime` in one that release cannot run with (a column or
  table it uses dropped, renamed or made stricter), and the deploy stops it
  first.
- New ActivityPub actors are `/ap/actors/{uuid}`; actors made by the old
  Fedify app keep `/ap/users/{slug}`. `actor.iri` is the IRI an actor is
  served at; never derive it.
- A push to `main` deploys itself once CI passes, migrations included; how is
  in ~/Git/infra, not this repository.
