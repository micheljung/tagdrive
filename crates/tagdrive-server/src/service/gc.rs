//! Garbage collection and startup recovery (plan §3.10, §3.10a).
//!
//! - Superseded-revision reaper: revisions superseded more than `gc.grace` ago are deleted, their hashes enqueued.
//! - Expired-lease reaper: per batch tx, delete expired leases, refund charged sizes, enqueue hashes.
//! - Sweep: candidates enqueued more than `gc.grace` ago, **per hash** under `HashLocks[h]`: a short tx deletes the
//!   `blocks` row iff no manifest and no lease references it and removes the candidate; after commit the file is
//!   unlinked (still under the lock). No transaction spans a batch.
//!   A candidate without a `blocks` row whose hash nothing references is an orphan file (promoted, but the lease
//!   tx never committed): its file is unlinked the same way.
//! - Orphan scan ([`StorageService::scan_orphans`]): every maintenance pass lists `gc.orphan_scan_dirs` of the
//!   65 536 `ab/cd/` prefix directories (round robin, cursor persisted in `schema_meta`) and enqueues block files
//!   without a `blocks` row. Bounded work per pass; a full cycle covers every file (default ≈ 21 h), so files
//!   orphaned by a crash between promote and the lease tx are eventually collected.
//! - [`StorageService::recover`]: startup recovery before the listener binds.

use serde::Serialize;
use tagdrive_blockstore::BlockStore as _;
use tagdrive_core::api::UploadState;
use tagdrive_core::BlockHash;
use tagdrive_db::uploads::status;

use super::storage::{remove_file_if_exists, StorageService};
use super::{ServiceError, ServiceResult};

/// Prometheus counter: block files deleted by the sweep.
pub const METRIC_GC_DELETED: &str = "tagdrive_gc_blocks_deleted_total";

const REAP_BATCH: i64 = 100;
const LEASE_BATCH: i64 = 500;
const SWEEP_BATCH: i64 = 500;

/// Number of `ab/cd/` prefix directories.
const PREFIX_DIRS: u32 = 65_536;

/// `schema_meta` key of the orphan-scan position (next prefix directory index).
pub const ORPHAN_SCAN_CURSOR: &str = "orphan_scan_cursor";

/// Result of one GC pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct GcReport {
    pub revisions_reaped: u64,
    pub leases_reaped: u64,
    pub candidates_checked: u64,
    pub blocks_deleted: u64,
}

/// Result of startup recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecoveryReport {
    pub staging_files_removed: u64,
    pub holders_released: u64,
    pub users_recomputed: u64,
    /// Sessions in `processing` whose completion tasks must be re-spawned (after the listener is up).
    pub processing: Vec<String>,
}

fn hash_of(bytes: &[u8]) -> ServiceResult<BlockHash> {
    Ok(BlockHash::from_bytes(bytes.try_into().map_err(|_| {
        ServiceError::Internal("malformed block hash in database".into())
    })?))
}

impl StorageService {
    /// Superseded revisions older than the grace period → deleted (hashes enqueued in the same tx).
    pub async fn reap_superseded(&self, now: i64) -> ServiceResult<u64> {
        let cutoff = now - self.settings().grace_ms;
        let mut total = 0;
        loop {
            let mut tx = self.db().begin_write().await?;
            let n =
                tagdrive_db::revisions::reap_superseded_before(&mut tx, cutoff, REAP_BATCH, now)
                    .await?;
            tx.commit().await?;
            total += n;
            if n < REAP_BATCH as u64 {
                return Ok(total);
            }
        }
    }

    /// Expired leases → deleted, charged sizes refunded, hashes enqueued (one tx per batch).
    pub async fn reap_expired_leases(&self, now: i64) -> ServiceResult<u64> {
        let mut total = 0;
        loop {
            let mut tx = self.db().begin_write().await?;
            let n = tagdrive_db::leases::reap_expired(&mut tx, now, LEASE_BATCH)
                .await?
                .len() as u64;
            tx.commit().await?;
            total += n;
            if n < LEASE_BATCH as u64 {
                return Ok(total);
            }
        }
    }

    /// Sweep due candidates, one hash at a time (lock → short tx → unlink → unlock). Returns (checked, deleted).
    pub async fn sweep(&self, now: i64) -> ServiceResult<(u64, u64)> {
        let cutoff = now - self.settings().grace_ms;
        let (mut checked, mut deleted) = (0, 0);
        loop {
            let due = {
                let mut conn = self.db().read().await?;
                tagdrive_db::gc::due(&mut conn, cutoff, SWEEP_BATCH).await?
            };
            for raw in &due {
                let hash = hash_of(raw)?;
                let _guard = self.locks().lock(&hash).await;
                let started = std::time::Instant::now();
                let mut tx = self.db().begin_write().await?;
                let removed = tagdrive_db::gc::delete_block_if_unreferenced(&mut tx, raw).await?;
                // No row and no reference: an orphan file (or nothing at all); safe under the hash lock, which
                // every promote holds until its lease tx committed.
                let orphan = !removed
                    && tagdrive_db::blocks::get(&mut tx, raw).await?.is_none()
                    && !tagdrive_db::blocks::is_referenced(&mut tx, raw).await?;
                tagdrive_db::gc::remove(&mut tx, raw).await?;
                tx.commit().await?;
                super::metrics::observe_tx("gc_sweep", started);
                if orphan {
                    if self.blocks().has(&hash).await? {
                        self.blocks().delete(&hash).await?;
                        deleted += 1;
                    }
                } else if removed {
                    self.blocks().delete(&hash).await?;
                    deleted += 1;
                }
                checked += 1;
            }
            if (due.len() as i64) < SWEEP_BATCH {
                break;
            }
        }
        if deleted > 0 {
            metrics::counter!(METRIC_GC_DELETED).increment(deleted);
        }
        Ok((checked, deleted))
    }

