//! `blocks`: rows for content-addressed blocks present in the block store.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub hash: Vec<u8>,
    pub size: i64,
    pub created_at: i64,
}

/// `INSERT OR IGNORE`; returns true if a new row was inserted.
pub async fn insert_or_ignore(
    conn: &mut SqliteConnection,
    hash: &[u8],
    size: i64,
    now: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "INSERT OR IGNORE INTO blocks (hash, size, created_at) VALUES (?, ?, ?)",
        hash,
        size,
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn get(conn: &mut SqliteConnection, hash: &[u8]) -> Result<Option<Block>> {
    sqlx::query_as!(
        Block,
        "SELECT hash, size, created_at FROM blocks WHERE hash = ?",
        hash
    )
    .fetch_optional(conn)
    .await
}

/// Commit possession check (§3.6c): the user holds any lease on `hash`, or one of the user's
/// manifests references it.
pub async fn user_possesses(
    conn: &mut SqliteConnection,
    user_id: &str,
    hash: &[u8],
) -> Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM block_leases WHERE user_id = ?1 AND hash = ?2)
               OR EXISTS (SELECT 1 FROM revision_blocks WHERE owner_id = ?1 AND block_hash = ?2)
           AS "v!: bool""#,
        user_id,
        hash
    )
    .fetch_one(conn)
    .await
}

/// True if any manifest or lease references `hash`.
pub async fn is_referenced(conn: &mut SqliteConnection, hash: &[u8]) -> Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM revision_blocks WHERE block_hash = ?1)
               OR EXISTS (SELECT 1 FROM block_leases WHERE hash = ?1)
           AS "v!: bool""#,
        hash
    )
    .fetch_one(conn)
    .await
}

/// Keyset page over all blocks ordered by hash (fsck).
pub async fn list_page(
    conn: &mut SqliteConnection,
    after: Option<&[u8]>,
    limit: i64,
) -> Result<Vec<Block>> {
    sqlx::query_as!(
        Block,
        "SELECT hash, size, created_at FROM blocks
         WHERE ?1 IS NULL OR hash > ?1 ORDER BY hash LIMIT ?2",
        after,
        limit
    )
    .fetch_all(conn)
    .await
}

/// fsck: hashes referenced by a manifest or a lease that have no `blocks` row (integrity error).
pub async fn referenced_without_row(
    conn: &mut SqliteConnection,
    limit: i64,
) -> Result<Vec<Vec<u8>>> {
    sqlx::query_scalar!(
        r#"SELECT hash AS "hash!: Vec<u8>" FROM (
               SELECT block_hash AS hash FROM revision_blocks
               UNION SELECT hash FROM block_leases
           ) AS r
           WHERE NOT EXISTS (SELECT 1 FROM blocks b WHERE b.hash = r.hash)
           LIMIT ?"#,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Lowercase hex JSON array (`["ab..", ...]`) of `hashes`, the bind format of [`possessed_sizes`].
fn hex_json(hashes: &[&[u8]]) -> String {
    let hex: Vec<String> = hashes
        .iter()
        .map(|h| h.iter().map(|b| format!("{b:02x}")).collect())
        .collect();
    serde_json::Value::from(hex).to_string()
}

/// Commit validation (§3.6c) in one set-based query: the `(hash, size)` of every hash in `hashes` that `user_id`
/// **possesses** (a lease or one of the user's manifests references it) and that has a `blocks` row.
///
/// Possession is evaluated first and the `blocks` table is read only for possessed hashes (`CROSS JOIN` fixes the
/// join order), so the work done for a hash the caller does not possess is the same whether or not another user
/// stored it — no timing oracle on foreign block existence. Duplicates in `hashes` are ignored.
pub async fn possessed_sizes(
    conn: &mut SqliteConnection,
    user_id: &str,
    hashes: &[&[u8]],
) -> Result<Vec<(Vec<u8>, i64)>> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    let json = hex_json(hashes);
    let rows = sqlx::query!(
        r#"WITH req(hash) AS MATERIALIZED (
               SELECT DISTINCT unhex(value) FROM json_each(?2)
           ),
           owned(hash) AS MATERIALIZED (
               SELECT r.hash FROM req r
               WHERE EXISTS (SELECT 1 FROM block_leases l WHERE l.user_id = ?1 AND l.hash = r.hash)
                  OR EXISTS (SELECT 1 FROM revision_blocks rb
                             WHERE rb.owner_id = ?1 AND rb.block_hash = r.hash)
           )
           SELECT b.hash AS "hash!: Vec<u8>", b.size AS "size!: i64"
           FROM owned o CROSS JOIN blocks b ON b.hash = o.hash"#,
        user_id,
        json
    )
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|r| (r.hash, r.size)).collect())
}

/// Query plan of [`possessed_sizes`] (`EXPLAIN QUERY PLAN` detail lines, in order) — used by tests to pin that
/// `blocks` is only probed after the possession filter. The SQL must stay identical to [`possessed_sizes`].
#[doc(hidden)]
pub async fn possessed_sizes_plan(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    use sqlx::Row as _;
    let rows = sqlx::query(
        r#"EXPLAIN QUERY PLAN
           WITH req(hash) AS MATERIALIZED (
               SELECT DISTINCT unhex(value) FROM json_each(?2)
           ),
           owned(hash) AS MATERIALIZED (
               SELECT r.hash FROM req r
               WHERE EXISTS (SELECT 1 FROM block_leases l WHERE l.user_id = ?1 AND l.hash = r.hash)
                  OR EXISTS (SELECT 1 FROM revision_blocks rb
                             WHERE rb.owner_id = ?1 AND rb.block_hash = r.hash)
           )
           SELECT b.hash, b.size
           FROM owned o CROSS JOIN blocks b ON b.hash = o.hash"#,
    )
    .bind("u")
    .bind("[]")
    .fetch_all(conn)
    .await?;
    Ok(rows.iter().map(|r| r.get::<String, _>("detail")).collect())
}
