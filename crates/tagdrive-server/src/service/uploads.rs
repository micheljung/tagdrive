//! Resumable upload sessions (browser path, plan §3.7, T4b).
//!
//! `POST /uploads` reserves `max(0, declared − target.size)` (new file: `declared`) in `pending_bytes`, and the
//! Σ `declared_size` of the user's active sessions (what may sit in staging files) is capped at the quota
//! (`upload_staging_limit`).
//! `PATCH` appends to `staging/<id>.part` under a per-session in-process `try_lock` (busy → `upload_busy`),
//! truncating to the durable offset first and fsyncing before every `received_bytes` advance. `complete` flips
//! `receiving → processing` and spawns a **supervised** completion task (under `ingest_permits`) that chunks the
//! staging file once (FastCDC, one ≤ 4 MiB buffer), ingests each block with `holder = upload id`, and commits via
//! [`commit_in`] — the session is marked `committed` and its reservation refunded in the same transaction
//! (compare-and-set on `processing`, so a re-spawned task after a crash commits exactly once). Any error or panic
//! marks the session `failed`, refunds the reservation, releases its leases and deletes the staging file.

use tagdrive_core::api::{CreateUpload, OnConflict, UploadState, UploadStatus};
use tagdrive_core::chunk::AsyncStreamChunker;
use tagdrive_core::name::{name_key, normalize_name};
use tagdrive_core::{ManifestEntry, UploadId, UserId};
use tagdrive_db::nodes::KIND_FILE;
use tagdrive_db::uploads::{status, UploadSession};
use tagdrive_db::SqliteConnection;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::commit::{commit_in, CommitInput, CommitTarget, METRIC_COMMITS};
use super::drive::check_parent;
use super::idempotency::{with_idempotency, IdempotencyKey, Idempotent};
use super::storage::{remove_file_if_exists, StorageService};
use super::{authz, opt_id, parse_id, Caller, ServiceError, ServiceResult};
use crate::hooks::HookPoint;

/// Idempotency route of `POST /uploads`.
pub const ROUTE_CREATE_UPLOAD: &str = "POST /uploads";

/// fsync + advance `received_bytes` at least every this many bytes within one `PATCH`.
pub const DURABLE_EVERY: u64 = 8 * 1024 * 1024;

/// Streaming buffer of `PATCH` bodies.
const PATCH_BUF: usize = 64 * 1024;

fn on_conflict_str(o: OnConflict) -> &'static str {
    match o {
        OnConflict::Reject => "reject",
        OnConflict::Rename => "rename",
    }
}

fn parse_on_conflict(s: &str) -> OnConflict {
    if s == "rename" {
        OnConflict::Rename
    } else {
        OnConflict::Reject
    }
}

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// Wire status of a session row.
pub fn status_dto(s: &UploadSession) -> ServiceResult<UploadStatus> {
    Ok(UploadStatus {
        id: parse_id(&s.id)?,
        status: UploadState::parse(&s.status)
            .ok_or_else(|| ServiceError::Internal(format!("bad upload status {:?}", s.status)))?,
        parent_id: parse_id(&s.parent_id)?,
        name: s.name.clone(),
        target_node_id: opt_id(s.target_node_id.as_deref())?,
        declared_size: to_u64(s.declared_size),
        received_bytes: to_u64(s.received_bytes),
        result_node_id: opt_id(s.result_node_id.as_deref())?,
        result_revision_id: opt_id(s.result_revision_id.as_deref())?,
        error: s.error.clone(),
        expires_at: s.expires_at,
    })
}

/// The session if it exists and belongs to `user_id`, else `not_found`.
async fn owned_session(
    conn: &mut SqliteConnection,
    user_id: &str,
    id: UploadId,
) -> ServiceResult<UploadSession> {
    match tagdrive_db::uploads::get(conn, &id.to_string()).await? {
        Some(s) if authz::can_access(user_id, &s.user_id) => Ok(s),
        _ => Err(ServiceError::NotFound),
    }
}

/// Error code recorded on a failed session.
fn failure_code(e: &ServiceError) -> String {
    e.code().to_owned()
}

