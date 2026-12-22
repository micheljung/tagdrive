//! The single commit path shared by the CLI block protocol and upload-session completion (plan §3.6), plus the
//! manifest listing.
//!
//! [`commit_in`] runs inside the caller's writer transaction: target checks (node owned/live, parent live,
//! `base_revision_id`, name policy) → per-entry block existence + **possession** + size validation with
//! server-derived offsets → quota → new revision and manifest rows → node update → old revision superseded (kept
//! for `gc.grace`) → usage → lease release with pending refunds → change event. Idempotency records (CLI path) or
//! the session status compare-and-set (upload path) are written by the callers in the same transaction.

use std::collections::{HashMap, HashSet};

use tagdrive_core::api::{
    ChangeKind, CommitResult, CreateFile, CreateRevision, ManifestBlock, ManifestPage, OnConflict,
};
use tagdrive_core::chunk::{CHUNKER_ID, MAX_SIZE};
use tagdrive_core::name::normalize_name;
use tagdrive_core::{BlockHash, ManifestEntry, NodeId, RevisionId, UserId};
use tagdrive_db::nodes::{Node, KIND_FILE};
use tagdrive_db::revisions::{NewBlock, Revision};
use tagdrive_db::SqliteConnection;

use super::changes::emit_node;
use super::drive::{check_depth, check_node_cap, check_parent, resolve_name};
use super::idempotency::{with_idempotency, IdempotencyKey, Idempotent};
use super::quota::check_commit_quota;
use super::storage::StorageService;
use super::{authz, node_snapshot, parse_id, Caller, ServiceError, ServiceResult};
use crate::hooks::HookPoint;

/// Idempotency route of `POST /files`.
pub const ROUTE_CREATE_FILE: &str = "POST /files";
/// Idempotency route of `POST /files/{id}/revisions` (the node id is part of the request hash).
pub const ROUTE_CREATE_REVISION: &str = "POST /files/{id}/revisions";

/// Prometheus counter `tagdrive_commit_total{result}`.
pub const METRIC_COMMITS: &str = "tagdrive_commit_total";

/// Maximum page size of `GET /files/{id}/manifest`.
pub const MAX_MANIFEST_PAGE: u32 = 10_000;

/// What a commit writes to.
#[derive(Debug, Clone)]
pub enum CommitTarget {
    /// Create a file `name` (already NFC-normalized) under `parent_id`.
    NewFile {
        parent_id: NodeId,
        name: String,
        on_conflict: OnConflict,
    },
    /// New revision of an existing file; `base_revision_id` must be its current revision.
    Existing {
        node_id: NodeId,
        base_revision_id: Option<RevisionId>,
    },
}

/// Input of [`commit_in`].
#[derive(Debug, Clone)]
pub struct CommitInput<'a> {
    pub target: CommitTarget,
    pub blocks: &'a [ManifestEntry],
    /// Client-declared total size (must match the manifest when present).
    pub size: Option<u64>,
    pub client_mtime: Option<i64>,
    /// Upload session whose `holder` leases are released with the direct ones.
    pub upload_id: Option<&'a str>,
}

/// Validates the manifest (§3.6c) and returns the server-derived total size.
///
/// Possession is checked first and block rows are read only for possessed hashes, in one set-based query over
/// the distinct manifest hashes ([`tagdrive_db::blocks::possessed_sizes`]): the work for a hash the caller does
/// not possess is identical whether or not another user stored it (no timing oracle), and a large manifest costs
/// one query instead of two per distinct hash.
async fn validate_blocks(
    conn: &mut SqliteConnection,
    user_id: &str,
    entries: &[ManifestEntry],
) -> ServiceResult<i64> {
    let mut total: i64 = 0;
    let mut distinct: Vec<&[u8]> = Vec::new();
    let mut seen = HashSet::with_capacity(entries.len());
    for e in entries {
        if e.size == 0 || e.size > MAX_SIZE {
            return Err(ServiceError::InvalidRequest(format!(
                "block sizes must be in 1..={MAX_SIZE}"
            )));
        }
        total += i64::from(e.size);
        if seen.insert(e.hash) {
            distinct.push(e.hash.as_bytes().as_slice());
        }
    }
    let stored: HashMap<Vec<u8>, i64> =
        tagdrive_db::blocks::possessed_sizes(&mut *conn, user_id, &distinct)
            .await?
            .into_iter()
            .collect();
    let mut missing = Vec::new();
    let mut reported = HashSet::new();
    let mut mismatch = None;
    for e in entries {
        match stored.get(e.hash.as_bytes().as_slice()) {
            None => {
                if reported.insert(e.hash) {
                    missing.push(e.hash.to_hex());
                }
            }
            Some(&s) if s != i64::from(e.size) && mismatch.is_none() => {
                mismatch = Some(e.hash.to_hex());
            }
            Some(_) => {}
        }
    }
    if !missing.is_empty() {
        return Err(ServiceError::MissingBlocks { hashes: missing });
    }
    if let Some(hash) = mismatch {
        return Err(ServiceError::ManifestSizeMismatch { hash });
    }
    Ok(total)
}

