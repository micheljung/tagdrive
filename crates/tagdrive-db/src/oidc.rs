//! `oidc_logins`: pending authorization-code logins, single use.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcLogin {
    pub state: String,
    pub binding_hash: Vec<u8>,
    pub pkce_verifier: String,
    pub nonce: String,
    pub return_to: String,
    pub expires_at: i64,
}

pub async fn insert(conn: &mut SqliteConnection, l: &OidcLogin) -> Result<()> {
    sqlx::query!(
        "INSERT INTO oidc_logins (state, binding_hash, pkce_verifier, nonce, return_to, expires_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        l.state,
        l.binding_hash,
        l.pkce_verifier,
        l.nonce,
        l.return_to,
        l.expires_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Consume the login by `state` (`DELETE … RETURNING`): a second call returns None. The caller
/// checks `expires_at`.
pub async fn take(conn: &mut SqliteConnection, state: &str) -> Result<Option<OidcLogin>> {
    sqlx::query_as!(
        OidcLogin,
        r#"DELETE FROM oidc_logins WHERE state = ?
           RETURNING state AS "state!", binding_hash AS "binding_hash!",
                     pkce_verifier AS "pkce_verifier!", nonce AS "nonce!",
                     return_to AS "return_to!", expires_at AS "expires_at!""#,
        state
    )
    .fetch_optional(conn)
    .await
}

/// Number of pending logins that have not expired at `now` (caps unauthenticated row growth).
pub async fn count_pending(conn: &mut SqliteConnection, now: i64) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "n!: i64" FROM oidc_logins WHERE expires_at > ?"#,
        now
    )
    .fetch_one(conn)
    .await
}

pub async fn delete_expired(conn: &mut SqliteConnection, now: i64) -> Result<u64> {
    let r = sqlx::query!("DELETE FROM oidc_logins WHERE expires_at <= ?", now)
        .execute(conn)
        .await?;
    Ok(r.rows_affected())
}