impl StorageService {
    /// `POST /uploads` (idempotent with `idem`: a replay returns the same session's current status).
    pub async fn create_upload(
        &self,
        caller: &Caller,
        req: &CreateUpload,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<Idempotent<UploadStatus>> {
        let user_id = caller.user_id();
        let declared = i64::try_from(req.size)
            .map_err(|_| ServiceError::PayloadTooLarge("declared size too large".into()))?;
        let new_name = match (&req.target_node_id, &req.name) {
            (None, Some(n)) => Some(normalize_name(n)?),
            (None, None) => {
                return Err(ServiceError::InvalidRequest(
                    "name is required for a new file".into(),
                ))
            }
            (Some(_), _) => None,
        };
        let now = self.now();
        let settings = self.settings().clone();
        let mut tx = self.db().begin_write().await?;
        let out = with_idempotency(
            &mut tx,
            &user_id,
            idem,
            ROUTE_CREATE_UPLOAD,
            now,
            async |c: &mut SqliteConnection| {
                let (parent_id, name, target, base, reserved) = match req.target_node_id {
                    Some(t) => {
                        let node = authz::node(&mut *c, &user_id, t).await?;
                        if node.kind != KIND_FILE {
                            return Err(ServiceError::NotAFile);
                        }
                        if node.trashed_at.is_some() {
                            return Err(ServiceError::NodeTrashed);
                        }
                        let base = match req.base_revision_id {
                            Some(b) if Some(b.to_string()) != node.current_revision_id => {
                                return Err(ServiceError::RevisionConflict {
                                    current_revision_id: node.current_revision_id,
                                })
                            }
                            _ => node.current_revision_id.clone(),
                        };
                        let parent = node.parent_id.clone().ok_or(ServiceError::NotAFile)?;
                        let reserved = (declared - node.size).max(0);
                        (parent, node.name, Some(node.id), base, reserved)
                    }
                    None => {
                        let parent_id = req.parent_id.ok_or_else(|| {
                            ServiceError::InvalidRequest("parent_id is required".into())
                        })?;
                        let parent = check_parent(&mut *c, &user_id, parent_id).await?;
                        let name = new_name.clone().unwrap_or_default();
                        if req.on_conflict == OnConflict::Reject {
                            if let Some(existing) = tagdrive_db::nodes::find_live_child(
                                &mut *c,
                                &parent.id,
                                &name_key(&name),
                            )
                            .await?
                            {
                                return Err(ServiceError::NameConflict {
                                    existing_id: Some(existing.id),
                                });
                            }
                        }
                        (parent.id, name, None, None, declared)
                    }
                };
                if tagdrive_db::uploads::count_active(&mut *c, &user_id).await?
                    >= settings.max_active_sessions
                {
                    return Err(ServiceError::TooManyUploads);
                }
                if reserved > 0
                    && !tagdrive_db::users::try_reserve_pending(&mut *c, &user_id, reserved, 0)
                        .await?
                {
                    return Err(ServiceError::QuotaExceeded);
                }
                // Staging bytes: every active session may stage its full declared size on disk, regardless of
                // how much of it is reserved above (an overwrite reserves only the growth), so their sum is capped
                // at the quota.
                let quota = tagdrive_db::users::get(&mut *c, &user_id)
                    .await?
                    .ok_or(ServiceError::NotFound)?
                    .quota_bytes;
                let staged = tagdrive_db::uploads::active_declared_bytes(&mut *c, &user_id).await?;
                if staged.saturating_add(declared) > quota {
                    return Err(ServiceError::UploadStagingLimit);
                }
                let s = UploadSession {
                    id: UploadId::new().to_string(),
                    user_id: user_id.clone(),
                    parent_id,
                    name,
                    on_conflict: on_conflict_str(req.on_conflict).into(),
                    target_node_id: target,
                    base_revision_id: base,
                    declared_size: declared,
                    reserved_bytes: reserved,
                    received_bytes: 0,
                    status: status::RECEIVING.into(),
                    result_node_id: None,
                    result_revision_id: None,
                    error: None,
                    client_mtime: req.client_mtime,
                    last_activity_at: now,
                    expires_at: now.saturating_add(settings.upload_ttl_ms),
                };
                tagdrive_db::uploads::insert(&mut *c, &s).await?;
                Ok((201, status_dto(&s)?))
            },
        )
        .await?;
        tx.commit().await?;
        let id = out.value.id;
        if out.replayed {
            let value = self.upload_status(caller.user, id).await?;
            return Ok(Idempotent { value, ..out });
        }
        tokio::fs::File::create(self.staging_path(&id.to_string()))
            .await
            .map_err(|e| ServiceError::Internal(format!("create staging file: {e}")))?;
        Ok(out)
    }

    /// `not_found` unless the session exists and is the user's (checked before taking the session lock, so other
    /// users cannot make a session look busy).
    async fn require_owner(&self, user: UserId, id: UploadId) -> ServiceResult<()> {
        let mut conn = self.db().read().await?;
        owned_session(&mut conn, &user.to_string(), id)
            .await
            .map(|_| ())
    }

    /// `GET /uploads/{id}` / `HEAD /uploads/{id}`.
    pub async fn upload_status(&self, user: UserId, id: UploadId) -> ServiceResult<UploadStatus> {
        let mut conn = self.db().read().await?;
        status_dto(&owned_session(&mut conn, &user.to_string(), id).await?)
    }

    /// `PATCH /uploads/{id}` with `Upload-Offset: offset`. Returns the new durable offset.
    pub async fn append_upload<R>(
        &self,
        user: UserId,
        id: UploadId,
        offset: u64,
        content_length: Option<u64>,
        mut body: R,
    ) -> ServiceResult<u64>
    where
        R: AsyncRead + Unpin,
    {
        let id_s = id.to_string();
        self.require_owner(user, id).await?;
        let _lock = self
            .try_lock_upload(&id_s)
            .ok_or(ServiceError::UploadBusy)?;
        let s = {
            let mut conn = self.db().read().await?;
            owned_session(&mut conn, &user.to_string(), id).await?
        };
        if s.status != status::RECEIVING {
            return Err(ServiceError::UploadNotReceiving { status: s.status });
        }
        let received = to_u64(s.received_bytes);
        if offset != received {
            return Err(ServiceError::OffsetMismatch {
                received_bytes: s.received_bytes,
            });
        }
        self.hook(HookPoint::PatchLocked).await?;
        let declared = to_u64(s.declared_size);
        let max = self.settings().patch_max_bytes;
        if let Some(cl) = content_length {
            if cl > max {
                return Err(ServiceError::PayloadTooLarge(format!(
                    "PATCH bodies are at most {max} bytes"
                )));
            }
            if received + cl > declared {
                return Err(ServiceError::PayloadTooLarge(
                    "body exceeds the declared upload size".into(),
                ));
            }
        }
        let io = |e: std::io::Error| ServiceError::Internal(format!("staging file: {e}"));
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.staging_path(&id_s))
            .await
            .map_err(io)?;
        // Drop any non-durable tail left by an aborted request.
        file.set_len(received).await.map_err(io)?;
        file.seek(std::io::SeekFrom::Start(received))
            .await
            .map_err(io)?;
        let mut buf = vec![0u8; PATCH_BUF];
        let mut pos = received;
        let mut durable = received;
        let mut written: u64 = 0;
        let result: ServiceResult<()> = loop {
            let n = match body.read(&mut buf).await {
                Ok(0) => break Ok(()),
                Ok(n) => n,
                Err(e) => break Err(ServiceError::InvalidRequest(format!("body: {e}"))),
            };
            written += n as u64;
            if written > max || pos + n as u64 > declared {
                break Err(ServiceError::PayloadTooLarge(
                    "body exceeds the declared upload size or the PATCH limit".into(),
                ));
            }
            if let Err(e) = file.write_all(&buf[..n]).await {
                break Err(io(e));
            }
            pos += n as u64;
            if pos - durable >= DURABLE_EVERY {
                if let Err(e) = self.make_durable(&mut file, &id_s, pos).await {
                    break Err(e);
                }
                durable = pos;
            }
        };
        // Record what was written so far (also after a client disconnect), but only fsynced bytes count.
        let over_limit = matches!(result, Err(ServiceError::PayloadTooLarge(_)));
        if pos > durable && !over_limit {
            self.make_durable(&mut file, &id_s, pos).await?;
            durable = pos;
        }
        result?;
        Ok(durable)
    }

