//! `nodes`: folder/file tree, names, trash state, recursive tree queries.

use sqlx::SqliteConnection;

use crate::Result;

pub const KIND_FOLDER: &str = "folder";
pub const KIND_FILE: &str = "file";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub owner_id: String,
    pub parent_id: Option<String>,
    pub kind: String,
    pub name: String,
    pub name_key: String,
    pub current_revision_id: Option<String>,
    pub size: i64,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub trashed_at: Option<i64>,
    pub trash_root_id: Option<String>,
    pub original_parent_id: Option<String>,
}

/// A node plus its depth below the subtree root (root = 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtreeNode {
    pub node: Node,
    pub depth: i64,
}

/// Insert a node. Fails with a unique violation on a live sibling `name_key` clash or a second root.
pub async fn insert(conn: &mut SqliteConnection, n: &Node) -> Result<()> {
    sqlx::query!(
        "INSERT INTO nodes (id, owner_id, parent_id, kind, name, name_key, current_revision_id,
                            size, version, created_at, updated_at, trashed_at, trash_root_id,
                            original_parent_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        n.id,
        n.owner_id,
        n.parent_id,
        n.kind,
        n.name,
        n.name_key,
        n.current_revision_id,
        n.size,
        n.version,
        n.created_at,
        n.updated_at,
        n.trashed_at,
        n.trash_root_id,
        n.original_parent_id,
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE id = ?",
        id
    )
    .fetch_optional(conn)
    .await
}

pub async fn get_root(conn: &mut SqliteConnection, owner_id: &str) -> Result<Option<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE owner_id = ? AND parent_id IS NULL",
        owner_id
    )
    .fetch_optional(conn)
    .await
}

/// Live children of `parent_id` ordered by `name_key`, keyset-paged by `after_name_key`.
pub async fn list_children(
    conn: &mut SqliteConnection,
    parent_id: &str,
    after_name_key: Option<&str>,
    limit: i64,
) -> Result<Vec<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes
         WHERE parent_id = ?1 AND trashed_at IS NULL AND (?2 IS NULL OR name_key > ?2)
         ORDER BY name_key LIMIT ?3",
        parent_id,
        after_name_key,
        limit
    )
    .fetch_all(conn)
    .await
}

/// The live child of `parent_id` with this `name_key`, if any (name conflict lookup).
pub async fn find_live_child(
    conn: &mut SqliteConnection,
    parent_id: &str,
    name_key: &str,
) -> Result<Option<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE parent_id = ? AND name_key = ? AND trashed_at IS NULL",
        parent_id,
        name_key
    )
    .fetch_optional(conn)
    .await
}

/// All nodes of an owner (live and trashed) ordered by id, keyset-paged (`GET /tree`).
pub async fn list_owner_page(
    conn: &mut SqliteConnection,
    owner_id: &str,
    after_id: Option<&str>,
    limit: i64,
) -> Result<Vec<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE owner_id = ?1 AND (?2 IS NULL OR id > ?2) ORDER BY id LIMIT ?3",
        owner_id,
        after_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Ancestors of `id` including itself, root first (`GET /nodes/{id}/path`). The walk stops after `max_depth`
/// ancestors, so a corrupted (cyclic or over-deep) parent chain cannot run away.
pub async fn path(conn: &mut SqliteConnection, id: &str, max_depth: i64) -> Result<Vec<Node>> {
    sqlx::query_as!(
        Node,
        r#"WITH RECURSIVE up(id, depth) AS (
               SELECT ?1, 0
               UNION ALL
               SELECT n.parent_id, up.depth + 1 FROM nodes n JOIN up ON n.id = up.id
               WHERE n.parent_id IS NOT NULL AND up.depth < ?2
           )
           SELECT n.id AS "id!", n.owner_id AS "owner_id!", n.parent_id, n.kind AS "kind!",
                  n.name AS "name!", n.name_key AS "name_key!", n.current_revision_id,
                  n.size AS "size!", n.version AS "version!", n.created_at AS "created_at!",
                  n.updated_at AS "updated_at!", n.trashed_at, n.trash_root_id,
                  n.original_parent_id
           FROM up JOIN nodes n ON n.id = up.id
           ORDER BY up.depth DESC"#,
        id,
        max_depth
    )
    .fetch_all(conn)
    .await
}

