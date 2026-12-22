//! Router construction and the `serve` startup sequence (§3.10a):
//!
//! 1. [`acquire_data_dir_lock`] — exclusive `flock(<data_dir>/LOCK)`; single process per data dir.
//! 2. [`open_database`] — open the SQLite pools, apply migrations and check/seed `schema_meta`.
//! 3. [`AppState::new`] opens the block store (clearing `blocks/.tmp`), then [`run_startup_recovery`] — staging
//!    cleanup, release of finished sessions' leases, `pending_bytes` recompute. Completes **before** the listener
//!    binds, so no request observes partially recovered state.
//! 4. [`bind_listener`] (+ optional [`start_metrics_listener`]).
//! 5. [`spawn_background_tasks`] — OIDC discovery (with backoff), auth maintenance (expired sessions/logins),
//!    re-spawned supervised completion tasks for `processing` sessions, and the maintenance/GC loop.
//! 6. Serve until SIGTERM/ctrl-c, then graceful shutdown bounded by `server.shutdown_timeout_secs`.

use std::fs::{File, TryLockError};
use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context as _};
use axum::extract::{MatchedPath, Request};
use axum::routing::get;
use axum::Router;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use tagdrive_core::{Clock, SystemClock};
use tagdrive_db::{meta, Db};

use crate::config::Config;
use crate::hooks::CommitHooks;
use crate::service::gc::RecoveryReport;
use crate::state::AppState;
use crate::{api, auth, maintenance, service, spa};

/// Builds the full HTTP router.
pub fn build_router(state: AppState) -> Router {
    build_router_with(state, None)
}

/// [`build_router`] plus `extra` routes merged at the root (test server control routes).
pub fn build_router_with(state: AppState, extra: Option<Router<AppState>>) -> Router {
    Router::new()
        .merge(extra.unwrap_or_default())
        .route("/healthz", get(api::health::healthz))
        .route("/readyz", get(api::health::readyz))
        .merge(auth::oidc::router())
        .nest("/api/v1", api::v1_router())
        // Embedded SPA: client routes → index.html, hashed assets immutable; /api and /auth stay JSON 404 (AC22).
        .fallback(spa::fallback)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::csrf::middleware,
        ))
        .with_state(state)
        .layer(axum::middleware::from_fn(spa::security_headers))
        .layer(axum::middleware::from_fn(http_metrics))
        .layer(TraceLayer::new_for_http().make_span_with(|req: &Request| {
            // Route template only: no raw path, query string, headers or cookies in logs.
            let route = req
                .extensions()
                .get::<MatchedPath>()
                .map_or("<unmatched>", MatchedPath::as_str);
            let request_id = req
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            tracing::info_span!("http", method = %req.method(), route, request_id)
        }))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
}

/// Records `tagdrive_http_requests_total{route,status}` and `tagdrive_http_request_duration_seconds{route}` (route
/// template only, so label cardinality is bounded; unmatched paths count as `fallback`). A no-op without a metrics
/// listener (no recorder installed).
async fn http_metrics(req: Request, next: axum::middleware::Next) -> axum::response::Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "fallback".to_owned(), |m| m.as_str().to_owned());
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16().to_string();
    metrics::histogram!(service::metrics::HTTP_DURATION, "route" => route.clone())
        .record(started.elapsed().as_secs_f64());
    metrics::counter!(service::metrics::HTTP_REQUESTS, "route" => route, "status" => status)
        .increment(1);
    resp
}

/// Holds `<data_dir>/LOCK` for the lifetime of the process.
#[derive(Debug)]
pub struct DataDirLock {
    _file: File,
}

/// Step 1: create the data dir and take an exclusive, non-blocking advisory lock on `<data_dir>/LOCK`.
pub fn acquire_data_dir_lock(data_dir: &Path) -> anyhow::Result<DataDirLock> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("create data dir {}", data_dir.display()))?;
    let path = data_dir.join("LOCK");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(DataDirLock { _file: file }),
        Err(TryLockError::WouldBlock) => bail!(
            "data dir {} is locked by another tagdrive process",
            data_dir.display()
        ),
        Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("lock {}", path.display())),
    }
}

/// SQLite database file inside the data dir.
pub const DB_FILE: &str = "tagdrive.db";

