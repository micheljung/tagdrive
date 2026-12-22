//! Block ingest (plan §3.5): `check`, `PUT /blocks/{hash}` (reserve → stage → verify → promote under
//! `HashLocks[h]` → lease tx), owner-only block reads, and the per-chunk ingest used by upload-session completion.
//!
//! Every PUT stages and fsyncs its body and fsyncs the target directory in both promote branches, and the
//! response is the same `200 {"hash","size"}` whether or not the block already existed (no cross-user existence
//! oracle). Possession (a lease) is granted only after the verified, fsynced block was promoted.
//!
//! Cancellation safety: once the body is staged, lock → promote → lease tx → commit → reservation hand-over run
//! in a detached task whose `JoinHandle` the request awaits, so a client disconnect cannot interrupt the sequence
//! half-way (e.g. a promoted file whose lease tx never ran). If the lease tx fails after a successful promote,
//! the hash is enqueued as a GC candidate so the sweep removes a block file left without a row; files orphaned by
//! a crash in that window are found by the incremental orphan scan ([`StorageService::scan_orphans`]).

use std::collections::HashSet;

use tagdrive_blockstore::{BlockStore as _, Staged};
use tagdrive_core::api::PutBlockResult;
use tagdrive_core::chunk::MAX_SIZE;
use tagdrive_core::{BlockHash, ManifestEntry};
use tagdrive_db::leases::DirectLease;
use tokio::io::AsyncRead;

use super::quota::{Reservation, PUT_RESERVATION_SLACK};
use super::storage::StorageService;
use super::{ServiceError, ServiceResult};
use crate::hooks::HookPoint;

/// Prometheus counter: bytes received in `PUT /blocks` bodies (staged and verified).
pub const METRIC_UPLOAD_BYTES: &str = "tagdrive_block_upload_bytes_total";
/// Prometheus counter: PUTs (and session chunks) of a block that was already stored.
pub const METRIC_DEDUP_HITS: &str = "tagdrive_blocks_dedup_hits_total";
/// Prometheus counter: bytes served by `GET /blocks/{hash}`.
pub const METRIC_DOWNLOAD_BYTES: &str = "tagdrive_block_download_bytes_total";

pub(crate) fn new_row_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

impl StorageService {
    /// `POST /blocks/check`: the hashes (request order, de-duplicated) the user does not possess. Possession is
    /// per user (lease or own manifest reference); other users' blocks are never revealed.
    pub async fn check_blocks(
        &self,
        user_id: &str,
        hashes: &[BlockHash],
    ) -> ServiceResult<Vec<BlockHash>> {
        let mut conn = self.db().read().await?;
        let mut seen = HashSet::with_capacity(hashes.len());
        let mut missing = Vec::new();
        for h in hashes {
            if seen.insert(*h)
                && !tagdrive_db::blocks::user_possesses(&mut conn, user_id, h.as_bytes()).await?
            {
                missing.push(*h);
            }
        }
        Ok(missing)
    }

    /// `PUT /blocks/{hash}` with `Content-Length: content_length` (§3.5).
    pub async fn put_block<R>(
        &self,
        user_id: &str,
        hash: BlockHash,
        content_length: Option<u64>,
        body: R,
    ) -> ServiceResult<PutBlockResult>
    where
        R: AsyncRead + Unpin + Send,
    {
        let n = content_length.ok_or(ServiceError::LengthRequired)?;
        if n == 0 {
            return Err(ServiceError::InvalidRequest(
                "blocks must not be empty".into(),
            ));
        }
        if n > u64::from(MAX_SIZE) {
            return Err(ServiceError::PayloadTooLarge(format!(
                "blocks are at most {MAX_SIZE} bytes"
            )));
        }
        let size = i64::try_from(n).map_err(|_| ServiceError::HashMismatch)?;
        // 1. Reserve (refunded by the guard on any failure or client disconnect below).
        let reservation =
            Reservation::reserve(self.db(), user_id, size, PUT_RESERVATION_SLACK).await?;
        // 2. Stage without any lock; verify.
        let staged = self.blocks().stage(body, n).await?;
        metrics::counter!(METRIC_UPLOAD_BYTES).increment(staged.len());
        if *staged.hash() != hash || staged.len() != n {
            return Err(ServiceError::HashMismatch);
        }
        self.hook(HookPoint::PutAfterStage).await?;
        // 3. Promote under HashLocks[h], then the lease tx (lock → writer connection) — detached, see module docs.
        let svc = self.clone();
        let user = user_id.to_owned();
        let new_row =
            tokio::spawn(
                async move { svc.finish_put(&user, hash, size, staged, reservation).await },
            )
            .await
            .map_err(|e| ServiceError::Internal(format!("block PUT task: {e}")))??;
        if !new_row {
            metrics::counter!(METRIC_DEDUP_HITS).increment(1);
        }
        // 4. Identical response for new and existing blocks.
        Ok(PutBlockResult { hash, size: n })
    }