/// Depth of `id` below its root (root = 0), counting at most `limit` ancestors (returns `limit` if deeper).
pub async fn depth(conn: &mut SqliteConnection, id: &str, limit: i64) -> Result<i64> {
    sqlx::query_scalar!(
        r#"WITH RECURSIVE up(id, depth) AS (
               SELECT ?1, 0
               UNION ALL
               SELECT n.parent_id, up.depth + 1 FROM nodes n JOIN up ON n.id = up.id
               WHERE n.parent_id IS NOT NULL AND up.depth < ?2
           )
           SELECT MAX(depth) AS "v!: i64" FROM up"#,
        id,
        limit
    )
    .fetch_one(conn)
    .await
}

/// Height of the subtree under `id` (a leaf = 0), explored at most `limit` levels deep (returns `limit` if
/// deeper). Includes trashed descendants.
pub async fn subtree_height(conn: &mut SqliteConnection, id: &str, limit: i64) -> Result<i64> {
    sqlx::query_scalar!(
        r#"WITH RECURSIVE sub(id, depth) AS (
               SELECT ?1, 0
               UNION ALL
               SELECT n.id, sub.depth + 1 FROM nodes n JOIN sub ON n.parent_id = sub.id
               WHERE sub.depth < ?2
           )
           SELECT MAX(depth) AS "v!: i64" FROM sub"#,
        id,
        limit
    )
    .fetch_one(conn)
    .await
}

/// Up to `limit` children of `parent_id` in any trash state (batched purge; no ordering).
pub async fn any_children(
    conn: &mut SqliteConnection,
    parent_id: &str,
    limit: i64,
) -> Result<Vec<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE parent_id = ? LIMIT ?",
        parent_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// `(name_key, id)` of the live children of `parent_id` whose `name_key` is in `keys_json` (a JSON array of
/// strings) — one indexed lookup per key in a single query (auto-rename suffix search).
pub async fn taken_child_keys(
    conn: &mut SqliteConnection,
    parent_id: &str,
    keys_json: &str,
) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query!(
        r#"SELECT n.name_key AS "k!: String", n.id AS "id!: String"
           FROM json_each(?2) j CROSS JOIN nodes n
           WHERE n.parent_id = ?1 AND n.name_key = j.value AND n.trashed_at IS NULL"#,
        parent_id,
        keys_json
    )
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|r| (r.k, r.id)).collect())
}

/// Cycle check for moves: true if `candidate_id == node_id` or `candidate_id` lies inside the
/// subtree of `node_id` (walks up from `candidate_id`, O(depth)).
pub async fn is_self_or_descendant(
    conn: &mut SqliteConnection,
    node_id: &str,
    candidate_id: &str,
) -> Result<bool> {
    sqlx::query_scalar!(
        r#"WITH RECURSIVE up(id) AS (
               SELECT ?1
               UNION
               SELECT n.parent_id FROM nodes n JOIN up ON n.id = up.id
               WHERE n.parent_id IS NOT NULL
           )
           SELECT EXISTS (SELECT 1 FROM up WHERE id = ?2) AS "v!: bool""#,
        candidate_id,
        node_id
    )
    .fetch_one(conn)
    .await
}

/// The whole subtree under `root_id` (including the root and nested trash roots), ordered by
/// depth descending — deepest first — i.e. a safe bottom-up deletion order.
pub async fn subtree_bottom_up(
    conn: &mut SqliteConnection,
    root_id: &str,
) -> Result<Vec<SubtreeNode>> {
    let rows = sqlx::query!(
        r#"WITH RECURSIVE sub(id, depth) AS (
               SELECT ?1, 0
               UNION ALL
               SELECT n.id, sub.depth + 1 FROM nodes n JOIN sub ON n.parent_id = sub.id
           )
           SELECT n.id AS "id!", n.owner_id AS "owner_id!", n.parent_id, n.kind AS "kind!",
                  n.name AS "name!", n.name_key AS "name_key!", n.current_revision_id,
                  n.size AS "size!", n.version AS "version!", n.created_at AS "created_at!",
                  n.updated_at AS "updated_at!", n.trashed_at, n.trash_root_id,
                  n.original_parent_id, sub.depth AS "depth!: i64"
           FROM sub JOIN nodes n ON n.id = sub.id
           ORDER BY sub.depth DESC, n.id"#,
        root_id
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SubtreeNode {
            depth: r.depth,
            node: Node {
                id: r.id,
                owner_id: r.owner_id,
                parent_id: r.parent_id,
                kind: r.kind,
                name: r.name,
                name_key: r.name_key,
                current_revision_id: r.current_revision_id,
                size: r.size,
                version: r.version,
                created_at: r.created_at,
                updated_at: r.updated_at,
                trashed_at: r.trashed_at,
                trash_root_id: r.trash_root_id,
                original_parent_id: r.original_parent_id,
            },
        })
        .collect())
}

