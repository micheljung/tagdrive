//! Prometheus metric names (plan §7) and recording helpers. Counters are emitted where events happen; the state
//! gauges (`tagdrive_upload_sessions_active`, `tagdrive_leases_active`, `tagdrive_pending_bytes_total`,
//! `tagdrive_gc_candidates`, `process_resident_memory_bytes`) are computed when `/metrics` is scraped
//! ([`refresh_gauges`]), so they cost nothing while no metrics listener is configured.

use std::time::Instant;

use tagdrive_db::Db;

pub const HTTP_REQUESTS: &str = "tagdrive_http_requests_total";
pub const HTTP_DURATION: &str = "tagdrive_http_request_duration_seconds";
pub const UPLOAD_SESSIONS_ACTIVE: &str = "tagdrive_upload_sessions_active";
pub const LEASES_ACTIVE: &str = "tagdrive_leases_active";
pub const PENDING_BYTES: &str = "tagdrive_pending_bytes_total";
pub const GC_CANDIDATES: &str = "tagdrive_gc_candidates";
pub const GC_RUN_DURATION: &str = "tagdrive_gc_run_duration_seconds";
pub const PERMIT_WAIT: &str = "tagdrive_permit_wait_seconds";
pub const DB_TX_DURATION: &str = "tagdrive_db_tx_duration_seconds";
pub const PROCESS_RSS: &str = "process_resident_memory_bytes";

/// Histogram buckets (seconds) shared by all duration metrics.
pub const DURATION_BUCKETS: &[f64] = &[
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

/// Records the duration of a writer transaction of `kind` (`commit`, `upload_commit`, `block_lease`, `gc_sweep`),
/// measured from `begin_write` (including the wait for the writer connection) to `COMMIT`.
pub fn observe_tx(kind: &'static str, started: Instant) {
    metrics::histogram!(DB_TX_DURATION, "kind" => kind).record(started.elapsed().as_secs_f64());
}

/// Records how long a request or task waited for a permit of `kind` (`json_body`, `ingest`).
pub fn observe_permit_wait(kind: &'static str, started: Instant) {
    metrics::histogram!(PERMIT_WAIT, "kind" => kind).record(started.elapsed().as_secs_f64());
}

/// Sets the state gauges from the database (reader connection) and `/proc/self/status`.
pub async fn refresh_gauges(db: &Db) {
    match read_gauges(db).await {
        Ok((sessions, leases, pending, candidates)) => {
            metrics::gauge!(UPLOAD_SESSIONS_ACTIVE).set(sessions as f64);
            metrics::gauge!(LEASES_ACTIVE).set(leases as f64);
            metrics::gauge!(PENDING_BYTES).set(pending as f64);
            metrics::gauge!(GC_CANDIDATES).set(candidates as f64);
        }
        Err(e) => tracing::warn!(error = %e, "metrics: cannot read gauges"),
    }
    if let Some(rss) = resident_bytes() {
        metrics::gauge!(PROCESS_RSS).set(rss as f64);
    }
}

async fn read_gauges(db: &Db) -> tagdrive_db::Result<(i64, i64, i64, i64)> {
    let mut conn = db.read().await?;
    Ok((
        tagdrive_db::uploads::count_all_active(&mut conn).await?,
        tagdrive_db::leases::count_all(&mut conn).await?,
        tagdrive_db::users::total_pending(&mut conn).await?,
        tagdrive_db::gc::count(&mut conn).await?,
    ))
}

/// `VmRSS` of this process in bytes (Linux only).
fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()?;
    Some(kb * 1024)
}
