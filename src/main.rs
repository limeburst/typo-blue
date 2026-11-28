//! 타이포 블루: a blogging platform whose blogs are on the fediverse.
//!
//!     typo-blue serve      serve the site, and work the queues
//!     typo-blue migrate    apply the database migrations
//!
//! Configured by environment variables; see *.env.sample*.

// JSON endpoints answer errors with a ready Response, which is large, but
// only on the way out of a request.
#![allow(clippy::result_large_err)]

mod auth;
mod config;
mod dates;
mod db;
mod email;
mod federation;
mod images;
mod migrate;
mod templates;
mod text;
mod web;

use config::Config;
use ojak::client::{Client, ClientConfig};
use ojak::deliverer::{CachingSenderKeys, Deliverer, DelivererConfig};
use ojak::federation::{Federation, InboxWorker, InboxWorkerConfig};
use ojak::fetch::Fetcher;
use ojak::queue::SharedQueue;
use ojak::sig::Scheme;
use ojak_postgres::PostgresQueue;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

pub type Senders = CachingSenderKeys<federation::DbSenderKeys>;

/// Everything a request needs, and the federation's `D`.
pub struct App {
    pub config: Config,
    pub db: PgPool,
    pub http: reqwest::Client,
    pub mailer: email::Mailer,
    pub r2: Option<images::R2>,
    pub templates: minijinja::Environment<'static>,
    pub fetcher: Arc<Fetcher>,
    pub deliverer: Deliverer<PostgresQueue, Senders>,
    pub inbox_queue: SharedQueue,
    /// The instance actor's key, which signs fetches of other servers' keys.
    pub instance_key: federation::instance::InstanceKey,
    pub federation: Federation<AppState>,
}

pub type AppState = Arc<App>;

impl App {
    async fn new(config: Config) -> anyhow::Result<AppState> {
        let db = PgPoolOptions::new()
            .max_connections(10)
            .connect(&config.database_url)
            .await?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("typo-blue/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()?;
        let mut client_config = ClientConfig {
            user_agent: format!(
                "typo-blue/{} (+{})",
                env!("CARGO_PKG_VERSION"),
                config.site_url
            ),
            ..ClientConfig::default()
        };
        if config.allow_private_network {
            client_config.allow_private = vec!["0.0.0.0/0".parse()?, "::/0".parse()?];
        }
        let client = Client::new(client_config)?;
        let fetcher = Arc::new(Fetcher::new(client.clone(), Scheme::DraftCavage));
        let kv = ojak_postgres::PostgresKvStore::with_table(db.clone(), "ojak_kv")
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let instance_key = federation::instance::InstanceKey::load(&db).await?;
        let federation = federation::federation(config.federation_origin(), fetcher.clone(), kv)?;
        let deliverer = Deliverer::new(
            PostgresQueue::with_table(db.clone(), "ojak_delivery")
                .map_err(|error| anyhow::anyhow!("{error}"))?,
            CachingSenderKeys::new(
                federation::DbSenderKeys { db: db.clone() },
                Duration::from_secs(10 * 60),
            ),
            client,
            DelivererConfig::default(),
        );
        let inbox_queue = ojak::queue::shared(
            PostgresQueue::with_table(db.clone(), "ojak_inbox")
                .map_err(|error| anyhow::anyhow!("{error}"))?,
        );
        let r2 = config
            .r2
            .as_ref()
            .map(|r2| images::R2::new(r2, http.clone()))
            .transpose()?;
        Ok(Arc::new(App {
            mailer: email::Mailer::new(config.mail.clone(), http.clone()),
            templates: templates::environment(&config),
            config,
            db,
            http,
            r2,
            fetcher,
            deliverer,
            inbox_queue,
            instance_key,
            federation,
        }))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        // Colour only for a terminal, not the log files launchd writes.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let command = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "serve".to_owned());
    match command.as_str() {
        "migrate" => {
            let url =
                std::env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("set DATABASE_URL"))?;
            let db = PgPool::connect(&url).await?;
            migrate::run(&db).await?;
            println!("Migrations applied");
            Ok(())
        }
        "serve" => serve().await,
        other => {
            eprintln!("Unknown command {other}. Usage: typo-blue [serve|migrate]");
            std::process::exit(2);
        }
    }
}

async fn serve() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let app = App::new(config).await?;
    let (stop_tx, stop_rx) = watch::channel(false);
    let stopped = move || {
        let mut rx = stop_rx.clone();
        async move {
            let _ = rx.wait_for(|stop| *stop).await;
        }
    };

    // Ojak spawns no tasks of its own: delivery, received activities, email
    // and cleanup are ours to run. Each finishes what is in hand on stop.
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn({
        let app = app.clone();
        let stop = stopped();
        async move { app.deliverer.run_until(stop).await }
    });
    tasks.spawn({
        // Polled each second when idle, so that a follow is accepted
        // promptly; a claim on an empty queue is one cheap query.
        let worker = InboxWorker::new(app.federation.clone(), app.clone(), app.inbox_queue.clone())
            .with_config(InboxWorkerConfig {
                idle_poll: Duration::from_secs(1),
                ..InboxWorkerConfig::default()
            });
        let stop = stopped();
        async move { worker.run_until(stop).await }
    });
    tasks.spawn(email::run_worker(app.clone(), stopped()));
    tasks.spawn(cleanup(app.clone(), stopped()));

    let listener = tokio::net::TcpListener::bind(&app.config.listen).await?;
    tracing::info!("serving {} on {}", app.config.site_url, app.config.listen);
    axum::serve(
        listener,
        web::router(app.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        tracing::info!("shutting down");
        let _ = stop_tx.send(true);
    })
    .await?;
    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM can be listened for");
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
}

/// Hourly: images left behind, expired cache entries, and deliveries given
/// up on long ago.
async fn cleanup(app: AppState, stop: impl std::future::Future<Output = ()>) {
    tokio::pin!(stop);
    loop {
        match images::delete_abandoned(&app).await {
            Ok(0) => {}
            Ok(count) => tracing::info!("deleted {count} abandoned images"),
            Err(error) => tracing::error!("deleting abandoned images: {error:#}"),
        }
        let _ = sqlx::query("DELETE FROM ojak_kv WHERE expires_at <= now()")
            .execute(&app.db)
            .await;
        for table in ["ojak_delivery", "ojak_inbox"] {
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE failed_at < now() - interval '30 days'"
            )))
            .execute(&app.db)
            .await;
        }
        tokio::select! {
            () = &mut stop => return,
            () = tokio::time::sleep(Duration::from_secs(60 * 60)) => {}
        }
    }
}
