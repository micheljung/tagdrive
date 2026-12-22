//! Periodic maintenance (every `gc.interval`): upload-session expiry, trash retention purge (via the drive
//! service, which enqueues GC candidates and adjusts usage), GC (superseded-revision reaper → expired-lease reaper →
//! per-hash sweep), the bounded orphan block-file scan, change-feed and idempotency-record pruning, and retention of
//! finished upload-session rows (`upload.finished_retention_hours`).

use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;

use crate::service::gc::GcReport;
use crate::service::ServiceResult;
use crate::state::AppState;

/// Result of one maintenance pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct MaintenanceReport {
    pub uploads_expired: u64,
    /// Finished upload-session rows deleted by retention.
    pub uploads_pruned: u64,
    pub trash_nodes_purged: u64,
    pub gc: GcReport,
    /// Block files without a `blocks` row enqueued for GC by the orphan scan.
    pub orphans_enqueued: u64,
    pub changes_pruned: u64,
    pub idempotency_pruned: u64,
}

/// Runs every maintenance step once at the state clock's current time.
pub async fn run_once(state: &AppState) -> ServiceResult<MaintenanceReport> {
    let now = state.clock().now_ms();
    let storage = state.storage();
    let uploads_expired = storage.expire_uploads(now).await?;
    let trash_nodes_purged = state.drive().purge_expired(now).await?;
    let uploads_pruned = storage.prune_finished_uploads(now).await?;
    let gc = storage.gc_pass(now).await?;
    let orphans_enqueued = storage
        .scan_orphans(now, storage.settings().orphan_scan_dirs)
        .await?;
    let changes_pruned = state.drive().prune_changes(now).await?;
    let idempotency_pruned = state.drive().prune_idempotency(now).await?;
    Ok(MaintenanceReport {
        uploads_expired,
        uploads_pruned,
        trash_nodes_purged,
        gc,
        orphans_enqueued,
        changes_pruned,
        idempotency_pruned,
    })
}

/// Spawns the maintenance loop (first pass after one interval); stops on shutdown.
pub fn spawn(state: &AppState) {
    let s = state.clone();
    let period = s.config().gc.interval();
    tokio::spawn(async move {
        let mut shutdown = s.shutdown_signal();
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                () = wait_for(&mut shutdown) => break,
            }
            match run_once(&s).await {
                Ok(r) if r.gc.blocks_deleted + r.gc.revisions_reaped + r.trash_nodes_purged > 0 => {
                    tracing::debug!(?r, "maintenance pass");
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "maintenance pass failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
}

async fn wait_for(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}