/// Step 2: open `<data_dir>/tagdrive.db` (migrations run on open) and check/seed `schema_meta`.
///
/// `chunker` and `name_key_version` are written on first start; if a stored value differs from this binary's, the
/// server refuses to start (manifests or `name_key`s would be inconsistent without a migration).
pub async fn open_database(config: &Config) -> anyhow::Result<Db> {
    let path = config.storage.data_dir.join(DB_FILE);
    let db = Db::open(&path)
        .await
        .with_context(|| format!("open database {}", path.display()))?;
    check_schema_meta(&db).await?;
    Ok(db)
}

/// Seeds or verifies `schema_meta` (`chunker`, `name_key_version`).
pub async fn check_schema_meta(db: &Db) -> anyhow::Result<()> {
    let expected = [
        (meta::CHUNKER, tagdrive_core::chunk::CHUNKER_ID),
        (
            meta::NAME_KEY_VERSION,
            tagdrive_core::name::NAME_KEY_VERSION,
        ),
    ];
    let mut tx = db.begin_write().await?;
    for (key, want) in expected {
        match meta::get(&mut tx, key).await? {
            None => {
                meta::set(&mut tx, key, want).await?;
            }
            Some(have) if have == want => {}
            Some(have) => bail!(
                "schema_meta.{key} is {have:?} but this tagdrive binary uses {want:?}; \
                 refusing to start (a data migration is required)"
            ),
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Step 3 (§3.10a): startup recovery before the listener binds. Returns the `processing` sessions to re-spawn.
pub async fn run_startup_recovery(state: &AppState) -> anyhow::Result<RecoveryReport> {
    let report = state
        .storage()
        .recover()
        .await
        .map_err(|e| anyhow::anyhow!("startup recovery: {e}"))?;
    tracing::info!(
        staging_files_removed = report.staging_files_removed,
        holders_released = report.holders_released,
        processing = report.processing.len(),
        "startup recovery complete"
    );
    Ok(report)
}

/// Step 4: bind the main HTTP listener.
pub async fn bind_listener(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))
}

/// Optional separate Prometheus listener (`server.metrics_bind`). Installs the global metrics recorder; state gauges
/// are refreshed from `db` on every scrape ([`service::metrics::refresh_gauges`]).
pub async fn start_metrics_listener(
    addr: SocketAddr,
    db: Db,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let handle = PrometheusBuilder::new()
        .set_buckets(service::metrics::DURATION_BUCKETS)
        .context("metrics buckets")?
        .install_recorder()
        .context("install metrics recorder")?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind metrics {addr}"))?;
    tracing::info!(%addr, "metrics listener started");
    let upkeep = handle.clone();
    let mut upkeep_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tick.tick() => upkeep.run_upkeep(),
                _ = wait_for(&mut upkeep_shutdown) => break,
            }
        }
    });
    let router =
        Router::new()
            .route(
                "/metrics",
                get(
                    |axum::extract::State((h, db)): axum::extract::State<(
                        PrometheusHandle,
                        Db,
                    )>| async move {
                        service::metrics::refresh_gauges(&db).await;
                        h.render()
                    },
                ),
            )
            .with_state((handle, db));
    let mut rx = shutdown;
    Ok(tokio::spawn(async move {
        let res = axum::serve(listener, router)
            .with_graceful_shutdown(async move { wait_for(&mut rx).await })
            .await;
        if let Err(e) = res {
            tracing::error!(error = %e, "metrics listener failed");
        }
    }))
}

/// Interval of the auth maintenance task (expired sessions and pending logins).
const AUTH_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(300);

/// Step 5: background tasks that run after the listener is up: OIDC discovery (retried with backoff), auth
/// maintenance, re-spawned completion tasks for `processing` upload sessions, and the maintenance/GC loop.
pub fn spawn_background_tasks(state: &AppState, recovery: RecoveryReport) {
    for id in recovery.processing {
        state.storage().spawn_completion(id, None);
    }
    maintenance::spawn(state);
    let s = state.clone();
    tokio::spawn(async move {
        s.oidc().discover_with_retry(s.shutdown_signal()).await;
    });
    let s = state.clone();
    tokio::spawn(async move {
        let mut shutdown = s.shutdown_signal();
        let mut tick = tokio::time::interval(AUTH_MAINTENANCE_INTERVAL);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                () = wait_for(&mut shutdown) => break,
            }
            match auth::cleanup_expired(&s).await {
                Ok((sessions, logins)) if sessions + logins > 0 => {
                    tracing::debug!(sessions, logins, "removed expired sessions/logins");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = format!("{e:#}"), "auth maintenance failed"),
            }
            s.notify().prune();
        }
    });
}

