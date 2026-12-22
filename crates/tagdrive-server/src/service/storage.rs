//! [`StorageService`]: block store, hash locks, ingest permits and upload-session locks shared by the block PUT path
//! ([`super::ingest`]), commits ([`super::commit`]), upload sessions ([`super::uploads`]), downloads and GC
//! ([`super::gc`]).
//!
//! Lock ordering (plan §3.2): at most one `HashLocks[h]` at a time, always acquired **before** the writer
//! connection; multi-hash transactions (commit) take no stripe lock.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dashmap::DashMap;
use tagdrive_blockstore::{FsBlockStore, HashLocks};
use tagdrive_core::Clock;
use tagdrive_db::Db;
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

use super::{DriveService, ServiceError, ServiceResult};
use crate::config::Config;
use crate::hooks::{CommitHooks, HookPoint};

/// Staging files of upload sessions: `<data_dir>/staging/<upload id>.part`.
pub const STAGING_DIR: &str = "staging";

const SEC_MS: i64 = 1000;
const HOUR_MS: i64 = 3600 * SEC_MS;

/// Settings derived from [`Config`].
#[derive(Debug, Clone)]
pub struct StorageSettings {
    /// Lifetime of a direct (PUT) lease.
    pub lease_ttl_ms: i64,
    /// GC grace (candidate age before sweep; superseded-revision retention).
    pub grace_ms: i64,
    /// Upload session idle expiry.
    pub upload_ttl_ms: i64,
    /// Finished (`committed`/`failed`/`aborted`) session rows are deleted this long after their last activity.
    pub upload_finished_retention_ms: i64,
    pub max_active_sessions: i64,
    pub manifest_page_rows: i64,
    /// Maximum bytes of one upload `PATCH` body.
    pub patch_max_bytes: u64,
    pub staging_dir: PathBuf,
    /// Prefix directories scanned for orphan block files per maintenance pass (0 = off).
    pub orphan_scan_dirs: u32,
}

impl StorageSettings {
    pub fn from_config(c: &Config) -> Self {
        let ms = |secs: u64| i64::try_from(secs).unwrap_or(i64::MAX / SEC_MS) * SEC_MS;
        Self {
            lease_ttl_ms: ms(c.gc.lease_ttl_secs),
            grace_ms: ms(c.gc.grace_secs),
            upload_ttl_ms: i64::try_from(c.upload.session_ttl_hours)
                .unwrap_or(i64::MAX / HOUR_MS)
                .saturating_mul(HOUR_MS),
            upload_finished_retention_ms: i64::try_from(c.upload.finished_retention_hours)
                .unwrap_or(i64::MAX / HOUR_MS)
                .saturating_mul(HOUR_MS),
            max_active_sessions: i64::from(c.upload.max_active_sessions),
            manifest_page_rows: i64::from(c.download.manifest_page_rows.max(1)),
            patch_max_bytes: c.limits.upload_patch_max_bytes,
            staging_dir: c.storage.data_dir.join(STAGING_DIR),
            orphan_scan_dirs: c.gc.orphan_scan_dirs,
        }
    }

    /// Lease lifetime for blocks ingested by an upload session (`holder` = upload id). Kept for the whole session
    /// lifetime so a slow completion never loses possession.
    pub fn holder_lease_ttl_ms(&self) -> i64 {
        self.upload_ttl_ms.max(self.lease_ttl_ms)
    }
}

/// Block/file/upload service. Cheap to clone.
#[derive(Clone)]
pub struct StorageService {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    clock: Arc<dyn Clock>,
    drive: DriveService,
    blocks: FsBlockStore,
    locks: HashLocks,
    settings: StorageSettings,
    ingest_permits: Arc<Semaphore>,
    upload_locks: DashMap<String, Arc<Mutex<()>>>,
    hooks: CommitHooks,
}

impl StorageService {
    /// Opens the block store under `<data_dir>/blocks` (clearing `blocks/.tmp`) and creates the staging dir.
    /// The data-dir lock is held by the caller (`app::acquire_data_dir_lock`).
    pub async fn open(
        config: &Config,
        db: Db,
        clock: Arc<dyn Clock>,
        drive: DriveService,
        hooks: CommitHooks,
    ) -> ServiceResult<Self> {
        let blocks = FsBlockStore::new(&config.storage.data_dir).await?;
        let settings = StorageSettings::from_config(config);
        tokio::fs::create_dir_all(&settings.staging_dir)
            .await
            .map_err(|e| ServiceError::Internal(format!("create staging dir: {e}")))?;
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                clock,
                drive,
                blocks,
                locks: HashLocks::new(),
                settings,
                ingest_permits: Arc::new(Semaphore::new(
                    config.limits.ingest_permits.max(1) as usize
                )),
                upload_locks: DashMap::new(),
                hooks,
            }),
        })
    }

    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    pub fn blocks(&self) -> &FsBlockStore {
        &self.inner.blocks
    }

    pub fn locks(&self) -> &HashLocks {
        &self.inner.locks
    }

    pub fn settings(&self) -> &StorageSettings {
        &self.inner.settings
    }

    pub fn drive(&self) -> &DriveService {
        &self.inner.drive
    }

    pub fn now(&self) -> i64 {
        self.inner.clock.now_ms()
    }

    pub(crate) async fn hook(&self, point: HookPoint) -> ServiceResult<()> {
        self.inner.hooks.hit(point).await
    }

    pub(crate) fn notify(&self, user_id: &str) {
        self.inner.drive.notify(user_id);
    }

    /// Waits for a server-side chunking permit.
    pub(crate) async fn ingest_permit(&self) -> OwnedSemaphorePermit {
        let started = std::time::Instant::now();
        let permit = Arc::clone(&self.inner.ingest_permits)
            .acquire_owned()
            .await
            .expect("ingest semaphore is never closed");
        super::metrics::observe_permit_wait("ingest", started);
        permit
    }

    /// Per-session in-process lock; `None` if another request holds it (→ `upload_busy`).
    pub(crate) fn try_lock_upload(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        let m = Arc::clone(
            self.inner
                .upload_locks
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .value(),
        );
        m.try_lock_owned().ok()
    }

    /// Drops lock entries nobody holds (periodic).
    pub(crate) fn prune_upload_locks(&self) {
        self.inner
            .upload_locks
            .retain(|_, m| Arc::strong_count(m) > 1);
    }

    /// `staging/<id>.part`.
    pub fn staging_path(&self, upload_id: &str) -> PathBuf {
        staging_path(&self.inner.settings.staging_dir, upload_id)
    }
}

/// `<staging_dir>/<id>.part`.
pub fn staging_path(staging_dir: &Path, upload_id: &str) -> PathBuf {
    staging_dir.join(format!("{upload_id}.part"))
}

/// Removes a file, ignoring "not found".
pub(crate) async fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

impl From<tagdrive_blockstore::Error> for ServiceError {
    fn from(e: tagdrive_blockstore::Error) -> Self {
        use tagdrive_blockstore::Error as E;
        match e {
            E::TooLarge { max } => Self::PayloadTooLarge(format!("block body exceeds {max} bytes")),
            E::HashMismatch { .. } => Self::HashMismatch,
            other => Self::Internal(format!("block store: {other}")),
        }
    }
}

impl std::fmt::Debug for StorageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageService")
            .field("settings", &self.inner.settings)
            .finish_non_exhaustive()
    }
}
