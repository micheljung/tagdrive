//! `block_leases`: per-holder possession of uploaded-but-uncommitted blocks, with charge-once
//! pending accounting (§3.5, §3.7).

use sqlx::SqliteConnection;

use crate::Result;

/// Holder value for leases created by `PUT /blocks/{hash}`.
pub const HOLDER_DIRECT: &str = "direct";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: String,
    pub user_id: String,
    pub hash: Vec<u8>,
    pub holder: String,
    pub size: i64,
    pub charged: bool,
    pub expires_at: i64,
}

/// Outcome of [`upsert_direct`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectLease {
    /// New lease with `charged = 1`: the PUT's reservation is now held by the lease — keep it.
    Charged,
    /// A direct lease already existed (expiry extended, `charged` unchanged) or the user already
    /// references the hash (new lease with `charged = 0`): the caller must refund its reservation.
    NotCharged,
}

/// Lease upsert for a block PUT (§3.5 step 3). `id` is used only if a new row is inserted.
pub async fn upsert_direct(
    conn: &mut SqliteConnection,
    id: &str,
    user_id: &str,
    hash: &[u8],
    size: i64,
    expires_at: i64,
) -> Result<DirectLease> {
    let extended = sqlx::query!(
        "UPDATE block_leases SET expires_at = MAX(expires_at, ?)
         WHERE user_id = ? AND hash = ? AND holder = 'direct'",
        expires_at,
        user_id,
        hash
    )
    .execute(&mut *conn)
    .await?;
    if extended.rows_affected() == 1 {
        return Ok(DirectLease::NotCharged);
    }
    let referenced = crate::revisions::owner_references(&mut *conn, user_id, hash).await?;
    let charged = !referenced;
    sqlx::query!(
        "INSERT INTO block_leases (id, user_id, hash, holder, size, charged, expires_at)
         VALUES (?, ?, ?, 'direct', ?, ?, ?)",
        id,
        user_id,
        hash,
        size,
        charged,
        expires_at
    )
    .execute(conn)
    .await?;
    Ok(if charged {
        DirectLease::Charged
    } else {
        DirectLease::NotCharged
    })
}

/// Lease for an upload session's block (`holder` = upload id, `charged = 0`: covered by the
/// session reservation). Re-upserting extends `expires_at`.
pub async fn upsert_holder(
    conn: &mut SqliteConnection,
    id: &str,
    user_id: &str,
    hash: &[u8],
    holder: &str,
    size: i64,
    expires_at: i64,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO block_leases (id, user_id, hash, holder, size, charged, expires_at)
         VALUES (?, ?, ?, ?, ?, 0, ?)
         ON CONFLICT (user_id, hash, holder)
         DO UPDATE SET expires_at = MAX(expires_at, excluded.expires_at)",
        id,
        user_id,
        hash,
        holder,
        size,
        expires_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(
    conn: &mut SqliteConnection,
    user_id: &str,
    hash: &[u8],
    holder: &str,
) -> Result<Option<Lease>> {
    sqlx::query_as!(
        Lease,
        r#"SELECT id, user_id, hash, holder, size, charged AS "charged: bool", expires_at
           FROM block_leases WHERE user_id = ? AND hash = ? AND holder = ?"#,
        user_id,
        hash,
        holder
    )
    .fetch_optional(conn)
    .await
}

pub async fn list_for_user(conn: &mut SqliteConnection, user_id: &str) -> Result<Vec<Lease>> {
    sqlx::query_as!(
        Lease,
        r#"SELECT id, user_id, hash, holder, size, charged AS "charged: bool", expires_at
           FROM block_leases WHERE user_id = ? ORDER BY expires_at, id"#,
        user_id
    )
    .fetch_all(conn)
    .await
}

/// Commit step (§3.6e): delete the user's leases on `hashes` whose holder is `direct` or
/// `upload_id`. Returns Σ size of the deleted `charged = 1` leases — the caller refunds it from
/// `pending_bytes` in the same tx.
pub async fn delete_for_commit(
    conn: &mut SqliteConnection,
    user_id: &str,
    upload_id: Option<&str>,
    hashes: &[&[u8]],
) -> Result<i64> {
    let mut refund = 0i64;
    for h in hashes {
        let rows = sqlx::query!(
            r#"DELETE FROM block_leases
               WHERE user_id = ?1 AND hash = ?2 AND (holder = 'direct' OR holder IS ?3)
               RETURNING size AS "size!", charged AS "charged!: bool""#,
            user_id,
            h,
            upload_id
        )
        .fetch_all(&mut *conn)
        .await?;
        refund += rows
            .iter()
            .filter(|r| r.charged)
            .map(|r| r.size)
            .sum::<i64>();
    }
    Ok(refund)
}

/// Delete `rows` and, in the same tx, refund each charged lease's size to its user and enqueue
/// each hash as a GC candidate.
async fn settle_deleted(conn: &mut SqliteConnection, rows: &[Lease], now: i64) -> Result<()> {
    for l in rows {
        if l.charged {
            crate::users::refund_pending(&mut *conn, &l.user_id, l.size).await?;
        }
        crate::gc::enqueue(&mut *conn, &l.hash, now).await?;
    }
    Ok(())
}

/// Release all leases of a holder (upload id): delete them, refund charged sizes, enqueue GC
/// candidates. Returns the released leases.
pub async fn release_holder(
    conn: &mut SqliteConnection,
    holder: &str,
    now: i64,
) -> Result<Vec<Lease>> {
    let rows = sqlx::query_as!(
        Lease,
        r#"DELETE FROM block_leases WHERE holder = ?
           RETURNING id AS "id!", user_id AS "user_id!", hash AS "hash!", holder AS "holder!",
                     size AS "size!", charged AS "charged!: bool", expires_at AS "expires_at!""#,
        holder
    )
    .fetch_all(&mut *conn)
    .await?;
    settle_deleted(conn, &rows, now).await?;
    Ok(rows)
}

/// Expired-lease reaper batch (§3.10): delete up to `limit` leases with `expires_at <= now`,
/// refund charged sizes, enqueue hashes. Returns the reaped leases.
pub async fn reap_expired(conn: &mut SqliteConnection, now: i64, limit: i64) -> Result<Vec<Lease>> {
    let rows = sqlx::query_as!(
        Lease,
        r#"DELETE FROM block_leases WHERE id IN (
               SELECT id FROM block_leases WHERE expires_at <= ?1 ORDER BY expires_at LIMIT ?2
           )
           RETURNING id AS "id!", user_id AS "user_id!", hash AS "hash!", holder AS "holder!",
                     size AS "size!", charged AS "charged!: bool", expires_at AS "expires_at!""#,
        now,
        limit
    )
    .fetch_all(&mut *conn)
    .await?;
    settle_deleted(conn, &rows, now).await?;
    Ok(rows)
}

/// Distinct non-`direct` holders (upload session ids) that still hold leases (startup recovery).
pub async fn upload_holders(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    sqlx::query_scalar!(
        "SELECT DISTINCT holder FROM block_leases WHERE holder <> 'direct' ORDER BY holder"
    )
    .fetch_all(conn)
    .await
}

/// Number of block leases of all users (metrics).
pub async fn count_all(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar!(r#"SELECT COUNT(*) AS "v!: i64" FROM block_leases"#)
        .fetch_one(conn)
        .await
}