async fn wait_for(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// Resolves on SIGTERM or ctrl-c.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!(error = %e, "cannot install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}

/// Injection points for [`serve_with`]: the clock, test hooks and extra routes (test server only).
pub struct ServeOptions {
    pub clock: Arc<dyn Clock>,
    pub hooks: CommitHooks,
    pub extra_routes: Option<Router<AppState>>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            hooks: CommitHooks::default(),
            extra_routes: None,
        }
    }
}

/// Runs the server (startup sequence in the module docs) until a shutdown signal.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    serve_with(config, ServeOptions::default()).await
}

/// [`serve`] with explicit [`ServeOptions`].
pub async fn serve_with(config: Config, opts: ServeOptions) -> anyhow::Result<()> {
    if !config.secure_cookies() {
        tracing::warn!("server.public_url is http:// (allow_insecure_http): cookies are not Secure — development only");
    }
    let _lock = acquire_data_dir_lock(&config.storage.data_dir)?;
    let db = open_database(&config).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let bind = config.server.bind;
    let metrics_bind = config.server.metrics_bind;
    let shutdown_timeout = Duration::from_secs(config.server.shutdown_timeout_secs);
    let state = AppState::new(config, db, opts.clock, shutdown_rx.clone(), opts.hooks).await?;
    let recovery = run_startup_recovery(&state).await?;

    let listener = bind_listener(bind).await?;
    let metrics_task = match metrics_bind {
        Some(addr) => {
            Some(start_metrics_listener(addr, state.db().clone(), shutdown_rx.clone()).await?)
        }
        None => None,
    };
    tracing::info!(
        bind = %listener.local_addr()?,
        public_url = %state.config().server.public_url.as_ref().map(|u| u.as_str()).unwrap_or_default(),
        data_dir = %state.config().storage.data_dir.display(),
        "tagdrive listening"
    );
    spawn_background_tasks(&state, recovery);
    let router = build_router_with(state, opts.extra_routes);

    let mut graceful_rx = shutdown_rx.clone();
    let server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { wait_for(&mut graceful_rx).await })
            .into_future(),
    );
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("shutdown signal received; draining connections");
        let _ = shutdown_tx.send(true);
    });

    let mut deadline_rx = shutdown_rx;
    let deadline = async move {
        wait_for(&mut deadline_rx).await;
        tokio::time::sleep(shutdown_timeout).await;
    };
    tokio::pin!(server);
    let result = tokio::select! {
        res = &mut server => res.context("server task")?.context("http server"),
        () = deadline => {
            tracing::warn!(timeout = ?shutdown_timeout, "graceful shutdown timed out; aborting connections");
            server.abort();
            Ok(())
        }
    };
    if let Some(task) = metrics_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
    tracing::info!("tagdrive stopped");
    result
}

/// Multi-threaded runtime sized for the RSS budget (§3.13): `min(cpus, 4)` workers, 16 blocking threads.
pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpus.min(4))
        .max_blocking_threads(16)
        .thread_name("tagdrive-worker")
        .enable_all()
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn schema_meta_seeded_then_mismatch_refused() {
        let dir = tagdrive_testkit::temp_dir();
        let db = Db::open(&dir.path().join(DB_FILE)).await.unwrap();
        check_schema_meta(&db).await.unwrap();
        check_schema_meta(&db).await.unwrap();
        let mut conn = db.writer.acquire().await.unwrap();
        assert_eq!(
            meta::get(&mut conn, meta::CHUNKER)
                .await
                .unwrap()
                .as_deref(),
            Some(tagdrive_core::chunk::CHUNKER_ID)
        );
        meta::set(&mut conn, meta::NAME_KEY_VERSION, "old")
            .await
            .unwrap();
        drop(conn);
        let err = check_schema_meta(&db).await.unwrap_err().to_string();
        assert!(
            err.contains("name_key_version") && err.contains("refusing to start"),
            "{err}"
        );
    }

    #[test]
    fn data_dir_lock_is_exclusive() {
        let dir = tagdrive_testkit::temp_dir();
        let lock = acquire_data_dir_lock(dir.path()).unwrap();
        let err = acquire_data_dir_lock(dir.path()).unwrap_err().to_string();
        assert!(err.contains("locked by another tagdrive process"), "{err}");
        drop(lock);
        acquire_data_dir_lock(dir.path()).unwrap();
    }
}