/// Delete one node. Fails with a FOREIGN KEY violation if it still has children (RESTRICT).
/// Cascades to its revisions, revision_blocks and node_labels.
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM nodes WHERE id = ?", id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Delete the whole subtree under `root_id` strictly bottom-up (metadata only; the caller enqueues
/// GC candidates for the revisions first). Returns the deleted nodes in deletion order.
pub async fn delete_subtree(conn: &mut SqliteConnection, root_id: &str) -> Result<Vec<Node>> {
    let sub = subtree_bottom_up(&mut *conn, root_id).await?;
    let mut out = Vec::with_capacity(sub.len());
    for s in sub {
        delete(&mut *conn, &s.node.id).await?;
        out.push(s.node);
    }
    Ok(out)
}

/// Rename and/or move (pass the current values to keep them). With `expected_version`, only
/// applies if the version matches (`If-Match`). Returns the new version, or None if no row matched.
pub async fn update_meta(
    conn: &mut SqliteConnection,
    id: &str,
    parent_id: &str,
    name: &str,
    name_key: &str,
    expected_version: Option<i64>,
    now: i64,
) -> Result<Option<i64>> {
    sqlx::query_scalar!(
        r#"UPDATE nodes SET parent_id = ?2, name = ?3, name_key = ?4, version = version + 1,
                            updated_at = ?6
           WHERE id = ?1 AND (?5 IS NULL OR version = ?5)
           RETURNING version AS "v!""#,
        id,
        parent_id,
        name,
        name_key,
        expected_version,
        now
    )
    .fetch_optional(conn)
    .await
}

/// Point a file at a new current revision, compare-and-set on the previous current revision
/// (`expected_current` None = no revision yet). Returns the new version, or None on conflict.
pub async fn set_current_revision(
    conn: &mut SqliteConnection,
    id: &str,
    expected_current: Option<&str>,
    revision_id: &str,
    size: i64,
    now: i64,
) -> Result<Option<i64>> {
    sqlx::query_scalar!(
        r#"UPDATE nodes SET current_revision_id = ?3, size = ?4, version = version + 1,
                            updated_at = ?5
           WHERE id = ?1 AND current_revision_id IS ?2
           RETURNING version AS "v!""#,
        id,
        expected_current,
        revision_id,
        size,
        now
    )
    .fetch_optional(conn)
    .await
}

/// Bump version/updated_at (e.g. label set changed). Returns the new version.
pub async fn touch(conn: &mut SqliteConnection, id: &str, now: i64) -> Result<Option<i64>> {
    sqlx::query_scalar!(
        r#"UPDATE nodes SET version = version + 1, updated_at = ?2 WHERE id = ?1
           RETURNING version AS "v!""#,
        id,
        now
    )
    .fetch_optional(conn)
    .await
}

/// Trash `root_id` (must be live): marks the root (`trash_root_id = id`, `original_parent_id =
/// parent_id`) and all *live* descendants (`trash_root_id = root_id`). Already-trashed nested roots
/// and their subtrees are left untouched. Returns the affected nodes (root first); empty if the
/// root was not live.
pub async fn trash_subtree(
    conn: &mut SqliteConnection,
    root_id: &str,
    now: i64,
) -> Result<Vec<Node>> {
    let root = sqlx::query_as!(
        Node,
        r#"UPDATE nodes SET trashed_at = ?2, trash_root_id = id, original_parent_id = parent_id,
                            version = version + 1, updated_at = ?2
           WHERE id = ?1 AND trashed_at IS NULL AND parent_id IS NOT NULL
           RETURNING id AS "id!", owner_id AS "owner_id!", parent_id, kind AS "kind!",
                     name AS "name!", name_key AS "name_key!", current_revision_id,
                     size AS "size!", version AS "version!", created_at AS "created_at!",
                     updated_at AS "updated_at!", trashed_at, trash_root_id, original_parent_id"#,
        root_id,
        now
    )
    .fetch_optional(&mut *conn)
    .await?;
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    let mut out = vec![root];
    let desc = sqlx::query_as!(
        Node,
        r#"UPDATE nodes SET trashed_at = ?2, trash_root_id = ?1, version = version + 1,
                            updated_at = ?2
           WHERE id IN (
               WITH RECURSIVE live(id) AS (
                   SELECT id FROM nodes WHERE parent_id = ?1 AND trashed_at IS NULL
                   UNION ALL
                   SELECT n.id FROM nodes n JOIN live ON n.parent_id = live.id
                   WHERE n.trashed_at IS NULL
               )
               SELECT id FROM live
           )
           RETURNING id AS "id!", owner_id AS "owner_id!", parent_id, kind AS "kind!",
                     name AS "name!", name_key AS "name_key!", current_revision_id,
                     size AS "size!", version AS "version!", created_at AS "created_at!",
                     updated_at AS "updated_at!", trashed_at, trash_root_id, original_parent_id"#,
        root_id,
        now
    )
    .fetch_all(&mut *conn)
    .await?;
    out.extend(desc);
    Ok(out)
}