    /// Orphan scan (see module docs): lists the next `dirs` prefix directories and enqueues every block file
    /// without a `blocks` row (keeping an existing candidate's grace clock). Returns how many were enqueued.
    pub async fn scan_orphans(&self, now: i64, dirs: u32) -> ServiceResult<u64> {
        if dirs == 0 {
            return Ok(0);
        }
        let start = {
            let mut conn = self.db().read().await?;
            tagdrive_db::meta::get(&mut conn, ORPHAN_SCAN_CURSOR)
                .await?
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0)
                % PREFIX_DIRS
        };
        let dirs = dirs.min(PREFIX_DIRS);
        let io = |e: std::io::Error| ServiceError::Internal(format!("orphan scan: {e}"));
        let mut enqueued = 0;
        for i in 0..dirs {
            let idx = (start + i) % PREFIX_DIRS;
            let dir = self
                .blocks()
                .blocks_dir()
                .join(format!("{:02x}", idx >> 8))
                .join(format!("{:02x}", idx & 0xff));
            let mut rd = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e)),
            };
            let mut orphans = Vec::new();
            while let Some(entry) = rd.next_entry().await.map_err(io)? {
                let Ok(hash) = entry.file_name().to_string_lossy().parse::<BlockHash>() else {
                    continue; // not a block file (fsck reports it)
                };
                if self.blocks().block_path(&hash) != entry.path() {
                    continue;
                }
                let mut conn = self.db().read().await?;
                if tagdrive_db::blocks::get(&mut conn, hash.as_bytes())
                    .await?
                    .is_none()
                {
                    orphans.push(hash);
                }
            }
            if !orphans.is_empty() {
                let mut tx = self.db().begin_write().await?;
                for h in &orphans {
                    if tagdrive_db::gc::enqueue_if_absent(&mut tx, h.as_bytes(), now).await? {
                        enqueued += 1;
                    }
                }
                tx.commit().await?;
            }
        }
        let mut tx = self.db().begin_write().await?;
        tagdrive_db::meta::set(
            &mut tx,
            ORPHAN_SCAN_CURSOR,
            &((start + dirs) % PREFIX_DIRS).to_string(),
        )
        .await?;
        tx.commit().await?;
        Ok(enqueued)
    }

    /// One full GC pass: reapers, then the sweep.
    pub async fn gc_pass(&self, now: i64) -> ServiceResult<GcReport> {
        let started = std::time::Instant::now();
        let revisions_reaped = self.reap_superseded(now).await?;
        let leases_reaped = self.reap_expired_leases(now).await?;
        let (candidates_checked, blocks_deleted) = self.sweep(now).await?;
        metrics::histogram!(super::metrics::GC_RUN_DURATION)
            .record(started.elapsed().as_secs_f64());
        Ok(GcReport {
            revisions_reaped,
            leases_reaped,
            candidates_checked,
            blocks_deleted,
        })
    }

    /// §3.10a startup recovery (before the listener binds; `blocks/.tmp` was cleared when the store opened):
    /// delete staging files of finished or unknown sessions, release leases held by finished or unknown sessions
    /// (enqueuing GC candidates), recompute every user's `pending_bytes` from the model (no PUT is in flight), and
    /// return the `processing` sessions to re-spawn.
    pub async fn recover(&self) -> ServiceResult<RecoveryReport> {
        let mut report = RecoveryReport::default();
        let active = |s: Option<&str>| {
            s.and_then(UploadState::parse)
                .is_some_and(|st| !st.is_terminal())
        };
        let staging = self.settings().staging_dir.clone();
        let mut dir = tokio::fs::read_dir(&staging)
            .await
            .map_err(|e| ServiceError::Internal(format!("read staging dir: {e}")))?;
        while let Some(entry) = dir
            .next_entry()
            .await
            .map_err(|e| ServiceError::Internal(format!("read staging dir: {e}")))?
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let session = match name.strip_suffix(".part") {
                Some(id) => {
                    let mut conn = self.db().read().await?;
                    tagdrive_db::uploads::get(&mut conn, id)
                        .await?
                        .map(|s| s.status)
                }
                None => None,
            };
            if !active(session.as_deref()) {
                remove_file_if_exists(&entry.path())
                    .await
                    .map_err(|e| ServiceError::Internal(format!("remove staging file: {e}")))?;
                report.staging_files_removed += 1;
            }
        }
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        for holder in tagdrive_db::leases::upload_holders(&mut tx).await? {
            let st = tagdrive_db::uploads::get(&mut tx, &holder)
                .await?
                .map(|s| s.status);
            if !active(st.as_deref()) {
                tagdrive_db::leases::release_holder(&mut tx, &holder, now).await?;
                report.holders_released += 1;
            }
        }
        report.users_recomputed = tagdrive_db::users::recompute_pending_all(&mut tx).await?;
        report.processing = tagdrive_db::uploads::list_by_status(&mut tx, status::PROCESSING)
            .await?
            .into_iter()
            .map(|s| s.id)
            .collect();
        tx.commit().await?;
        Ok(report)
    }
}
