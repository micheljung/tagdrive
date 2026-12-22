//! `api_tokens`: personal access tokens keyed by SHA-256 of the secret.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiToken {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub token_hash: Vec<u8>,
    pub prefix: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

pub async fn insert(conn: &mut SqliteConnection, t: &ApiToken) -> Result<()> {
    sqlx::query!(
        "INSERT INTO api_tokens (id, user_id, name, token_hash, prefix, created_at, last_used_at,
                                 expires_at, revoked_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        t.id,
        t.user_id,
        t.name,
        t.token_hash,
        t.prefix,
        t.created_at,
        t.last_used_at,
        t.expires_at,
        t.revoked_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Look up by hash (no validity filtering; the caller checks revoked/expired/user state).
pub async fn get_by_hash(
    conn: &mut SqliteConnection,
    token_hash: &[u8],
) -> Result<Option<ApiToken>> {
    sqlx::query_as!(
        ApiToken,
        "SELECT id, user_id, name, token_hash, prefix, created_at, last_used_at, expires_at,
                revoked_at
         FROM api_tokens WHERE token_hash = ?",
        token_hash
    )
    .fetch_optional(conn)
    .await
}

pub async fn list_for_user(conn: &mut SqliteConnection, user_id: &str) -> Result<Vec<ApiToken>> {
    sqlx::query_as!(
        ApiToken,
        "SELECT id, user_id, name, token_hash, prefix, created_at, last_used_at, expires_at,
                revoked_at
         FROM api_tokens WHERE user_id = ? ORDER BY created_at, id",
        user_id
    )
    .fetch_all(conn)
    .await
}

/// Revoke the user's token (once). Returns false if absent, foreign, or already revoked.
pub async fn revoke(
    conn: &mut SqliteConnection,
    user_id: &str,
    id: &str,
    now: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE api_tokens SET revoked_at = ?
         WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
        now,
        id,
        user_id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn touch_last_used(conn: &mut SqliteConnection, id: &str, now: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE api_tokens SET last_used_at = ? WHERE id = ?",
        now,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}
