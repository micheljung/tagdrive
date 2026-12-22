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
