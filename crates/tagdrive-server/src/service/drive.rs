//! Folder tree operations: root, get, children, path, create folder, rename/move.

use tagdrive_core::api::{ChangeKind, CreateFolder, NodeSnapshot, OnConflict, UpdateNode};
use tagdrive_core::name::{name_key, normalize_name, numbered};
use tagdrive_core::{NodeId, UserId};
use tagdrive_db::nodes::{Node, KIND_FOLDER};
use tagdrive_db::SqliteConnection;

use super::changes::emit_node;
use super::idempotency::{with_idempotency, IdempotencyKey};
use super::{
    authz, clamp_limit, decode_token, encode_token, node_snapshot, node_snapshots, split_page,
    Caller, DriveService, Page, ServiceError, ServiceResult,
};

/// Upper bound of `name (n).ext` attempts for `on_conflict=rename` / restore.
const MAX_SUFFIX: u32 = 10_000;

/// Route identifier stored with idempotency records of `POST /folders`.
pub const ROUTE_CREATE_FOLDER: &str = "POST /folders";

/// Load `parent_id` as a target for create/move/commit: must be the user's, a folder and live
/// (`not_found` / `not_a_folder` / `parent_trashed`).
pub async fn check_parent(
    conn: &mut SqliteConnection,
    user_id: &str,
    parent_id: NodeId,
) -> ServiceResult<Node> {
    let p = authz::node(conn, user_id, parent_id).await?;
    if p.kind != KIND_FOLDER {
        return Err(ServiceError::NotAFolder);
    }
    if p.trashed_at.is_some() {
        return Err(ServiceError::ParentTrashed);
    }
    Ok(p)
}

/// Resolve the final `(name, name_key)` for placing `name` (already NFC) under `parent_id`.
/// A live sibling with the same key (other than `exclude`) → `name_conflict` with `Reject`, or the
/// first free `name (n).ext` with `Rename`.
pub async fn resolve_name(
    conn: &mut SqliteConnection,
    parent_id: &str,
    name: &str,
    on_conflict: OnConflict,
    exclude: Option<&str>,
) -> ServiceResult<(String, String)> {
    let taken = async |conn: &mut SqliteConnection, key: &str| -> ServiceResult<Option<String>> {
        Ok(tagdrive_db::nodes::find_live_child(conn, parent_id, key)
            .await?
            .filter(|n| Some(n.id.as_str()) != exclude)
            .map(|n| n.id))
    };
    let key = name_key(name);
    let Some(existing) = taken(&mut *conn, &key).await? else {
        return Ok((name.to_owned(), key));
    };
    if on_conflict == OnConflict::Reject {
        return Err(ServiceError::NameConflict {
            existing_id: Some(existing),
        });
    }
    for n in 1..=MAX_SUFFIX {
        let candidate = numbered(name, n);
        let key = name_key(&candidate);
        if taken(&mut *conn, &key).await?.is_none() {
            return Ok((candidate, key));
        }
    }
    Err(ServiceError::NameConflict {
        existing_id: Some(existing),
    })
}

impl DriveService {
    /// Return the user's root folder, creating it (with a `node.created` event) on first access.
    /// Unknown user → `not_found`.
    pub async fn ensure_root(&self, user: UserId) -> ServiceResult<NodeSnapshot> {
        let user_id = user.to_string();
        {
            let mut conn = self.db().read().await?;
            if let Some(root) = tagdrive_db::nodes::get_root(&mut conn, &user_id).await? {
                return node_snapshot(&mut conn, &root).await;
            }
        }
        let mut tx = self.db().begin_write().await?;
        if let Some(root) = tagdrive_db::nodes::get_root(&mut tx, &user_id).await? {
            return node_snapshot(&mut tx, &root).await;
        }
        if tagdrive_db::users::get(&mut tx, &user_id).await?.is_none() {
            return Err(ServiceError::NotFound);
        }
        let now = self.now();
        let root = Node {
            id: NodeId::new().to_string(),
            owner_id: user_id.clone(),
            parent_id: None,
            kind: KIND_FOLDER.into(),
            name: String::new(),
            name_key: String::new(),
            current_revision_id: None,
            size: 0,
            version: 1,
            created_at: now,
            updated_at: now,
            trashed_at: None,
            trash_root_id: None,
            original_parent_id: None,
        };
        tagdrive_db::nodes::insert(&mut tx, &root).await?;
        let snap = node_snapshot(&mut tx, &root).await?;
        emit_node(&mut tx, &user_id, None, ChangeKind::NodeCreated, &snap, now).await?;
        self.commit(tx, &user_id).await?;
        Ok(snap)
    }

    /// `GET /nodes/{id}` (live or trashed).
    pub async fn get_node(&self, user: UserId, id: NodeId) -> ServiceResult<NodeSnapshot> {
        let mut conn = self.db().read().await?;
        let n = authz::node(&mut conn, &user.to_string(), id).await?;
        node_snapshot(&mut conn, &n).await
    }

