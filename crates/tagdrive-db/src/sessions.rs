//! `sessions`: web sessions keyed by SHA-256 of the cookie value.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id_hash: Vec<u8>,
    pub user_id: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub idle_expires_at: i64,
    pub abs_expires_at: i64,
    pub user_agent: Option<String>,
}

pub async fn insert(conn: &mut SqliteConnection, s: &Session) -> Result<()> {
    sqlx::query!(
        "INSERT INTO sessions (id_hash, user_id, created_at, last_seen_at, idle_expires_at,
                               abs_expires_at, user_agent)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        s.id_hash,
        s.user_id,
        s.created_at,
        s.last_seen_at,
        s.idle_expires_at,
        s.abs_expires_at,
        s.user_agent
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Look up by hash, returning only sessions not yet idle- or absolutely-expired at `now`.
pub async fn get_valid(
    conn: &mut SqliteConnection,
    id_hash: &[u8],
    now: i64,
) -> Result<Option<Session>> {
    sqlx::query_as!(
        Session,
        "SELECT id_hash, user_id, created_at, last_seen_at, idle_expires_at, abs_expires_at,
                user_agent
         FROM sessions WHERE id_hash = ?1 AND idle_expires_at > ?2 AND abs_expires_at > ?2",
        id_hash,
        now
    )
    .fetch_optional(conn)
    .await
}

/// Slide the idle expiry (capped by the absolute expiry).
pub async fn touch(
    conn: &mut SqliteConnection,
    id_hash: &[u8],
    now: i64,
    idle_expires_at: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE sessions SET last_seen_at = ?, idle_expires_at = MIN(?, abs_expires_at)
         WHERE id_hash = ?",
        now,
        idle_expires_at,
        id_hash
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn delete(conn: &mut SqliteConnection, id_hash: &[u8]) -> Result<bool> {
    let r = sqlx::query!("DELETE FROM sessions WHERE id_hash = ?", id_hash)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn delete_for_user(conn: &mut SqliteConnection, user_id: &str) -> Result<u64> {
    let r = sqlx::query!("DELETE FROM sessions WHERE user_id = ?", user_id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected())
}

/// Delete idle- or absolutely-expired sessions. Returns rows deleted.
pub async fn delete_expired(conn: &mut SqliteConnection, now: i64) -> Result<u64> {
    let r = sqlx::query!(
        "DELETE FROM sessions WHERE abs_expires_at <= ?1 OR idle_expires_at <= ?1",
        now
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}
