//! `labels` and `node_labels`, plus the label view (all/any).

use sqlx::SqliteConnection;

use crate::nodes::Node;
use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub name_key: String,
    pub color: Option<String>,
    pub created_at: i64,
}

/// Label view mode (`GET /labels/view?mode=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    /// Node carries every requested label.
    All,
    /// Node carries at least one requested label.
    Any,
}

/// Insert a label; unique violation on `(owner_id, name_key)` clash.
pub async fn insert(conn: &mut SqliteConnection, l: &Label) -> Result<()> {
    sqlx::query!(
        "INSERT INTO labels (id, owner_id, name, name_key, color, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        l.id,
        l.owner_id,
        l.name,
        l.name_key,
        l.color,
        l.created_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<Label>> {
    sqlx::query_as!(
        Label,
        "SELECT id, owner_id, name, name_key, color, created_at FROM labels WHERE id = ?",
        id
    )
    .fetch_optional(conn)
    .await
}

pub async fn find_by_name_key(
    conn: &mut SqliteConnection,
    owner_id: &str,
    name_key: &str,
) -> Result<Option<Label>> {
    sqlx::query_as!(
        Label,
        "SELECT id, owner_id, name, name_key, color, created_at FROM labels
         WHERE owner_id = ? AND name_key = ?",
        owner_id,
        name_key
    )
    .fetch_optional(conn)
    .await
}

/// All labels of an owner ordered by `name_key`.
pub async fn list(conn: &mut SqliteConnection, owner_id: &str) -> Result<Vec<Label>> {
    sqlx::query_as!(
        Label,
        "SELECT id, owner_id, name, name_key, color, created_at FROM labels
         WHERE owner_id = ? ORDER BY name_key",
        owner_id
    )
    .fetch_all(conn)
    .await
}

/// Update name/name_key/color (pass current values to keep). Returns false if absent.
pub async fn update(
    conn: &mut SqliteConnection,
    id: &str,
    name: &str,
    name_key: &str,
    color: Option<&str>,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE labels SET name = ?, name_key = ?, color = ? WHERE id = ?",
        name,
        name_key,
        color,
        id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Delete a label (cascades `node_labels`). Returns false if absent.
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM labels WHERE id = ?", id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Attach a label to a node. Returns false if already attached.
pub async fn attach(
    conn: &mut SqliteConnection,
    node_id: &str,
    label_id: &str,
    now: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "INSERT INTO node_labels (node_id, label_id, created_at) VALUES (?, ?, ?)
         ON CONFLICT DO NOTHING",
        node_id,
        label_id,
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Detach a label from a node. Returns false if it was not attached.
pub async fn detach(conn: &mut SqliteConnection, node_id: &str, label_id: &str) -> Result<bool> {
    let r = sqlx::query!(
        "DELETE FROM node_labels WHERE node_id = ? AND label_id = ?",
        node_id,
        label_id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Replace the node's label set (`PUT /nodes/{id}/labels`); keeps `created_at` of retained links.
pub async fn set_for_node(
    conn: &mut SqliteConnection,
    node_id: &str,
    label_ids: &[String],
    now: i64,
) -> Result<()> {
    let ids = serde_json::to_string(label_ids).expect("serializing strings cannot fail");
    sqlx::query!(
        "DELETE FROM node_labels WHERE node_id = ?
           AND label_id NOT IN (SELECT value FROM json_each(?))",
        node_id,
        ids
    )
    .execute(&mut *conn)
    .await?;
    for l in label_ids {
        attach(&mut *conn, node_id, l, now).await?;
    }
    Ok(())
}

/// Labels on a node ordered by `name_key`.
pub async fn for_node(conn: &mut SqliteConnection, node_id: &str) -> Result<Vec<Label>> {
    sqlx::query_as!(
        Label,
        "SELECT l.id, l.owner_id, l.name, l.name_key, l.color, l.created_at
         FROM node_labels nl JOIN labels l ON l.id = nl.label_id
         WHERE nl.node_id = ? ORDER BY l.name_key",
        node_id
    )
    .fetch_all(conn)
    .await
}

/// Ids of nodes carrying `label_id` (e.g. to emit `node.labels` events on label delete).
pub async fn node_ids(conn: &mut SqliteConnection, label_id: &str) -> Result<Vec<String>> {
    sqlx::query_scalar!(
        "SELECT node_id FROM node_labels WHERE label_id = ? ORDER BY node_id",
        label_id
    )
    .fetch_all(conn)
    .await
}

/// Live nodes of `owner_id` matching the label set in `mode`, ordered by id, keyset-paged.
/// Duplicate label ids are ignored. An empty label set matches nothing.
pub async fn view(
    conn: &mut SqliteConnection,
    owner_id: &str,
    label_ids: &[String],
    mode: ViewMode,
    after_id: Option<&str>,
    limit: i64,
) -> Result<Vec<Node>> {
    let ids = serde_json::to_string(label_ids).expect("serializing strings cannot fail");
    let all = mode == ViewMode::All;
    sqlx::query_as!(
        Node,
        r#"SELECT n.id AS "id!", n.owner_id AS "owner_id!", n.parent_id, n.kind AS "kind!",
                  n.name AS "name!", n.name_key AS "name_key!", n.current_revision_id,
                  n.size AS "size!", n.version AS "version!", n.created_at AS "created_at!",
                  n.updated_at AS "updated_at!", n.trashed_at, n.trash_root_id,
                  n.original_parent_id
           FROM nodes n JOIN node_labels nl ON nl.node_id = n.id
           WHERE n.owner_id = ?1 AND n.trashed_at IS NULL
             AND nl.label_id IN (SELECT value FROM json_each(?2))
             AND (?3 IS NULL OR n.id > ?3)
           GROUP BY n.id
           HAVING NOT ?4
               OR COUNT(DISTINCT nl.label_id) = (SELECT COUNT(DISTINCT value) FROM json_each(?2))
           ORDER BY n.id LIMIT ?5"#,
        owner_id,
        ids,
        after_id,
        all,
        limit
    )
    .fetch_all(conn)
    .await
}
