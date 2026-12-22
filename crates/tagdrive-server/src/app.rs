//! Router construction and the `serve` startup sequence (§3.10a):
//!
//! 1. [`acquire_data_dir_lock`] — exclusive `flock(<data_dir>/LOCK)`; single process per data dir.
//! 2. [`run_migrations`] — open the SQLite pool and apply migrations (M2).
//! 3. [`run_startup_recovery`] — tmp/staging cleanup, lease release, pending recompute (M4a). Completes **before**
//!    the listener binds, so no request observes partially recovered state.
//! 4. [`bind_listener`] (+ optional [`start_metrics_listener`]).
//! 5. [`spawn_background_tasks`] — supervised completion tasks for `processing` sessions, maintenance/GC loop (M4a).
//! 6. Serve until SIGTERM/ctrl-c, then graceful shutdown bounded by `server.shutdown_timeout_secs`.

use std::fs::{File, TryLockError};
use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::path::Path;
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

use crate::api;
use crate::config::Config;
use crate::state::AppState;

/// Builds the full HTTP router.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(api::health::healthz))
        .route("/readyz", get(api::health::readyz))
        .nest("/api/v1", api::v1_router())
        .with_state(state)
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

/// Step 2 (M2): open the database pool and apply migrations. No database yet.
pub async fn run_migrations(_config: &Config) -> anyhow::Result<()> {
    Ok(())
}

/// Step 3 (M4a, §3.10a): startup recovery before the listener binds. Nothing to recover yet.
pub async fn run_startup_recovery(_config: &Config) -> anyhow::Result<()> {
    Ok(())
}

/// Step 4: bind the main HTTP listener.
pub async fn bind_listener(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))
}

/// Optional separate Prometheus listener (`server.metrics_bind`). Installs the global metrics recorder.
pub async fn start_metrics_listener(
    addr: SocketAddr,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let handle = PrometheusBuilder::new()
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
        Router::new().route(
            "/metrics",
            get(
                |axum::extract::State(h): axum::extract::State<PrometheusHandle>| async move {
                    h.render()
                },
            ),
        );
    let router = router.with_state(handle);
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

/// Step 5 (M4a): background tasks that run after the listener is up. None yet.
pub fn spawn_background_tasks(_state: &AppState) {}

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

/// Runs the server (startup sequence in the module docs) until a shutdown signal.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    if !config.secure_cookies() {
        tracing::warn!("server.public_url is http:// (allow_insecure_http): cookies are not Secure — development only");
    }
    let _lock = acquire_data_dir_lock(&config.storage.data_dir)?;
    run_migrations(&config).await?;
    run_startup_recovery(&config).await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let listener = bind_listener(config.server.bind).await?;
    let metrics_task = match config.server.metrics_bind {
        Some(addr) => Some(start_metrics_listener(addr, shutdown_rx.clone()).await?),
        None => None,
    };
    let shutdown_timeout = Duration::from_secs(config.server.shutdown_timeout_secs);
    let state = AppState::new(config, shutdown_rx.clone());
    tracing::info!(
        bind = %listener.local_addr()?,
        public_url = %state.config().server.public_url.as_ref().map(|u| u.as_str()).unwrap_or_default(),
        data_dir = %state.config().storage.data_dir.display(),
        "tagdrive listening"
    );
    spawn_background_tasks(&state);

    let mut graceful_rx = shutdown_rx.clone();
    let server = tokio::spawn(
        axum::serve(listener, build_router(state))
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

#[cfg(test)]
mod tests {
    use super::*;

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