    async fn make_durable(
        &self,
        file: &mut tokio::fs::File,
        id: &str,
        pos: u64,
    ) -> ServiceResult<()> {
        file.flush()
            .await
            .map_err(|e| ServiceError::Internal(format!("staging flush: {e}")))?;
        file.sync_data()
            .await
            .map_err(|e| ServiceError::Internal(format!("staging fsync: {e}")))?;
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let ok = tagdrive_db::uploads::set_received(
            &mut tx,
            id,
            i64::try_from(pos).unwrap_or(i64::MAX),
            now,
            now.saturating_add(self.settings().upload_ttl_ms),
        )
        .await?;
        tx.commit().await?;
        if !ok {
            return Err(ServiceError::UploadNotReceiving {
                status: "unknown".into(),
            });
        }
        Ok(())
    }

    /// `POST /uploads/{id}/complete`: `receiving → processing` (all bytes received) and spawn the completion
    /// task. Already `processing`/`committed` → current status (idempotent).
    ///
    /// Runs in a detached task awaited by the request, so a client disconnect cannot land between the
    /// `processing` compare-and-set commit and spawning the completion task (which would strand the session in
    /// `processing` until the next restart).
    pub async fn complete_upload(
        &self,
        caller: &Caller,
        id: UploadId,
    ) -> ServiceResult<UploadStatus> {
        let svc = self.clone();
        let caller = caller.clone();
        tokio::spawn(async move { svc.complete_upload_detached(&caller, id).await })
            .await
            .map_err(|e| ServiceError::Internal(format!("upload completion request task: {e}")))?
    }

