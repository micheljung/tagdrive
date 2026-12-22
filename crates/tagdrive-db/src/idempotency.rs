//! `idempotency_keys`: stored responses of mutating POSTs (§3.4), 24 h retention.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyRecord {
    pub user_id: String,
    pub key: String,
    pub route: String,
    pub request_hash: Vec<u8>,
    /// HTTP status of the stored response.
    pub status: i64,
    /// Stored response body.
    pub body: Vec<u8>,
    pub created_at: i64,
}

pub async fn get(
    conn: &mut SqliteConnection,
    user_id: &str,
    key: &str,
) -> Result<Option<IdempotencyRecord>> {
    sqlx::query_as!(
        IdempotencyRecord,
        "SELECT user_id, key, route, request_hash, status, body, created_at
         FROM idempotency_keys WHERE user_id = ? AND key = ?",
        user_id,
        key
    )
    .fetch_optional(conn)
    .await
}

/// Store a record (same tx as the mutation). Unique violation if the key already exists.
pub async fn put(conn: &mut SqliteConnection, r: &IdempotencyRecord) -> Result<()> {
    sqlx::query!(
        "INSERT INTO idempotency_keys (user_id, key, route, request_hash, status, body, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        r.user_id,
        r.key,
        r.route,
        r.request_hash,
        r.status,
        r.body,
        r.created_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Retention: delete records created before `cutoff`. Returns rows deleted.
pub async fn delete_before(conn: &mut SqliteConnection, cutoff: i64) -> Result<u64> {
    let r = sqlx::query!("DELETE FROM idempotency_keys WHERE created_at < ?", cutoff)
        .execute(conn)
        .await?;
    Ok(r.rows_affected())
}
