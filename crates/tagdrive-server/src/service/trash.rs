//! Trash (plan §3.11): trash subtree, list roots, restore, purge (single root, empty, retention).
//!
//! Purge deletes the whole subtree under a trash root bottom-up (post-order: children before their folder),
//! including nested trash roots, in bounded batches of `purge_batch` nodes per transaction so a huge subtree
//! neither holds the writer for long nor is loaded into memory at once (the traversal keeps only the current
//! folder path, at most `max_depth` ids). Every batch is self-contained: for every deleted file it enqueues GC
//! candidates for all of its revisions (current and superseded) and reduces `used_bytes` by the size of its
//! current revision, and one `node.deleted` event (last snapshot, labels included) is emitted per deleted node,
//! all in the batch's transaction. Between batches the remaining subtree is still a valid trash subtree; the
//! next batch re-validates the folder path (a nested trash root restored meanwhile is skipped).

use serde::{Deserialize, Serialize};
use tagdrive_core::api::{ChangeKind, NodeSnapshot, OnConflict};
use tagdrive_core::{NodeId, UserId};
use tagdrive_db::nodes::{Node, KIND_FILE, KIND_FOLDER};
use tagdrive_db::SqliteConnection;

use super::changes::emit_node;
use super::drive::{check_depth, resolve_name, subtree_height};
use super::idempotency::{with_idempotency, IdempotencyKey};
use super::{
    authz, clamp_limit, decode_token, encode_token, node_snapshot, node_snapshots, split_page,
    Caller, DriveService, Page, ServiceError, ServiceResult,
};

/// Route identifier stored with idempotency records of restores.
pub const ROUTE_RESTORE: &str = "POST /trash/{id}/restore";

/// Trash roots selected per retention / empty-trash round.
const ROOT_BATCH: i64 = 100;

/// Children fetched per step of the purge traversal.
const CHILD_PAGE: i64 = 64;

#[derive(Serialize, Deserialize)]
struct TrashToken {
    at: i64,
    id: String,
}

/// The node must be a trash root: live → `node_not_trashed`, trashed with an ancestor →
/// `not_trash_root`.
fn require_trash_root(n: &Node) -> ServiceResult<()> {
    match n.trash_root_id.as_deref() {
        None => Err(ServiceError::NotTrashed),
        Some(r) if r == n.id => Ok(()),
        Some(r) => Err(ServiceError::NotTrashRoot {
            trash_root_id: r.to_owned(),
        }),
    }
}

/// Deletes one node of a purged subtree (no children left): GC candidates for all its revisions, the row, one
/// `node.deleted` event. Returns the bytes its current revision counted towards `used_bytes`.
async fn purge_node(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    n: &Node,
    now: i64,
) -> ServiceResult<i64> {
    let snap = node_snapshot(&mut *conn, n).await?;
    let mut freed = 0;
    if n.kind == KIND_FILE {
        tagdrive_db::gc::enqueue_node(&mut *conn, &n.id, now).await?;
        if let Some(rev) = &n.current_revision_id {
            if let Some(r) = tagdrive_db::revisions::get(&mut *conn, rev).await? {
                freed = r.size;
            }
        }
    }
    tagdrive_db::nodes::delete(&mut *conn, &n.id).await?;
    emit_node(
        &mut *conn,
        user_id,
        origin,
        ChangeKind::NodeDeleted,
        &snap,
        now,
    )
    .await?;
    Ok(freed)
}

/// Re-validates the traversal path `stack` (trash root first) at the start of a batch transaction: the root must
/// still be a trash root of `user_id`, and every deeper entry a trashed child of the previous one. The path is
/// cut at the first entry that no longer qualifies (e.g. a nested trash root restored since the last batch).
async fn revalidate_path(
    conn: &mut SqliteConnection,
    user_id: &str,
    stack: &mut Vec<String>,
) -> ServiceResult<()> {
    for i in 0..stack.len() {
        let ok = match tagdrive_db::nodes::get(&mut *conn, &stack[i]).await? {
            Some(n) if i == 0 => {
                n.owner_id == user_id && n.trash_root_id.as_deref() == Some(n.id.as_str())
            }
            Some(n) => n.trashed_at.is_some() && n.parent_id.as_deref() == Some(&stack[i - 1]),
            None => false,
        };
        if !ok {
            stack.truncate(i);
            break;
        }
    }
    Ok(())
}

