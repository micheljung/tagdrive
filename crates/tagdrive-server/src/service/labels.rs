//! Labels: CRUD (unique per owner by name key), assignment, label view.

use tagdrive_core::api::{
    ChangeKind, CreateLabel, LabelSnapshot, LabelViewMode, NodeSnapshot, UpdateLabel,
};
use tagdrive_core::name::{name_key, normalize_name};
use tagdrive_core::{LabelId, NodeId, UserId};
use tagdrive_db::labels::{Label, ViewMode};
use tagdrive_db::nodes::Node;
use tagdrive_db::{SqliteConnection, WriteTx};

use super::changes::{emit_label, emit_node};
use super::{
    authz, clamp_limit, decode_token, encode_token, node_snapshot, node_snapshots, parse_id,
    split_page, Caller, DriveService, Page, ServiceError, ServiceResult,
};

fn label_snapshot(l: &Label) -> ServiceResult<LabelSnapshot> {
    Ok(LabelSnapshot {
        id: parse_id(&l.id)?,
        name: l.name.clone(),
        color: l.color.clone(),
        created_at: l.created_at,
    })
}

/// `#rrggbb` (stored lowercase).
fn normalize_color(c: &str) -> ServiceResult<String> {
    let ok = c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        Ok(c.to_ascii_lowercase())
    } else {
        Err(ServiceError::InvalidRequest(
            "color must be of the form #rrggbb".into(),
        ))
    }
}

async fn ensure_label_name_free(
    conn: &mut SqliteConnection,
    owner_id: &str,
    key: &str,
    exclude: Option<&str>,
) -> ServiceResult<()> {
    match tagdrive_db::labels::find_by_name_key(conn, owner_id, key).await? {
        Some(l) if Some(l.id.as_str()) != exclude => Err(ServiceError::NameConflict {
            existing_id: Some(l.id),
        }),
        _ => Ok(()),
    }
}

impl DriveService {
    /// All labels of the user ordered by name key.
    pub async fn list_labels(&self, user: UserId) -> ServiceResult<Vec<LabelSnapshot>> {
        let mut conn = self.db().read().await?;
        tagdrive_db::labels::list(&mut conn, &user.to_string())
            .await?
            .iter()
            .map(label_snapshot)
            .collect()
    }

    pub async fn get_label(&self, user: UserId, id: LabelId) -> ServiceResult<LabelSnapshot> {
        let mut conn = self.db().read().await?;
        label_snapshot(&authz::label(&mut conn, &user.to_string(), id).await?)
    }