    /// Detached tail of a block PUT: promote, lease tx, reservation hand-over. Returns whether a new `blocks` row
    /// was inserted.
    async fn finish_put(
        &self,
        user_id: &str,
        hash: BlockHash,
        size: i64,
        staged: Staged,
        reservation: Reservation,
    ) -> ServiceResult<bool> {
        let guard = self.locks().lock(&hash).await;
        if let Err(e) = self.blocks().promote(staged, &hash).await {
            // A failed directory fsync can leave the renamed file in place without a row.
            self.enqueue_candidate(&hash).await;
            return Err(e.into());
        }
        let leased = async {
            self.hook(HookPoint::PutAfterPromote).await?;
            let now = self.now();
            let started = std::time::Instant::now();
            let mut tx = self.db().begin_write().await?;
            let new_row =
                tagdrive_db::blocks::insert_or_ignore(&mut tx, hash.as_bytes(), size, now).await?;
            let lease = tagdrive_db::leases::upsert_direct(
                &mut tx,
                &new_row_id(),
                user_id,
                hash.as_bytes(),
                size,
                now.saturating_add(self.settings().lease_ttl_ms),
            )
            .await?;
            if lease == DirectLease::NotCharged {
                tagdrive_db::users::refund_pending(&mut tx, user_id, size).await?;
            }
            tx.commit().await?;
            super::metrics::observe_tx("block_lease", started);
            ServiceResult::Ok(new_row)
        }
        .await;
        match leased {
            Ok(new_row) => {
                drop(guard);
                reservation.disarm();
                Ok(new_row)
            }
            Err(e) => {
                // The promoted file may have no row: make sure the sweep looks at it (the reservation refunds
                // itself on drop).
                self.enqueue_candidate(&hash).await;
                drop(guard);
                Err(e)
            }
        }
    }

    /// Best-effort GC candidate for `hash` (logged on failure; the orphan scan is the backstop).
    pub(crate) async fn enqueue_candidate(&self, hash: &BlockHash) {
        let res = async {
            let mut tx = self.db().begin_write().await?;
            tagdrive_db::gc::enqueue_if_absent(&mut tx, hash.as_bytes(), self.now()).await?;
            tx.commit().await?;
            ServiceResult::Ok(())
        }
        .await;
        if let Err(e) = res {
            tracing::warn!(%hash, error = %e, "enqueueing GC candidate failed; left to the orphan scan");
        }
    }

    /// `GET /blocks/{hash}`: open a block the user possesses (else `not_found`). Returns the reader and size.
    pub async fn open_block(
        &self,
        user_id: &str,
        hash: &BlockHash,
    ) -> ServiceResult<(tokio::fs::File, u64)> {
        let size = {
            let mut conn = self.db().read().await?;
            if !tagdrive_db::blocks::user_possesses(&mut conn, user_id, hash.as_bytes()).await? {
                return Err(ServiceError::NotFound);
            }
            tagdrive_db::blocks::get(&mut conn, hash.as_bytes())
                .await?
                .ok_or(ServiceError::NotFound)?
                .size
        };
        let file = self.blocks().open(hash).await.map_err(|e| {
            ServiceError::Internal(format!("possessed block {hash} unreadable: {e}"))
        })?;
        metrics::counter!(METRIC_DOWNLOAD_BYTES).increment(u64::try_from(size).unwrap_or(0));
        Ok((file, u64::try_from(size).unwrap_or(0)))
    }

    /// Upload-session completion: stage + promote one chunk and lease it to `upload_id` (`charged = 0`, covered by
    /// the session reservation). Idempotent (re-running after a crash dedups in promote).
    pub(crate) async fn ingest_chunk(
        &self,
        user_id: &str,
        upload_id: &str,
        data: &[u8],
    ) -> ServiceResult<ManifestEntry> {
        let staged = self.blocks().stage(data, u64::from(MAX_SIZE)).await?;
        let hash = *staged.hash();
        let size =
            i64::try_from(staged.len()).map_err(|e| ServiceError::Internal(e.to_string()))?;
        let guard = self.locks().lock(&hash).await;
        if let Err(e) = self.blocks().promote(staged, &hash).await {
            self.enqueue_candidate(&hash).await;
            return Err(e.into());
        }
        let leased = async {
            let now = self.now();
            let started = std::time::Instant::now();
            let mut tx = self.db().begin_write().await?;
            let new_row =
                tagdrive_db::blocks::insert_or_ignore(&mut tx, hash.as_bytes(), size, now).await?;
            tagdrive_db::leases::upsert_holder(
                &mut tx,
                &new_row_id(),
                user_id,
                hash.as_bytes(),
                upload_id,
                size,
                now.saturating_add(self.settings().holder_lease_ttl_ms()),
            )
            .await?;
            tx.commit().await?;
            super::metrics::observe_tx("block_lease", started);
            ServiceResult::Ok(new_row)
        }
        .await;
        if leased.is_err() {
            self.enqueue_candidate(&hash).await;
        }
        drop(guard);
        let new_row = leased?;
        if !new_row {
            metrics::counter!(METRIC_DEDUP_HITS).increment(1);
        }
        Ok(ManifestEntry {
            hash,
            size: u32::try_from(size).map_err(|e| ServiceError::Internal(e.to_string()))?,
        })
    }
}
