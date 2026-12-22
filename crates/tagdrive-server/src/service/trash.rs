//! Trash (plan §3.11): trash subtree, list roots, restore, purge (single root, empty, retention).
//!
//! Purge deletes the whole subtree under a trash root bottom-up in one transaction, including
//! nested trash roots. For every deleted file it enqueues GC candidates for all of its revisions
//! (current and superseded) and reduces `used_bytes` by the size of its current revision; one
//! `node.deleted` event (last snapshot, labels included) is emitted per deleted node.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use tagdrive_core::api::{ChangeKind, NodeSnapshot, OnConflict};
use tagdrive_core::{NodeId, UserId};
use tagdrive_db::nodes::{Node, KIND_FILE, KIND_FOLDER};
use tagdrive_db::SqliteConnection;

use super::changes::emit_node;
use super::drive::resolve_name;
use super::idempotency::{with_idempotency, IdempotencyKey};
use super::{
    authz, clamp_limit, decode_token, encode_token, node_snapshot, node_snapshots, split_page,
    Caller, DriveService, Page, ServiceError, ServiceResult,
};

/// Route identifier stored with idempotency records of restores.
pub const ROUTE_RESTORE: &str = "POST /trash/{id}/restore";

/// Trash roots purged per retention transaction.
const RETENTION_BATCH: i64 = 100;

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

/// Purge the subtree under trash root `root_id` (see module docs). Returns the number of nodes
/// deleted. Must run inside the caller's write tx.
pub async fn purge_root_in(
    conn: &mut SqliteConnection,
    user_id: &str,
    origin: Option<&str>,
    root_id: &str,
    now: i64,
) -> ServiceResult<u64> {
    let sub = tagdrive_db::nodes::subtree_bottom_up(&mut *conn, root_id).await?;
    let mut freed: i64 = 0;
    for s in &sub {
        let n = &s.node;
        let snap = node_snapshot(&mut *conn, n).await?;
        if n.kind == KIND_FILE {
            tagdrive_db::gc::enqueue_node(&mut *conn, &n.id, now).await?;
            if let Some(rev) = &n.current_revision_id {
                if let Some(r) = tagdrive_db::revisions::get(&mut *conn, rev).await? {
                    freed += r.size;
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
    }
    if freed > 0 {
        tagdrive_db::users::adjust_used(&mut *conn, user_id, -freed).await?;
    }
    Ok(sub.len() as u64)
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
    /// it trashed to its original parent if that is still a live folder, else to the user's root;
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
                let parent = match original {
                    Some(p)
                        if p.owner_id == user_id
                            && p.kind == KIND_FOLDER
                            && p.trashed_at.is_none() =>
                    {
                        p
                    }
                    _ => tagdrive_db::nodes::get_root(&mut *c, &user_id)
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

    /// `DELETE /trash/{id}`: permanently delete trash root `id` and everything under it, including
    /// nested trash roots. Returns the number of nodes deleted.
    pub async fn purge(&self, caller: &Caller, id: NodeId) -> ServiceResult<u64> {
        let user_id = caller.user_id();
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let n = authz::node(&mut tx, &user_id, id).await?;
        require_trash_root(&n)?;
        let count = purge_root_in(&mut tx, &user_id, caller.origin(), &n.id, now).await?;
        self.commit(tx, &user_id).await?;
        Ok(count)
    }

    /// `DELETE /trash`: purge every trash root of the user in one transaction. Returns the number
    /// of nodes deleted.
    pub async fn empty_trash(&self, caller: &Caller) -> ServiceResult<u64> {
        let user_id = caller.user_id();
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let mut count = 0;
        loop {
            let roots = tagdrive_db::nodes::list_trash_roots(&mut tx, &user_id, None, 100).await?;
            if roots.is_empty() {
                break;
            }
            for r in roots {
                // A root nested inside an earlier purged root of this batch is already gone.
                if tagdrive_db::nodes::get(&mut tx, &r.id).await?.is_some() {
                    count += purge_root_in(&mut tx, &user_id, caller.origin(), &r.id, now).await?;
                }
            }
        }
        self.commit(tx, &user_id).await?;
        Ok(count)
    }

    /// Retention purge (maintenance): purge every trash root of every user trashed before
    /// `now - trash_retention_ms`, in batches of one transaction each. Events carry no origin.
    /// Returns the number of nodes deleted.
    pub async fn purge_expired(&self, now: i64) -> ServiceResult<u64> {
        let cutoff = now - self.config().trash_retention_ms;
        let mut count = 0;
        loop {
            let mut tx = self.db().begin_write().await?;
            let roots =
                tagdrive_db::nodes::trash_roots_before(&mut tx, cutoff, RETENTION_BATCH).await?;
            if roots.is_empty() {
                break;
            }
            let mut users = BTreeSet::new();
            for r in roots {
                if tagdrive_db::nodes::get(&mut tx, &r.id).await?.is_some() {
                    count += purge_root_in(&mut tx, &r.owner_id, None, &r.id, now).await?;
                    users.insert(r.owner_id);
                }
            }
            tx.commit().await?;
            for u in &users {
                self.notify(u);
            }
        }
        Ok(count)
    }
}
