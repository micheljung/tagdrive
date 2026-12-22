//! `upload_sessions` (browser resumable uploads, §3.7).

use sqlx::SqliteConnection;

use crate::Result;

/// Session status values (CHECK-constrained in the schema).
pub mod status {
    pub const RECEIVING: &str = "receiving";
    pub const PROCESSING: &str = "processing";
    pub const COMMITTED: &str = "committed";
    pub const FAILED: &str = "failed";
    pub const ABORTED: &str = "aborted";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadSession {
    pub id: String,
    pub user_id: String,
    pub parent_id: String,
    pub name: String,
    pub on_conflict: String,
    pub target_node_id: Option<String>,
    pub base_revision_id: Option<String>,
    pub declared_size: i64,
    pub reserved_bytes: i64,
    pub received_bytes: i64,
    pub status: String,
    pub result_node_id: Option<String>,
    pub result_revision_id: Option<String>,
    pub error: Option<String>,
    pub client_mtime: Option<i64>,
    pub last_activity_at: i64,
    pub expires_at: i64,
}

pub async fn insert(conn: &mut SqliteConnection, s: &UploadSession) -> Result<()> {
    sqlx::query!(
        "INSERT INTO upload_sessions (id, user_id, parent_id, name, on_conflict, target_node_id,
                                      base_revision_id, declared_size, reserved_bytes,
                                      received_bytes, status, result_node_id, result_revision_id,
                                      error, client_mtime, last_activity_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        s.id,
        s.user_id,
        s.parent_id,
        s.name,
        s.on_conflict,
        s.target_node_id,
        s.base_revision_id,
        s.declared_size,
        s.reserved_bytes,
        s.received_bytes,
        s.status,
        s.result_node_id,
        s.result_revision_id,
        s.error,
        s.client_mtime,
        s.last_activity_at,
        s.expires_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<UploadSession>> {
    sqlx::query_as!(
        UploadSession,
        "SELECT id, user_id, parent_id, name, on_conflict, target_node_id, base_revision_id,
                declared_size, reserved_bytes, received_bytes, status, result_node_id,
                result_revision_id, error, client_mtime, last_activity_at, expires_at
         FROM upload_sessions WHERE id = ?",
        id
    )
    .fetch_optional(conn)
    .await
}

/// Number of the user's sessions in `receiving` or `processing` (cap check).
pub async fn count_active(conn: &mut SqliteConnection, user_id: &str) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "v!: i64" FROM upload_sessions
           WHERE user_id = ? AND status IN ('receiving', 'processing')"#,
        user_id
    )
    .fetch_one(conn)
    .await
}

/// Σ `declared_size` of the user's active (`receiving`/`processing`) sessions: bytes that may be staged on disk.
pub async fn active_declared_bytes(conn: &mut SqliteConnection, user_id: &str) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(declared_size), 0) AS "v!: i64" FROM upload_sessions
           WHERE user_id = ? AND status IN ('receiving', 'processing')"#,
        user_id
    )
    .fetch_one(conn)
    .await
}

/// Record a durable offset while `receiving`; also refreshes activity and expiry.
pub async fn set_received(
    conn: &mut SqliteConnection,
    id: &str,
    received_bytes: i64,
    now: i64,
    expires_at: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE upload_sessions SET received_bytes = ?, last_activity_at = ?, expires_at = ?
         WHERE id = ? AND status = 'receiving'",
        received_bytes,
        now,
        expires_at,
        id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Compare-and-set `status` from `from` to `to`. Returns false if the current status differs.
pub async fn cas_status(
    conn: &mut SqliteConnection,
    id: &str,
    from: &str,
    to: &str,
    now: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE upload_sessions SET status = ?, last_activity_at = ? WHERE id = ? AND status = ?",
        to,
        now,
        id,
        from
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// §3.6f: `processing` → `committed` with results. Returns false if not `processing`.
pub async fn mark_committed(
    conn: &mut SqliteConnection,
    id: &str,
    node_id: &str,
    revision_id: &str,
    now: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE upload_sessions
         SET status = 'committed', result_node_id = ?, result_revision_id = ?,
             last_activity_at = ?
         WHERE id = ? AND status = 'processing'",
        node_id,
        revision_id,
        now,
        id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Move an active (`receiving`/`processing`) session to `failed` or `aborted` with an optional
/// error. Returns the session as it was before (for refunding `reserved_bytes`), or None if it
/// was not active.
pub async fn finish(
    conn: &mut SqliteConnection,
    id: &str,
    to: &str,
    error: Option<&str>,
    now: i64,
) -> Result<Option<UploadSession>> {
    let before = get(&mut *conn, id).await?;
    let r = sqlx::query!(
        "UPDATE upload_sessions SET status = ?, error = ?, last_activity_at = ?
         WHERE id = ? AND status IN ('receiving', 'processing')",
        to,
        error,
        now,
        id
    )
    .execute(conn)
    .await?;
    Ok(if r.rows_affected() == 1 { before } else { None })
}

/// All sessions in `status` (startup recovery).
pub async fn list_by_status(
    conn: &mut SqliteConnection,
    status: &str,
) -> Result<Vec<UploadSession>> {
    sqlx::query_as!(
        UploadSession,
        "SELECT id, user_id, parent_id, name, on_conflict, target_node_id, base_revision_id,
                declared_size, reserved_bytes, received_bytes, status, result_node_id,
                result_revision_id, error, client_mtime, last_activity_at, expires_at
         FROM upload_sessions WHERE status = ? ORDER BY id",
        status
    )
    .fetch_all(conn)
    .await
}

/// `receiving` sessions with `expires_at <= now` (expiry sweep).
pub async fn expired_receiving(
    conn: &mut SqliteConnection,
    now: i64,
    limit: i64,
) -> Result<Vec<UploadSession>> {
    sqlx::query_as!(
        UploadSession,
        "SELECT id, user_id, parent_id, name, on_conflict, target_node_id, base_revision_id,
                declared_size, reserved_bytes, received_bytes, status, result_node_id,
                result_revision_id, error, client_mtime, last_activity_at, expires_at
         FROM upload_sessions WHERE status = 'receiving' AND expires_at <= ?
         ORDER BY expires_at LIMIT ?",
        now,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Delete a session row (e.g. retention of finished sessions).
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM upload_sessions WHERE id = ?", id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Retention of finished sessions: deletes up to `limit` `committed`/`failed`/`aborted` sessions whose last activity
/// is at or before `cutoff` and that hold no block leases. Returns the number of deleted rows.
pub async fn delete_finished_before(
    conn: &mut SqliteConnection,
    cutoff: i64,
    limit: i64,
) -> Result<u64> {
    let r = sqlx::query!(
        "DELETE FROM upload_sessions WHERE id IN (
             SELECT s.id FROM upload_sessions s
             WHERE s.status IN ('committed', 'failed', 'aborted') AND s.last_activity_at <= ?1
               AND NOT EXISTS (SELECT 1 FROM block_leases l WHERE l.holder = s.id)
             LIMIT ?2
         )",
        cutoff,
        limit
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// Number of `receiving`/`processing` sessions of all users (metrics).
pub async fn count_all_active(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "v!: i64" FROM upload_sessions
           WHERE status IN ('receiving', 'processing')"#
    )
    .fetch_one(conn)
    .await
}
