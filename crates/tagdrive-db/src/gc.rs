//! `gc_candidates` queue and the conditional block-row deletion used by the sweep (§3.10).

use sqlx::SqliteConnection;

use crate::Result;

/// Enqueue (or re-enqueue, resetting the grace clock) a candidate hash.
pub async fn enqueue(conn: &mut SqliteConnection, hash: &[u8], now: i64) -> Result<()> {
    sqlx::query!(
        "INSERT INTO gc_candidates (hash, enqueued_at) VALUES (?, ?)
         ON CONFLICT (hash) DO UPDATE SET enqueued_at = excluded.enqueued_at",
        hash,
        now
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Enqueue every distinct block hash of one revision. Returns rows written.
pub async fn enqueue_revision(
    conn: &mut SqliteConnection,
    revision_id: &str,
    now: i64,
) -> Result<u64> {
    let r = sqlx::query!(
        "INSERT INTO gc_candidates (hash, enqueued_at)
         SELECT DISTINCT block_hash, ?2 FROM revision_blocks WHERE revision_id = ?1
         ON CONFLICT (hash) DO UPDATE SET enqueued_at = excluded.enqueued_at",
        revision_id,
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// Enqueue every distinct block hash of all revisions (current and superseded) of a node
/// (purge). Returns rows written.
pub async fn enqueue_node(conn: &mut SqliteConnection, node_id: &str, now: i64) -> Result<u64> {
    let r = sqlx::query!(
        "INSERT INTO gc_candidates (hash, enqueued_at)
         SELECT DISTINCT rb.block_hash, ?2 FROM revisions r
         JOIN revision_blocks rb ON rb.revision_id = r.id
         WHERE r.node_id = ?1
         ON CONFLICT (hash) DO UPDATE SET enqueued_at = excluded.enqueued_at",
        node_id,
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// `enqueued_at` of a candidate, if queued.
pub async fn get(conn: &mut SqliteConnection, hash: &[u8]) -> Result<Option<i64>> {
    sqlx::query_scalar!("SELECT enqueued_at FROM gc_candidates WHERE hash = ?", hash)
        .fetch_optional(conn)
        .await
}

/// Up to `limit` candidates enqueued before `cutoff` (`now - gc.grace`), oldest first.
pub async fn due(conn: &mut SqliteConnection, cutoff: i64, limit: i64) -> Result<Vec<Vec<u8>>> {
    sqlx::query_scalar!(
        "SELECT hash FROM gc_candidates WHERE enqueued_at < ? ORDER BY enqueued_at LIMIT ?",
        cutoff,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Delete the `blocks` row iff no manifest and no lease references `hash`. Returns true if a row
/// was deleted (the caller then unlinks the file while still holding `HashLocks[h]`).
pub async fn delete_block_if_unreferenced(
    conn: &mut SqliteConnection,
    hash: &[u8],
) -> Result<bool> {
    let r = sqlx::query!(
        "DELETE FROM blocks WHERE hash = ?1
           AND NOT EXISTS (SELECT 1 FROM revision_blocks WHERE block_hash = ?1)
           AND NOT EXISTS (SELECT 1 FROM block_leases WHERE hash = ?1)",
        hash
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Remove a candidate row.
pub async fn remove(conn: &mut SqliteConnection, hash: &[u8]) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM gc_candidates WHERE hash = ?", hash)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// fsck: enqueue every unreferenced block row that is not queued yet. Returns rows enqueued.
pub async fn enqueue_unreferenced_unqueued(conn: &mut SqliteConnection, now: i64) -> Result<u64> {
    let r = sqlx::query!(
        "INSERT INTO gc_candidates (hash, enqueued_at)
         SELECT b.hash, ? FROM blocks b
         WHERE NOT EXISTS (SELECT 1 FROM revision_blocks rb WHERE rb.block_hash = b.hash)
           AND NOT EXISTS (SELECT 1 FROM block_leases l WHERE l.hash = b.hash)
           AND NOT EXISTS (SELECT 1 FROM gc_candidates g WHERE g.hash = b.hash)",
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// Enqueue `hash` unless it is already queued (keeps an existing candidate's grace clock). Returns true if
/// inserted. Used for orphan block files found by the incremental scan.
pub async fn enqueue_if_absent(conn: &mut SqliteConnection, hash: &[u8], now: i64) -> Result<bool> {
    let r = sqlx::query!(
        "INSERT INTO gc_candidates (hash, enqueued_at) VALUES (?, ?) ON CONFLICT (hash) DO NOTHING",
        hash,
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Number of queued GC candidates (metrics).
pub async fn count(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar!(r#"SELECT COUNT(*) AS "v!: i64" FROM gc_candidates"#)
        .fetch_one(conn)
        .await
}