    /// `POST /labels`; name clash (by name key) → `name_conflict`.
    pub async fn create_label(
        &self,
        caller: &Caller,
        req: &CreateLabel,
    ) -> ServiceResult<LabelSnapshot> {
        let user_id = caller.user_id();
        let name = normalize_name(&req.name)?;
        let key = name_key(&name);
        let color = req.color.as_deref().map(normalize_color).transpose()?;
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        ensure_label_name_free(&mut tx, &user_id, &key, None).await?;
        let label = Label {
            id: LabelId::new().to_string(),
            owner_id: user_id.clone(),
            name,
            name_key: key,
            color,
            created_at: now,
        };
        tagdrive_db::labels::insert(&mut tx, &label).await?;
        let snap = label_snapshot(&label)?;
        emit_label(
            &mut tx,
            &user_id,
            caller.origin(),
            ChangeKind::LabelCreated,
            &snap,
            now,
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(snap)
    }

    /// `PATCH /labels/{id}`: rename and/or recolor. No effective change → no event.
    pub async fn update_label(
        &self,
        caller: &Caller,
        id: LabelId,
        req: &UpdateLabel,
    ) -> ServiceResult<LabelSnapshot> {
        let user_id = caller.user_id();
        let new_name = req.name.as_deref().map(normalize_name).transpose()?;
        let new_color = match &req.color {
            Some(Some(c)) => Some(Some(normalize_color(c)?)),
            Some(None) => Some(None),
            None => None,
        };
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let cur = authz::label(&mut tx, &user_id, id).await?;
        let name = new_name.unwrap_or_else(|| cur.name.clone());
        let key = name_key(&name);
        let color = new_color.unwrap_or_else(|| cur.color.clone());
        if name == cur.name && color == cur.color {
            return label_snapshot(&cur);
        }
        ensure_label_name_free(&mut tx, &user_id, &key, Some(&cur.id)).await?;
        tagdrive_db::labels::update(&mut tx, &cur.id, &name, &key, color.as_deref()).await?;
        let snap = label_snapshot(&Label {
            name,
            name_key: key,
            color,
            ..cur
        })?;
        emit_label(
            &mut tx,
            &user_id,
            caller.origin(),
            ChangeKind::LabelUpdated,
            &snap,
            now,
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(snap)
    }

    /// `DELETE /labels/{id}`: removes the label and its assignments (nodes are untouched); emits
    /// one `label.deleted`.
    pub async fn delete_label(&self, caller: &Caller, id: LabelId) -> ServiceResult<()> {
        let user_id = caller.user_id();
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let cur = authz::label(&mut tx, &user_id, id).await?;
        let snap = label_snapshot(&cur)?;
        tagdrive_db::labels::delete(&mut tx, &cur.id).await?;
        emit_label(
            &mut tx,
            &user_id,
            caller.origin(),
            ChangeKind::LabelDeleted,
            &snap,
            now,
        )
        .await?;
        self.commit(tx, &user_id).await
    }

    /// `POST /nodes/{id}/labels/{label_id}`.
    pub async fn assign_label(
        &self,
        caller: &Caller,
        node: NodeId,
        label: LabelId,
    ) -> ServiceResult<NodeSnapshot> {
        let (mut tx, n, now) = self.begin_label_change(caller, node).await?;
        let l = authz::label(&mut tx, &caller.user_id(), label).await?;
        let changed = tagdrive_db::labels::attach(&mut tx, &n.id, &l.id, now).await?;
        self.finish_label_change(caller, tx, n, changed, now).await
    }

    /// `DELETE /nodes/{id}/labels/{label_id}`.
    pub async fn unassign_label(
        &self,
        caller: &Caller,
        node: NodeId,
        label: LabelId,
    ) -> ServiceResult<NodeSnapshot> {
        let (mut tx, n, now) = self.begin_label_change(caller, node).await?;
        let l = authz::label(&mut tx, &caller.user_id(), label).await?;
        let changed = tagdrive_db::labels::detach(&mut tx, &n.id, &l.id).await?;
        self.finish_label_change(caller, tx, n, changed, now).await
    }

    /// `PUT /nodes/{id}/labels`: replace the node's label set (duplicates ignored).
    pub async fn set_labels(
        &self,
        caller: &Caller,
        node: NodeId,
        labels: &[LabelId],
    ) -> ServiceResult<NodeSnapshot> {
        let user_id = caller.user_id();
        let (mut tx, n, now) = self.begin_label_change(caller, node).await?;
        let mut ids: Vec<String> = Vec::with_capacity(labels.len());
        for l in labels {
            let l = authz::label(&mut tx, &user_id, *l).await?;
            if !ids.contains(&l.id) {
                ids.push(l.id);
            }
        }
        let mut before: Vec<String> = tagdrive_db::labels::for_node(&mut tx, &n.id)
            .await?
            .into_iter()
            .map(|l| l.id)
            .collect();
        tagdrive_db::labels::set_for_node(&mut tx, &n.id, &ids, now).await?;
        let mut after = ids;
        after.sort();
        before.sort();
        self.finish_label_change(caller, tx, n, before != after, now)
            .await
    }

    /// Start of a label assignment: write tx plus the caller's node, which must be live
    /// (`node_trashed`). (Plain helpers rather than an async-closure parameter keep the handler
    /// futures `Send`.)
    async fn begin_label_change(
        &self,
        caller: &Caller,
        node: NodeId,
    ) -> ServiceResult<(WriteTx, Node, i64)> {
        let now = self.now();
        let mut tx = self.db().begin_write().await?;
        let n = authz::node(&mut tx, &caller.user_id(), node).await?;
        if n.trashed_at.is_some() {
            return Err(ServiceError::NodeTrashed);
        }
        Ok((tx, n, now))
    }

    /// End of a label assignment: if the label set `changed`, bump the node version and emit a
    /// `node.labels` event, then commit. Returns the node's snapshot.
    async fn finish_label_change(
        &self,
        caller: &Caller,
        mut tx: WriteTx,
        n: Node,
        changed: bool,
        now: i64,
    ) -> ServiceResult<NodeSnapshot> {
        if !changed {
            return node_snapshot(&mut tx, &n).await;
        }
        let user_id = caller.user_id();
        tagdrive_db::nodes::touch(&mut tx, &n.id, now).await?;
        let updated = tagdrive_db::nodes::get(&mut tx, &n.id)
            .await?
            .ok_or(ServiceError::NotFound)?;
        let snap = node_snapshot(&mut tx, &updated).await?;
        emit_node(
            &mut tx,
            &user_id,
            caller.origin(),
            ChangeKind::NodeLabels,
            &snap,
            now,
        )
        .await?;
        self.commit(tx, &user_id).await?;
        Ok(snap)
    }

    /// `GET /labels/view`: live nodes carrying all (`All`) or any (`Any`) of `labels`, ordered by
    /// id. Foreign or missing labels → `not_found`; an empty label set → `invalid_request`.
    pub async fn label_view(
        &self,
        user: UserId,
        labels: &[LabelId],
        mode: LabelViewMode,
        after: Option<&str>,
        limit: u32,
    ) -> ServiceResult<Page<NodeSnapshot>> {
        if labels.is_empty() {
            return Err(ServiceError::InvalidRequest(
                "at least one label is required".into(),
            ));
        }
        let after: Option<String> = after.map(decode_token).transpose()?;
        let limit = clamp_limit(limit);
        let user_id = user.to_string();
        let mut conn = self.db().read().await?;
        let mut ids = Vec::with_capacity(labels.len());
        for l in labels {
            ids.push(authz::label(&mut conn, &user_id, *l).await?.id);
        }
        let mode = match mode {
            LabelViewMode::All => ViewMode::All,
            LabelViewMode::Any => ViewMode::Any,
        };
        let rows =
            tagdrive_db::labels::view(&mut conn, &user_id, &ids, mode, after.as_deref(), limit + 1)
                .await?;
        let (rows, more) = split_page(rows, limit);
        let next = if more {
            rows.last().map(|r| encode_token(&r.id))
        } else {
            None
        };
        Ok(Page {
            items: node_snapshots(&mut conn, &rows).await?,
            next,
        })
    }
}