    /// Live children ordered by name key; `after` is the `next` token of the previous page.
    pub async fn children(
        &self,
        user: UserId,
        id: NodeId,
        after: Option<&str>,
        limit: u32,
    ) -> ServiceResult<Page<NodeSnapshot>> {
        let after: Option<String> = after.map(decode_token).transpose()?;
        let limit = clamp_limit(limit);
        let mut conn = self.db().read().await?;
        let n = authz::node(&mut conn, &user.to_string(), id).await?;
        if n.kind != KIND_FOLDER {
            return Err(ServiceError::NotAFolder);
        }
        let rows = tagdrive_db::nodes::list_children(&mut conn, &n.id, after.as_deref(), limit + 1)
            .await?;
        let (rows, more) = split_page(rows, limit);
        let next = if more {
            rows.last().map(|r| encode_token(&r.name_key))
        } else {
            None
        };
        Ok(Page {
            items: node_snapshots(&mut conn, &rows).await?,
            next,
        })
    }

    /// Ancestors of `id` including itself, root first.
    pub async fn path(&self, user: UserId, id: NodeId) -> ServiceResult<Vec<NodeSnapshot>> {
        let mut conn = self.db().read().await?;
        let n = authz::node(&mut conn, &user.to_string(), id).await?;
        let rows = tagdrive_db::nodes::path(&mut conn, &n.id).await?;
        node_snapshots(&mut conn, &rows).await
    }

    /// `POST /folders` (idempotent with `idem`).
    pub async fn create_folder(
        &self,
        caller: &Caller,
        req: &CreateFolder,
        idem: Option<&IdempotencyKey>,
    ) -> ServiceResult<NodeSnapshot> {
        let user_id = caller.user_id();
        let name = normalize_name(&req.name)?;
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let out = with_idempotency(
            &mut tx,
            &user_id,
            idem,
            ROUTE_CREATE_FOLDER,
            now,
            async |c: &mut SqliteConnection| {
                let parent = check_parent(&mut *c, &user_id, req.parent_id).await?;
                let (name, key) =
                    resolve_name(&mut *c, &parent.id, &name, req.on_conflict, None).await?;
                let node = Node {
                    id: NodeId::new().to_string(),
                    owner_id: user_id.clone(),
                    parent_id: Some(parent.id),
                    kind: KIND_FOLDER.into(),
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
                tagdrive_db::nodes::insert(&mut *c, &node).await?;
                let snap = node_snapshot(&mut *c, &node).await?;
                emit_node(
                    &mut *c,
                    &user_id,
                    caller.origin(),
                    ChangeKind::NodeCreated,
                    &snap,
                    now,
                )
                .await?;
                Ok((201, snap))
            },
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(out.value)
    }

    /// `PATCH /nodes/{id}`: rename and/or move. `if_match` = expected version (`412` on mismatch).
    /// A request that changes nothing returns the current state without an event.
    pub async fn update_node(
        &self,
        caller: &Caller,
        id: NodeId,
        req: &UpdateNode,
        if_match: Option<i64>,
    ) -> ServiceResult<NodeSnapshot> {
        let user_id = caller.user_id();
        let new_name = req.name.as_deref().map(normalize_name).transpose()?;
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let node = authz::node(&mut tx, &user_id, id).await?;
        let Some(cur_parent) = node.parent_id.clone() else {
            return Err(ServiceError::RootImmutable);
        };
        if node.trashed_at.is_some() {
            return Err(ServiceError::NodeTrashed);
        }
        if let Some(v) = if_match {
            if v != node.version {
                return Err(ServiceError::PreconditionFailed {
                    current_version: node.version,
                });
            }
        }
        let parent_id = match req.parent_id {
            Some(p) if p.to_string() != cur_parent => {
                let parent = check_parent(&mut tx, &user_id, p).await?;
                if tagdrive_db::nodes::is_self_or_descendant(&mut tx, &node.id, &parent.id).await? {
                    return Err(ServiceError::Cycle);
                }
                parent.id
            }
            _ => cur_parent.clone(),
        };
        let name = new_name.unwrap_or_else(|| node.name.clone());
        if parent_id == cur_parent && name == node.name {
            return node_snapshot(&mut tx, &node).await;
        }
        let (name, key) =
            resolve_name(&mut tx, &parent_id, &name, req.on_conflict, Some(&node.id)).await?;
        tagdrive_db::nodes::update_meta(&mut tx, &node.id, &parent_id, &name, &key, if_match, now)
            .await?
            .ok_or(ServiceError::PreconditionFailed {
                current_version: node.version,
            })?;
        let updated = tagdrive_db::nodes::get(&mut tx, &node.id)
            .await?
            .ok_or(ServiceError::NotFound)?;
        let snap = node_snapshot(&mut tx, &updated).await?;
        emit_node(
            &mut tx,
            &user_id,
            caller.origin(),
            ChangeKind::NodeUpdated,
            &snap,
            now,
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(snap)
    }
}