/// One purge batch inside the caller's write tx: post-order deletion along `stack` until `budget` nodes are
/// deleted or the subtree is gone. Returns the number of nodes deleted (usage adjusted in the same tx).
async fn purge_batch(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    stack: &mut Vec<String>,
    budget: usize,
    now: i64,
) -> ServiceResult<u64> {
    let (mut deleted, mut freed) = (0usize, 0i64);
    'outer: while deleted < budget {
        let Some(top) = stack.last().cloned() else {
            break;
        };
        let children = tagdrive_db::nodes::any_children(&mut *conn, &top, CHILD_PAGE).await?;
        if children.is_empty() {
            let n = tagdrive_db::nodes::get(&mut *conn, &top)
                .await?
                .ok_or_else(|| ServiceError::Internal("purged folder vanished".into()))?;
            freed += purge_node(&mut *conn, user_id, origin, &n, now).await?;
            stack.pop();
            deleted += 1;
            continue;
        }
        for c in &children {
            if deleted >= budget {
                break 'outer;
            }
            if c.kind == KIND_FOLDER {
                stack.push(c.id.clone());
                continue 'outer;
            }
            freed += purge_node(&mut *conn, user_id, origin, c, now).await?;
            deleted += 1;
        }
    }
    if freed > 0 {
        tagdrive_db::users::adjust_used(&mut *conn, user_id, -freed).await?;
    }
    Ok(deleted as u64)
}

impl DriveService {
    /// `DELETE /nodes/{id}`: move the node and its live descendants to the trash (one
    /// `node.trashed` per affected node, root first). Returns the trashed root.
    pub async fn trash_node(
        &self,
        caller: &Caller,
        id: NodeId,
        if_match: Option<i64>,
    ) -> ServiceResult<NodeSnapshot> {
        let user_id = caller.user_id();
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let n = authz::node(&mut tx, &user_id, id).await?;
        if n.parent_id.is_none() {
            return Err(ServiceError::RootImmutable);
        }
        if n.trashed_at.is_some() {
            return Err(ServiceError::NodeTrashed);
        }
        if let Some(v) = if_match {
            if v != n.version {
                return Err(ServiceError::PreconditionFailed {
                    current_version: n.version,
                });
            }
        }
        let affected = tagdrive_db::nodes::trash_subtree(&mut tx, &n.id, now).await?;
        let snaps = node_snapshots(&mut tx, &affected).await?;
        for s in &snaps {
            emit_node(
                &mut tx,
                &user_id,
                caller.origin(),
                ChangeKind::NodeTrashed,
                s,
                now,
            )
            .await?;
        }
        let root = snaps.into_iter().next().ok_or(ServiceError::NotFound)?;
        self.commit(tx, &user_id).await?;
        Ok(root)
    }

    /// `GET /trash`: trash roots ordered by trash time.
    pub async fn list_trash(
        &self,
        user: UserId,
        after: Option<&str>,
        limit: u32,
    ) -> ServiceResult<Page<NodeSnapshot>> {
        let after: Option<TrashToken> = after.map(decode_token).transpose()?;
        let limit = clamp_limit(limit);
        let mut conn = self.db().read().await?;
        let rows = tagdrive_db::nodes::list_trash_roots(
            &mut conn,
            &user.to_string(),
            after.as_ref().map(|t| (t.at, t.id.as_str())),
            limit + 1,
        )
        .await?;
        let (rows, more) = split_page(rows, limit);
        let next = if more {
            rows.last().map(|r| {
                encode_token(&TrashToken {
                    at: r.trashed_at.unwrap_or_default(),
                    id: r.id.clone(),
                })
            })
        } else {
            None
        };
        Ok(Page {
            items: node_snapshots(&mut conn, &rows).await?,
            next,
        })
    }