/// Restore trash root `root_id` to `parent_id` under `name`/`name_key` (the caller resolved the
/// target parent and any auto-suffix), plus every node whose `trash_root_id = root_id`. Nested
/// trash roots stay trashed. Returns the restored nodes (root first); empty if not a trash root.
pub async fn restore(
    conn: &mut SqliteConnection,
    root_id: &str,
    parent_id: &str,
    name: &str,
    name_key: &str,
    now: i64,
) -> Result<Vec<Node>> {
    let root = sqlx::query_as!(
        Node,
        r#"UPDATE nodes SET parent_id = ?2, name = ?3, name_key = ?4, trashed_at = NULL,
                            trash_root_id = NULL, original_parent_id = NULL,
                            version = version + 1, updated_at = ?5
           WHERE id = ?1 AND trash_root_id = ?1
           RETURNING id AS "id!", owner_id AS "owner_id!", parent_id, kind AS "kind!",
                     name AS "name!", name_key AS "name_key!", current_revision_id,
                     size AS "size!", version AS "version!", created_at AS "created_at!",
                     updated_at AS "updated_at!", trashed_at, trash_root_id, original_parent_id"#,
        root_id,
        parent_id,
        name,
        name_key,
        now
    )
    .fetch_optional(&mut *conn)
    .await?;
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    let mut out = vec![root];
    let desc = sqlx::query_as!(
        Node,
        r#"UPDATE nodes SET trashed_at = NULL, trash_root_id = NULL, version = version + 1,
                            updated_at = ?2
           WHERE trash_root_id = ?1 AND id != ?1
           RETURNING id AS "id!", owner_id AS "owner_id!", parent_id, kind AS "kind!",
                     name AS "name!", name_key AS "name_key!", current_revision_id,
                     size AS "size!", version AS "version!", created_at AS "created_at!",
                     updated_at AS "updated_at!", trashed_at, trash_root_id, original_parent_id"#,
        root_id,
        now
    )
    .fetch_all(&mut *conn)
    .await?;
    out.extend(desc);
    Ok(out)
}

/// Trash roots of an owner ordered by (`trashed_at`, id), keyset-paged (`GET /trash`).
pub async fn list_trash_roots(
    conn: &mut SqliteConnection,
    owner_id: &str,
    after: Option<(i64, &str)>,
    limit: i64,
) -> Result<Vec<Node>> {
    let (after_at, after_id) = match after {
        Some((at, id)) => (Some(at), Some(id)),
        None => (None, None),
    };
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes
         WHERE owner_id = ?1 AND trash_root_id = id
           AND (?2 IS NULL OR trashed_at > ?2 OR (trashed_at = ?2 AND id > ?3))
         ORDER BY trashed_at, id LIMIT ?4",
        owner_id,
        after_at,
        after_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Trash roots (all owners) trashed before `cutoff` — retention purge selection.
pub async fn trash_roots_before(
    conn: &mut SqliteConnection,
    cutoff: i64,
    limit: i64,
) -> Result<Vec<Node>> {
    sqlx::query_as!(
        Node,
        "SELECT id, owner_id, parent_id, kind, name, name_key, current_revision_id, size, version,
                created_at, updated_at, trashed_at, trash_root_id, original_parent_id
         FROM nodes WHERE trash_root_id = id AND trashed_at < ? ORDER BY trashed_at, id LIMIT ?",
        cutoff,
        limit
    )
    .fetch_all(conn)
    .await
}