    async fn complete_upload_detached(
        &self,
        caller: &Caller,
        id: UploadId,
    ) -> ServiceResult<UploadStatus> {
        let user_id = caller.user_id();
        let id_s = id.to_string();
        self.require_owner(caller.user, id).await?;
        let lock = self
            .try_lock_upload(&id_s)
            .ok_or(ServiceError::UploadBusy)?;
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let mut s = owned_session(&mut tx, &user_id, id).await?;
        match s.status.as_str() {
            status::PROCESSING | status::COMMITTED => return status_dto(&s),
            status::RECEIVING => {}
            _ => return Err(ServiceError::UploadNotReceiving { status: s.status }),
        }
        if s.received_bytes != s.declared_size {
            return Err(ServiceError::UploadIncomplete {
                received_bytes: s.received_bytes,
            });
        }
        // Early target checks (re-checked by the commit).
        match &s.target_node_id {
            None => {
                check_parent(&mut tx, &user_id, parse_id(&s.parent_id)?).await?;
            }
            Some(t) => {
                let node = authz::node(&mut tx, &user_id, parse_id(t)?).await?;
                if node.trashed_at.is_some() {
                    return Err(ServiceError::NodeTrashed);
                }
                if node.current_revision_id != s.base_revision_id {
                    return Err(ServiceError::RevisionConflict {
                        current_revision_id: node.current_revision_id,
                    });
                }
            }
        }
        if !tagdrive_db::uploads::cas_status(
            &mut tx,
            &id_s,
            status::RECEIVING,
            status::PROCESSING,
            now,
        )
        .await?
        {
            return Err(ServiceError::UploadBusy);
        }
        tx.commit().await?;
        drop(lock);
        s.status = status::PROCESSING.into();
        self.spawn_completion(id_s, caller.origin.clone());
        status_dto(&s)
    }

