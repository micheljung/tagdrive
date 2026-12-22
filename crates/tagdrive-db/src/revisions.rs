//! `revisions` and `revision_blocks` (file manifests).

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub id: String,
    pub node_id: String,
    pub owner_id: String,
    pub base_revision_id: Option<String>,
    pub size: i64,
    pub block_count: i64,
    pub chunker: String,
    pub client_mtime: Option<i64>,
    pub origin: Option<String>,
    pub created_at: i64,
    pub superseded_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionBlock {
    pub revision_id: String,
    pub idx: i64,
    pub owner_id: String,
    pub block_hash: Vec<u8>,
    pub offset: i64,
    pub size: i64,
}

/// One manifest entry to insert; `offset` is server-derived by the caller.
#[derive(Debug, Clone, Copy)]
pub struct NewBlock<'a> {
    pub hash: &'a [u8],
    pub offset: i64,
    pub size: i64,
}

pub async fn insert(conn: &mut SqliteConnection, r: &Revision) -> Result<()> {
    sqlx::query!(
        "INSERT INTO revisions (id, node_id, owner_id, base_revision_id, size, block_count, chunker,
                                client_mtime, origin, created_at, superseded_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        r.id,
        r.node_id,
        r.owner_id,
        r.base_revision_id,
        r.size,
        r.block_count,
        r.chunker,
        r.client_mtime,
        r.origin,
        r.created_at,
        r.superseded_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<Revision>> {
    sqlx::query_as!(
        Revision,
        "SELECT id, node_id, owner_id, base_revision_id, size, block_count, chunker, client_mtime,
                origin, created_at, superseded_at
         FROM revisions WHERE id = ?",
        id
    )
    .fetch_optional(conn)
    .await
}

/// All revisions of a node (current and superseded), oldest first.
pub async fn list_for_node(conn: &mut SqliteConnection, node_id: &str) -> Result<Vec<Revision>> {
    sqlx::query_as!(
        Revision,
        "SELECT id, node_id, owner_id, base_revision_id, size, block_count, chunker, client_mtime,
                origin, created_at, superseded_at
         FROM revisions WHERE node_id = ? ORDER BY created_at, id",
        node_id
    )
    .fetch_all(conn)
    .await
}

/// Mark a revision superseded (once). Returns false if absent or already superseded.
pub async fn supersede(conn: &mut SqliteConnection, id: &str, now: i64) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE revisions SET superseded_at = ? WHERE id = ? AND superseded_at IS NULL",
        now,
        id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Ids of revisions superseded before `cutoff`, oldest first.
pub async fn superseded_before(
    conn: &mut SqliteConnection,
    cutoff: i64,
    limit: i64,
) -> Result<Vec<String>> {
    sqlx::query_scalar!(
        "SELECT id FROM revisions
         WHERE superseded_at IS NOT NULL AND superseded_at < ?
         ORDER BY superseded_at LIMIT ?",
        cutoff,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Delete one revision (cascades its `revision_blocks`).
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM revisions WHERE id = ?", id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Superseded-revision reaper batch (§3.10): for up to `limit` revisions superseded before
/// `cutoff`, enqueue their block hashes as GC candidates (`enqueued_at = now`) and delete them.
/// Returns the number of revisions reaped.
pub async fn reap_superseded_before(
    conn: &mut SqliteConnection,
    cutoff: i64,
    limit: i64,
    now: i64,
) -> Result<u64> {
    let ids = superseded_before(&mut *conn, cutoff, limit).await?;
    for id in &ids {
        crate::gc::enqueue_revision(&mut *conn, id, now).await?;
        delete(&mut *conn, id).await?;
    }
    Ok(ids.len() as u64)
}

/// Insert manifest entries `idx = 0..` for a revision.
pub async fn insert_blocks(
    conn: &mut SqliteConnection,
    revision_id: &str,
    owner_id: &str,
    blocks: &[NewBlock<'_>],
) -> Result<()> {
    for (idx, b) in blocks.iter().enumerate() {
        let idx = idx as i64;
        sqlx::query!(
            r#"INSERT INTO revision_blocks (revision_id, idx, owner_id, block_hash, "offset", size)
               VALUES (?, ?, ?, ?, ?, ?)"#,
            revision_id,
            idx,
            owner_id,
            b.hash,
            b.offset,
            b.size
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Manifest page: entries with `idx >= from_idx` ordered by idx.
pub async fn blocks_page(
    conn: &mut SqliteConnection,
    revision_id: &str,
    from_idx: i64,
    limit: i64,
) -> Result<Vec<RevisionBlock>> {
    sqlx::query_as!(
        RevisionBlock,
        r#"SELECT revision_id, idx, owner_id, block_hash, "offset" AS "offset", size
           FROM revision_blocks WHERE revision_id = ? AND idx >= ? ORDER BY idx LIMIT ?"#,
        revision_id,
        from_idx,
        limit
    )
    .fetch_all(conn)
    .await
}

/// The entry whose byte range contains `offset` (range-request start), if any.
pub async fn block_at_offset(
    conn: &mut SqliteConnection,
    revision_id: &str,
    offset: i64,
) -> Result<Option<RevisionBlock>> {
    sqlx::query_as!(
        RevisionBlock,
        r#"SELECT revision_id AS "revision_id!", idx AS "idx!", owner_id AS "owner_id!",
                  block_hash AS "block_hash!", "offset" AS "offset!", size AS "size!"
           FROM revision_blocks
           WHERE revision_id = ?1 AND "offset" <= ?2 AND "offset" + size > ?2
           ORDER BY "offset" DESC LIMIT 1"#,
        revision_id,
        offset
    )
    .fetch_optional(conn)
    .await
}

/// Possession via an owned manifest: `revision_blocks(owner_id, block_hash)` exists.
pub async fn owner_references(
    conn: &mut SqliteConnection,
    owner_id: &str,
    hash: &[u8],
) -> Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM revision_blocks WHERE owner_id = ? AND block_hash = ?)
           AS "v!: bool""#,
        owner_id,
        hash
    )
    .fetch_one(conn)
    .await
}