/// §3.6 b–e inside the caller's writer tx. Returns the HTTP status (201 created / 200 revision) and the result.
pub async fn commit_in(
    svc: &StorageService,
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    input: &CommitInput<'_>,
    now: i64,
) -> ServiceResult<(u16, CommitResult)> {
    // b. Target.
    let (node, created) = match &input.target {
        CommitTarget::NewFile {
            parent_id,
            name,
            on_conflict,
        } => {
            let parent = check_parent(&mut *conn, user_id, *parent_id).await?;
            let (name, key) =
                resolve_name(&mut *conn, &parent.id, name, *on_conflict, None).await?;
            let limits = svc.drive().config();
            check_node_cap(&mut *conn, user_id, limits.max_nodes).await?;
            check_depth(&mut *conn, &parent.id, 0, limits.max_depth).await?;
            let node = Node {
                id: NodeId::new().to_string(),
                owner_id: user_id.to_owned(),
                parent_id: Some(parent.id),
                kind: KIND_FILE.into(),
                name,
                name_key: key,
                current_revision_id: None,
                size: 0,
                version: 1,
                created_at: now,
                updated_at: now,
                trashed_at: None,
                trash_root_id: None,
                original_parent_id: None,
            };
            (node, true)
        }
        CommitTarget::Existing {
            node_id,
            base_revision_id,
        } => {
            let node = authz::node(&mut *conn, user_id, *node_id).await?;
            if node.kind != KIND_FILE {
                return Err(ServiceError::NotAFile);
            }
            if node.trashed_at.is_some() {
                return Err(ServiceError::NodeTrashed);
            }
            if node.current_revision_id != base_revision_id.map(|r| r.to_string()) {
                return Err(ServiceError::RevisionConflict {
                    current_revision_id: node.current_revision_id.clone(),
                });
            }
            (node, false)
        }
    };
    // c. Blocks: existence, possession, sizes; server-derived total.
    let new_size = validate_blocks(&mut *conn, user_id, input.blocks).await?;
    if input
        .size
        .is_some_and(|s| i64::try_from(s).ok() != Some(new_size))
    {
        return Err(ServiceError::SizeMismatch);
    }
    // d. Quota.
    let old_size = node.size;
    check_commit_quota(&mut *conn, user_id, old_size, new_size).await?;
    // e. Revision + manifest → node → supersede old → usage → leases → event.
    if created {
        tagdrive_db::nodes::insert(&mut *conn, &node).await?;
    }
    let revision_id = RevisionId::new();
    let rev = revision_id.to_string();
    tagdrive_db::revisions::insert(
        &mut *conn,
        &Revision {
            id: rev.clone(),
            node_id: node.id.clone(),
            owner_id: user_id.to_owned(),
            base_revision_id: node.current_revision_id.clone(),
            size: new_size,
            block_count: input.blocks.len() as i64,
            chunker: CHUNKER_ID.into(),
            client_mtime: input.client_mtime,
            origin: origin.map(str::to_owned),
            created_at: now,
            superseded_at: None,
        },
    )
    .await?;
    let mut offset = 0i64;
    let rows: Vec<NewBlock<'_>> = input
        .blocks
        .iter()
        .map(|e| {
            let b = NewBlock {
                hash: e.hash.as_bytes(),
                offset,
                size: i64::from(e.size),
            };
            offset += i64::from(e.size);
            b
        })
        .collect();
    tagdrive_db::revisions::insert_blocks(&mut *conn, &rev, user_id, &rows).await?;
    svc.hook(HookPoint::CommitAfterRevisionInsert).await?;
    tagdrive_db::nodes::set_current_revision(
        &mut *conn,
        &node.id,
        node.current_revision_id.as_deref(),
        &rev,
        new_size,
        now,
    )
    .await?
    .ok_or_else(|| ServiceError::RevisionConflict {
        current_revision_id: node.current_revision_id.clone(),
    })?;
    if let Some(old) = &node.current_revision_id {
        tagdrive_db::revisions::supersede(&mut *conn, old, now).await?;
    }
    if new_size != old_size {
        tagdrive_db::users::adjust_used(&mut *conn, user_id, new_size - old_size).await?;
    }
    let hashes: Vec<&[u8]> = {
        let mut seen = HashSet::new();
        input
            .blocks
            .iter()
            .filter(|e| seen.insert(e.hash))
            .map(|e| e.hash.as_bytes().as_slice())
            .collect()
    };
    let refund =
        tagdrive_db::leases::delete_for_commit(&mut *conn, user_id, input.upload_id, &hashes)
            .await?;
    tagdrive_db::users::refund_pending(&mut *conn, user_id, refund).await?;
    let updated = tagdrive_db::nodes::get(&mut *conn, &node.id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    let snap = node_snapshot(&mut *conn, &updated).await?;
    let kind = if created {
        ChangeKind::NodeCreated
    } else {
        ChangeKind::NodeRevision
    };
    emit_node(&mut *conn, user_id, origin, kind, &snap, now).await?;
    Ok((
        if created { 201 } else { 200 },
        CommitResult {
            node: snap,
            revision_id,
        },
    ))
}

fn count_commit<T>(r: &ServiceResult<T>) {
    let result = match r {
        Ok(_) => "ok",
        Err(e) => e.code(),
    };
    metrics::counter!(METRIC_COMMITS, "result" => result).increment(1);
}

impl StorageService {
    /// `POST /files` (idempotent with `idem`).
    pub async fn create_file(
        &self,
        caller: &Caller,
        req: &CreateFile,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<Idempotent<CommitResult>> {
        let name = normalize_name(&req.name)?;
        let input = CommitInput {
            target: CommitTarget::NewFile {
                parent_id: req.parent_id,
                name,
                on_conflict: req.on_conflict,
            },
            blocks: &req.blocks,
            size: req.size,
            client_mtime: req.client_mtime,
            upload_id: None,
        };
        let r = self
            .commit_idempotent(caller, ROUTE_CREATE_FILE, &input, idem)
            .await;
        count_commit(&r);
        r
    }

    /// `POST /files/{id}/revisions` (idempotent with `idem`).
    pub async fn create_revision(
        &self,
        caller: &Caller,
        node_id: NodeId,
        req: &CreateRevision,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<Idempotent<CommitResult>> {
        let input = CommitInput {
            target: CommitTarget::Existing {
                node_id,
                base_revision_id: req.base_revision_id,
            },
            blocks: &req.blocks,
            size: req.size,
            client_mtime: req.client_mtime,
            upload_id: None,
        };
        let r = self
            .commit_idempotent(caller, ROUTE_CREATE_REVISION, &input, idem)
            .await;
        count_commit(&r);
        r
    }

    async fn commit_idempotent(
        &self,
        caller: &Caller,
        route: &str,
        input: &CommitInput<'_>,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<Idempotent<CommitResult>> {
        let user_id = caller.user_id();
        let now = self.now();
        let started = std::time::Instant::now();
        let mut tx = self.db().begin_write().await?;
        let out = with_idempotency(
            &mut tx,
            &user_id,
            idem,
            route,
            now,
            async |c: &mut SqliteConnection| {
                commit_in(self, c, &user_id, caller.origin(), input, now).await
            },
        )
        .await?;
        tx.commit().await?;
        super::metrics::observe_tx("commit", started);
        if !out.replayed {
            self.notify(&user_id);
        }
        Ok(out)
    }

    /// `GET /files/{id}/manifest?from=&limit=`: one page of the current revision's manifest.
    pub async fn manifest_page(
        &self,
        user: UserId,
        node_id: NodeId,
        from: u64,
        limit: u32,
    ) -> ServiceResult<ManifestPage> {
        let user_id = user.to_string();
        let mut conn = self.db().read().await?;
        let node = authz::node(&mut conn, &user_id, node_id).await?;
        if node.kind != KIND_FILE {
            return Err(ServiceError::NotAFile);
        }
        let rev_id = node
            .current_revision_id
            .ok_or_else(|| ServiceError::Internal("file without revision".into()))?;
        let rev = tagdrive_db::revisions::get(&mut conn, &rev_id)
            .await?
            .ok_or_else(|| ServiceError::Internal("current revision missing".into()))?;
        let limit = i64::from(limit.clamp(1, MAX_MANIFEST_PAGE));
        let from = i64::try_from(from).unwrap_or(i64::MAX);
        let rows = tagdrive_db::revisions::blocks_page(&mut conn, &rev_id, from, limit).await?;
        let next = (rows.len() as i64 == limit && from + limit < rev.block_count)
            .then(|| u64::try_from(from + limit).unwrap_or(0));
        let blocks = rows
            .iter()
            .map(|r| {
                Ok(ManifestBlock {
                    hash: BlockHash::from_bytes(r.block_hash.as_slice().try_into().map_err(
                        |_| ServiceError::Internal("malformed block hash in database".into()),
                    )?),
                    offset: u64::try_from(r.offset).unwrap_or(0),
                    size: u64::try_from(r.size).unwrap_or(0),
                })
            })
            .collect::<ServiceResult<Vec<_>>>()?;
        Ok(ManifestPage {
            revision_id: parse_id(&rev_id)?,
            size: u64::try_from(rev.size).unwrap_or(0),
            block_count: u64::try_from(rev.block_count).unwrap_or(0),
            blocks,
            next,
        })
    }
}