    /// Spawns the supervised completion task for a `processing` session (also used by startup recovery).
    pub fn spawn_completion(&self, upload_id: String, origin: Option<String>) {
        let svc = self.clone();
        tokio::spawn(async move {
            let worker = svc.clone();
            let id = upload_id.clone();
            let joined =
                tokio::spawn(async move { worker.run_completion(&id, origin.as_deref()).await })
                    .await;
            let code = match joined {
                Ok(Ok(())) => return,
                Ok(Err(e)) => {
                    tracing::warn!(upload = %upload_id, error = %e, "upload completion failed");
                    failure_code(&e)
                }
                Err(je) if je.is_panic() => {
                    tracing::error!(upload = %upload_id, "upload completion panicked");
                    "internal".to_owned()
                }
                // Runtime shutdown: the session stays `processing` and is re-spawned at startup.
                Err(_) => return,
            };
            metrics::counter!(METRIC_COMMITS, "result" => code.clone()).increment(1);
            if let Err(e) = svc.finish_upload(&upload_id, status::FAILED, &code).await {
                tracing::error!(upload = %upload_id, error = %e, "marking upload failed did not succeed");
            }
        });
    }

    async fn run_completion(&self, id: &str, origin: Option<&str>) -> ServiceResult<()> {
        let _permit = self.ingest_permit().await;
        let s = {
            let mut conn = self.db().read().await?;
            match tagdrive_db::uploads::get(&mut conn, id).await? {
                Some(s) => s,
                None => return Ok(()),
            }
        };
        match s.status.as_str() {
            status::PROCESSING => {}
            status::COMMITTED => return self.cleanup_upload(id).await,
            _ => return Ok(()),
        }
        let file = tokio::fs::File::open(self.staging_path(id))
            .await
            .map_err(|e| ServiceError::Internal(format!("open staging file: {e}")))?;
        let mut chunker = AsyncStreamChunker::new(file);
        let mut entries: Vec<ManifestEntry> = Vec::new();
        while let Some(chunk) = chunker
            .next_chunk()
            .await
            .map_err(|e| ServiceError::Internal(format!("read staging file: {e}")))?
        {
            entries.push(self.ingest_chunk(&s.user_id, id, chunk.data).await?);
        }
        if chunker.position() != to_u64(s.declared_size) {
            return Err(ServiceError::SizeMismatch);
        }
        self.hook(HookPoint::CompletionBeforeCommit).await?;
        self.commit_upload(&s, &entries, origin).await?;
        self.hook(HookPoint::CompletionAfterCommit).await?;
        self.cleanup_upload(id).await
    }

    /// §3.6 a/f: one tx that commits the file and flips the session to `committed` (CAS on `processing`) with
    /// its results, refunding the reservation. A session already `committed` is left unchanged.
    async fn commit_upload(
        &self,
        s: &UploadSession,
        entries: &[ManifestEntry],
        origin: Option<&str>,
    ) -> ServiceResult<()> {
        let now = self.now();
        let started = std::time::Instant::now();
        let mut tx = self.db().begin_write().await?;
        match tagdrive_db::uploads::get(&mut tx, &s.id).await? {
            Some(cur) if cur.status == status::PROCESSING => {}
            _ => return Ok(()),
        }
        let target = match &s.target_node_id {
            Some(t) => CommitTarget::Existing {
                node_id: parse_id(t)?,
                base_revision_id: opt_id(s.base_revision_id.as_deref())?,
            },
            None => CommitTarget::NewFile {
                parent_id: parse_id(&s.parent_id)?,
                name: s.name.clone(),
                on_conflict: parse_on_conflict(&s.on_conflict),
            },
        };
        let input = CommitInput {
            target,
            blocks: entries,
            size: Some(to_u64(s.declared_size)),
            client_mtime: s.client_mtime,
            upload_id: Some(&s.id),
        };
        let (_, result) = commit_in(self, &mut tx, &s.user_id, origin, &input, now).await?;
        if !tagdrive_db::uploads::mark_committed(
            &mut tx,
            &s.id,
            &result.node.id.to_string(),
            &result.revision_id.to_string(),
            now,
        )
        .await?
        {
            return Err(ServiceError::Internal(
                "upload session changed during commit".into(),
            ));
        }
        tagdrive_db::users::refund_pending(&mut tx, &s.user_id, s.reserved_bytes).await?;
        tx.commit().await?;
        super::metrics::observe_tx("upload_commit", started);
        metrics::counter!(METRIC_COMMITS, "result" => "ok").increment(1);
        self.notify(&s.user_id);
        Ok(())
    }

