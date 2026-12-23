//! Name search over the live nodes of an owner (`GET /search`) and the ancestor folders of the hits.
//!
//! A plain scan of the owner's nodes (bounded by `quota.max_nodes`); no full-text index. Terms are matched
//! with `instr` on `name_key`, never `LIKE`, so `%` and `_` in a query are literal.

use sqlx::SqliteConnection;

use crate::nodes::Node;
use crate::Result;

/// What a search matches. Every set condition must hold; the root folder and trashed nodes never match.
#[derive(Debug, Clone, Copy)]
pub struct Filter<'a> {
    pub owner_id: &'a str,
    /// Case-folded terms (`name_key` form); each must be a substring of the node's `name_key`.
    pub terms: &'a [String],
    /// `nodes.kind` (`folder` / `file`).
    pub kind: Option<&'a str>,
    /// Lowercase extensions without the dot; the `name_key` must end in `.<ext>` for one of them.
    pub extensions: Option<&'a [&'a str]>,
    /// Labels that must all be assigned (duplicates ignored).
    pub label_ids: &'a [String],
    /// `updated_at >= modified_after`.
    pub modified_after: Option<i64>,
}

/// A folder on the path to a search hit (`GET /search` `ancestors`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestor {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
}

struct Params {
    terms: String,
    extensions: Option<String>,
    labels: String,
}

/// The list parameters as JSON arrays (bound to `json_each`).
fn params(f: &Filter<'_>) -> Params {
    const OK: &str = "serializing strings cannot fail";
    Params {
        terms: serde_json::to_string(f.terms).expect(OK),
        extensions: f.extensions.map(|e| serde_json::to_string(e).expect(OK)),
        labels: serde_json::to_string(f.label_ids).expect(OK),
    }
}

/// Matches of `f` ordered by `name_key`, then id; keyset-paged after `(name_key, id)`.
pub async fn by_name(
    conn: &mut SqliteConnection,
    f: &Filter<'_>,
    after: Option<(&str, &str)>,
    limit: i64,
) -> Result<Vec<Node>> {
    let p = params(f);
    let (after_key, after_id) = after.unzip();
    sqlx::query_as!(
        Node,
        r#"SELECT n.id AS "id!", n.owner_id AS "owner_id!", n.parent_id, n.kind AS "kind!",
                  n.name AS "name!", n.name_key AS "name_key!", n.current_revision_id,
                  n.size AS "size!", n.version AS "version!", n.created_at AS "created_at!",
                  n.updated_at AS "updated_at!", n.trashed_at, n.trash_root_id,
                  n.original_parent_id
           FROM nodes n
           WHERE n.owner_id = ?1 AND n.trashed_at IS NULL AND n.parent_id IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM json_each(?2) t WHERE instr(n.name_key, t.value) = 0)
             AND (?3 IS NULL OR n.kind = ?3)
             AND (?4 IS NULL OR EXISTS (SELECT 1 FROM json_each(?4) e
                    WHERE length(n.name_key) > length(e.value) + 1
                      AND substr(n.name_key, -length(e.value) - 1) = '.' || e.value))
             AND (json_array_length(?5) = 0
                  OR (SELECT COUNT(DISTINCT nl.label_id) FROM node_labels nl
                      WHERE nl.node_id = n.id AND nl.label_id IN (SELECT value FROM json_each(?5)))
                     = (SELECT COUNT(DISTINCT value) FROM json_each(?5)))
             AND (?6 IS NULL OR n.updated_at >= ?6)
             AND (?7 IS NULL OR n.name_key > ?7 OR (n.name_key = ?7 AND n.id > ?8))
           ORDER BY n.name_key, n.id LIMIT ?9"#,
        f.owner_id,
        p.terms,
        f.kind,
        p.extensions,
        p.labels,
        f.modified_after,
        after_key,
        after_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Matches of `f`, most recently updated first (`updated_at` desc, then id desc); keyset-paged after
/// `(updated_at, id)`.
pub async fn by_modified(
    conn: &mut SqliteConnection,
    f: &Filter<'_>,
    after: Option<(i64, &str)>,
    limit: i64,
) -> Result<Vec<Node>> {
    let p = params(f);
    let (after_at, after_id) = after.unzip();
    sqlx::query_as!(
        Node,
        r#"SELECT n.id AS "id!", n.owner_id AS "owner_id!", n.parent_id, n.kind AS "kind!",
                  n.name AS "name!", n.name_key AS "name_key!", n.current_revision_id,
                  n.size AS "size!", n.version AS "version!", n.created_at AS "created_at!",
                  n.updated_at AS "updated_at!", n.trashed_at, n.trash_root_id,
                  n.original_parent_id
           FROM nodes n
           WHERE n.owner_id = ?1 AND n.trashed_at IS NULL AND n.parent_id IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM json_each(?2) t WHERE instr(n.name_key, t.value) = 0)
             AND (?3 IS NULL OR n.kind = ?3)
             AND (?4 IS NULL OR EXISTS (SELECT 1 FROM json_each(?4) e
                    WHERE length(n.name_key) > length(e.value) + 1
                      AND substr(n.name_key, -length(e.value) - 1) = '.' || e.value))
             AND (json_array_length(?5) = 0
                  OR (SELECT COUNT(DISTINCT nl.label_id) FROM node_labels nl
                      WHERE nl.node_id = n.id AND nl.label_id IN (SELECT value FROM json_each(?5)))
                     = (SELECT COUNT(DISTINCT value) FROM json_each(?5)))
             AND (?6 IS NULL OR n.updated_at >= ?6)
             AND (?7 IS NULL OR n.updated_at < ?7 OR (n.updated_at = ?7 AND n.id < ?8))
           ORDER BY n.updated_at DESC, n.id DESC LIMIT ?9"#,
        f.owner_id,
        p.terms,
        f.kind,
        p.extensions,
        p.labels,
        f.modified_after,
        after_at,
        after_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// `folder_ids` and all their ancestors up to the root, each once, ordered by id. Only nodes of `owner_id`
/// are followed. `UNION` drops rows already visited, so a corrupted (cyclic) parent chain terminates.
pub async fn ancestors(
    conn: &mut SqliteConnection,
    owner_id: &str,
    folder_ids: &[String],
) -> Result<Vec<Ancestor>> {
    let ids = serde_json::to_string(folder_ids).expect("serializing strings cannot fail");
    sqlx::query_as!(
        Ancestor,
        r#"WITH RECURSIVE up(id) AS (
               SELECT value FROM json_each(?2)
               UNION
               SELECT n.parent_id FROM nodes n JOIN up ON n.id = up.id
               WHERE n.owner_id = ?1 AND n.parent_id IS NOT NULL
           )
           SELECT n.id AS "id!", n.parent_id, n.name AS "name!"
           FROM up JOIN nodes n ON n.id = up.id
           WHERE n.owner_id = ?1
           ORDER BY n.id"#,
        owner_id,
        ids
    )
    .fetch_all(conn)
    .await
}