    /// `POST /trash/{id}/restore` (idempotent with `idem`): restore trash root `id` with the nodes
    /// it trashed to its original parent if that is still a live folder (and the subtree fits under
    /// `max_depth` there), else to the user's root;
    /// auto-suffixed on name conflict; labels are kept; nested trash roots stay trashed. One
    /// `node.restored` per restored node (root first). Returns the restored root.
    pub async fn restore(
        &self,
        caller: &Caller,
        id: NodeId,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<NodeSnapshot> {
        let user_id = caller.user_id();
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let out = with_idempotency(
            &mut tx,
            &user_id,
            idem,
            ROUTE_RESTORE,
            now,
            async |c: &mut SqliteConnection| {
                let n = authz::node(&mut *c, &user_id, id).await?;
                require_trash_root(&n)?;
                let original = match n.original_parent_id.as_deref() {
                    Some(p) => tagdrive_db::nodes::get(&mut *c, p).await?,
                    None => None,
                };
                let max_depth = self.config().max_depth;
                let height = subtree_height(&mut *c, &n, max_depth).await?;
                let fits = async |c: &mut SqliteConnection, p: &Node| -> ServiceResult<bool> {
                    match check_depth(c, &p.id, height, max_depth).await {
                        Ok(()) => Ok(true),
                        Err(ServiceError::MaxDepthExceeded { .. }) => Ok(false),
                        Err(e) => Err(e),
                    }
                };
                let original = match original {
                    Some(p)
                        if p.owner_id == user_id
                            && p.kind == KIND_FOLDER
                            && p.trashed_at.is_none()
                            && fits(&mut *c, &p).await? =>
                    {
                        Some(p)
                    }
                    _ => None,
                };
                let parent = match original {
                    Some(p) => p,
                    None => tagdrive_db::nodes::get_root(&mut *c, &user_id)
                        .await?
                        .ok_or_else(|| ServiceError::Internal("user has no root".into()))?,
                };
                let (name, key) =
                    resolve_name(&mut *c, &parent.id, &n.name, OnConflict::Rename, None).await?;
                let restored =
                    tagdrive_db::nodes::restore(&mut *c, &n.id, &parent.id, &name, &key, now)
                        .await?;
                let snaps = node_snapshots(&mut *c, &restored).await?;
                for s in &snaps {
                    emit_node(
                        &mut *c,
                        &user_id,
                        caller.origin(),
                        ChangeKind::NodeRestored,
                        s,
                        now,
                    )
                    .await?;
                }
                let root = snaps.into_iter().next().ok_or(ServiceError::NotFound)?;
                Ok((200, root))
            },
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(out.value)
    }

    /// Purges the subtree under trash root `root_id` of `user_id` in batches (see module docs), one write tx and
    /// one change notification per batch. Stops early if the root stops being a trash root. Returns the number
    /// of nodes deleted.
    async fn purge_root(
        &self,
        user_id: &str,
        origin: Option<&str>,
        root_id: &str,
    ) -> ServiceResult<u64> {
        let budget = self.config().purge_batch.max(1);
        let mut stack = vec![root_id.to_owned()];
        let mut total = 0;
        loop {
            let now = self.now();
            let mut tx = self.db().begin_write().await?;
            revalidate_path(&mut tx, user_id, &mut stack).await?;
            if stack.is_empty() {
                return Ok(total);
            }
            let n = purge_batch(&mut tx, user_id, origin, &mut stack, budget, now).await?;
            self.commit(tx, user_id).await?;
            total += n;
            if stack.is_empty() {
                return Ok(total);
            }
        }
    }

    /// `DELETE /trash/{id}`: permanently delete trash root `id` and everything under it, including
    /// nested trash roots. Returns the number of nodes deleted.
    pub async fn purge(&self, caller: &Caller, id: NodeId) -> ServiceResult<u64> {
        let user_id = caller.user_id();
        let n = {
            let mut conn = self.db().read().await?;
            authz::node(&mut conn, &user_id, id).await?
        };
        require_trash_root(&n)?;
        self.purge_root(&user_id, caller.origin(), &n.id).await
    }

    /// `DELETE /trash`: purge every trash root of the user, root by root (each in bounded batches). Returns the
    /// number of nodes deleted.
    pub async fn empty_trash(&self, caller: &Caller) -> ServiceResult<u64> {
        let user_id = caller.user_id();
        let mut count = 0;
        loop {
            let roots = {
                let mut conn = self.db().read().await?;
                tagdrive_db::nodes::list_trash_roots(&mut conn, &user_id, None, ROOT_BATCH).await?
            };
            if roots.is_empty() {
                break;
            }
            let mut progress = 0;
            for r in roots {
                // A root nested inside an earlier purged root of this round is already gone (no-op).
                progress += self.purge_root(&user_id, caller.origin(), &r.id).await?;
            }
            count += progress;
            if progress == 0 {
                break;
            }
        }
        Ok(count)
    }

    /// Retention purge (maintenance): purge every trash root of every user trashed before
    /// `now - trash_retention_ms`, root by root in bounded batches. Events carry no origin.
    /// Returns the number of nodes deleted.
    pub async fn purge_expired(&self, now: i64) -> ServiceResult<u64> {
        let cutoff = now - self.config().trash_retention_ms;
        let mut count = 0;
        loop {
            let roots = {
                let mut conn = self.db().read().await?;
                tagdrive_db::nodes::trash_roots_before(&mut conn, cutoff, ROOT_BATCH).await?
            };
            if roots.is_empty() {
                break;
            }
            let mut progress = 0;
            for r in roots {
                progress += self.purge_root(&r.owner_id, None, &r.id).await?;
            }
            count += progress;
            if progress == 0 {
                break;
            }
        }
        Ok(count)
    }
}