    /// Post-commit cleanup (idempotent, outside the commit tx): staging file, leftover upload-id leases.
    pub(crate) async fn cleanup_upload(&self, id: &str) -> ServiceResult<()> {
        remove_file_if_exists(&self.staging_path(id))
            .await
            .map_err(|e| ServiceError::Internal(format!("remove staging file: {e}")))?;
        let mut tx = self.db().begin_write().await?;
        tagdrive_db::leases::release_holder(&mut tx, id, self.now()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Moves an active session to `to` (`failed`/`aborted`) with `error`: refund its reservation and release its
    /// leases (enqueuing GC candidates) in one tx, then delete the staging file.
    pub(crate) async fn finish_upload(&self, id: &str, to: &str, error: &str) -> ServiceResult<()> {
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        if let Some(before) =
            tagdrive_db::uploads::finish(&mut tx, id, to, Some(error), now).await?
        {
            tagdrive_db::users::refund_pending(&mut tx, &before.user_id, before.reserved_bytes)
                .await?;
        }
        tagdrive_db::leases::release_holder(&mut tx, id, now).await?;
        tx.commit().await?;
        remove_file_if_exists(&self.staging_path(id))
            .await
            .map_err(|e| ServiceError::Internal(format!("remove staging file: {e}")))?;
        Ok(())
    }

    /// `DELETE /uploads/{id}`: abort a `receiving` session (`processing` → `upload_processing`; finished sessions
    /// are left as they are).
    pub async fn delete_upload(&self, user: UserId, id: UploadId) -> ServiceResult<()> {
        let id_s = id.to_string();
        self.require_owner(user, id).await?;
        let _lock = self
            .try_lock_upload(&id_s)
            .ok_or(ServiceError::UploadBusy)?;
        let s = {
            let mut conn = self.db().read().await?;
            owned_session(&mut conn, &user.to_string(), id).await?
        };
        match s.status.as_str() {
            status::PROCESSING => Err(ServiceError::UploadProcessing),
            status::RECEIVING => self.finish_upload(&id_s, status::ABORTED, "aborted").await,
            _ => Ok(()),
        }
    }

    /// Maintenance: abort `receiving` sessions idle past `upload.session_ttl_hours`. Returns how many.
    pub async fn expire_uploads(&self, now: i64) -> ServiceResult<u64> {
        let expired = {
            let mut conn = self.db().read().await?;
            tagdrive_db::uploads::expired_receiving(&mut conn, now, 100).await?
        };
        let mut n = 0;
        for s in expired {
            let Some(_lock) = self.try_lock_upload(&s.id) else {
                continue; // a PATCH is running; it refreshes the expiry
            };
            let current = {
                let mut conn = self.db().read().await?;
                tagdrive_db::uploads::get(&mut conn, &s.id).await?
            };
            if !current.is_some_and(|c| c.status == status::RECEIVING && c.expires_at <= now) {
                continue;
            }
            self.finish_upload(&s.id, status::ABORTED, "expired")
                .await?;
            n += 1;
        }
        self.prune_upload_locks();
        Ok(n)
    }

    /// Maintenance: delete finished session rows (`committed`/`failed`/`aborted`) idle for longer than
    /// `upload.finished_retention_hours` that hold no leases. Their status is then no longer pollable (404).
    /// Returns how many rows were deleted.
    pub async fn prune_finished_uploads(&self, now: i64) -> ServiceResult<u64> {
        let cutoff = now.saturating_sub(self.settings().upload_finished_retention_ms);
        let mut total = 0;
        loop {
            let mut tx = self.db().begin_write().await?;
            let n =
                tagdrive_db::uploads::delete_finished_before(&mut tx, cutoff, PRUNE_BATCH).await?;
            tx.commit().await?;
            total += n;
            if n < PRUNE_BATCH as u64 {
                return Ok(total);
            }
        }
    }
}

/// Rows deleted per transaction by [`StorageService::prune_finished_uploads`].
const PRUNE_BATCH: i64 = 500;
