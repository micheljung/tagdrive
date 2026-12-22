//! `users`: identity, quota accounting (`used_bytes`, `pending_bytes`) and per-user change seq.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub is_admin: bool,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub pending_bytes: i64,
    pub change_seq: i64,
    pub disabled: bool,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// Input for [`upsert_oidc`]. `id`, `quota_bytes` and `now` (as `created_at`) are used only when
/// the user is created; on conflict the profile fields, `is_admin` and `last_login_at` are updated.
#[derive(Debug, Clone)]
pub struct UpsertUser<'a> {
    pub id: &'a str,
    pub issuer: &'a str,
    pub subject: &'a str,
    pub email: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub is_admin: bool,
    pub quota_bytes: i64,
    pub now: i64,
}

/// JIT upsert keyed by `(issuer, subject)`; sets `last_login_at = now`. Returns the stored row.
pub async fn upsert_oidc(conn: &mut SqliteConnection, u: &UpsertUser<'_>) -> Result<User> {
    sqlx::query_as!(
        User,
        r#"INSERT INTO users (id, issuer, subject, email, display_name, is_admin, quota_bytes,
                              created_at, last_login_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
           ON CONFLICT (issuer, subject) DO UPDATE SET
               email = excluded.email,
               display_name = excluded.display_name,
               is_admin = excluded.is_admin,
               last_login_at = excluded.last_login_at
           RETURNING id AS "id!", issuer AS "issuer!", subject AS "subject!", email, display_name,
                     is_admin AS "is_admin!: bool", quota_bytes AS "quota_bytes!",
                     used_bytes AS "used_bytes!", pending_bytes AS "pending_bytes!",
                     change_seq AS "change_seq!", disabled AS "disabled!: bool",
                     created_at AS "created_at!", last_login_at"#,
        u.id,
        u.issuer,
        u.subject,
        u.email,
        u.display_name,
        u.is_admin,
        u.quota_bytes,
        u.now,
    )
    .fetch_one(conn)
    .await
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<User>> {
    sqlx::query_as!(
        User,
        r#"SELECT id, issuer, subject, email, display_name, is_admin AS "is_admin: bool",
                  quota_bytes, used_bytes, pending_bytes, change_seq, disabled AS "disabled: bool",
                  created_at, last_login_at
           FROM users WHERE id = ?"#,
        id
    )
    .fetch_optional(conn)
    .await
}

pub async fn get_by_subject(
    conn: &mut SqliteConnection,
    issuer: &str,
    subject: &str,
) -> Result<Option<User>> {
    sqlx::query_as!(
        User,
        r#"SELECT id, issuer, subject, email, display_name, is_admin AS "is_admin: bool",
                  quota_bytes, used_bytes, pending_bytes, change_seq, disabled AS "disabled: bool",
                  created_at, last_login_at
           FROM users WHERE issuer = ? AND subject = ?"#,
        issuer,
        subject
    )
    .fetch_optional(conn)
    .await
}

/// Keyset page of all users ordered by id (admin listing).
pub async fn list(
    conn: &mut SqliteConnection,
    after_id: Option<&str>,
    limit: i64,
) -> Result<Vec<User>> {
    sqlx::query_as!(
        User,
        r#"SELECT id, issuer, subject, email, display_name, is_admin AS "is_admin: bool",
                  quota_bytes, used_bytes, pending_bytes, change_seq, disabled AS "disabled: bool",
                  created_at, last_login_at
           FROM users WHERE ?1 IS NULL OR id > ?1 ORDER BY id LIMIT ?2"#,
        after_id,
        limit
    )
    .fetch_all(conn)
    .await
}

/// All user ids (startup recovery / fsck iteration).
pub async fn all_ids(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    sqlx::query_scalar!("SELECT id FROM users ORDER BY id")
        .fetch_all(conn)
        .await
}

pub async fn set_quota(conn: &mut SqliteConnection, id: &str, quota_bytes: i64) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE users SET quota_bytes = ? WHERE id = ?",
        quota_bytes,
        id
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub async fn set_disabled(conn: &mut SqliteConnection, id: &str, disabled: bool) -> Result<bool> {
    let r = sqlx::query!("UPDATE users SET disabled = ? WHERE id = ?", disabled, id)
        .execute(conn)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Conditional reservation (§3.5.1): adds `n` to `pending_bytes` iff
/// `used_bytes + pending_bytes + n <= quota_bytes + slack`. Returns false (no change) otherwise.
pub async fn try_reserve_pending(
    conn: &mut SqliteConnection,
    id: &str,
    n: i64,
    slack: i64,
) -> Result<bool> {
    let r = sqlx::query!(
        "UPDATE users SET pending_bytes = pending_bytes + ?1
         WHERE id = ?2 AND used_bytes + pending_bytes + ?1 <= quota_bytes + ?3",
        n,
        id,
        slack
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Refund `n` bytes of reservation. A refund larger than `pending_bytes` indicates an accounting bug; it is
/// clamped at 0 (logged as a warning) instead of failing the caller's transaction, and the next startup
/// recomputation restores the model value.
pub async fn refund_pending(conn: &mut SqliteConnection, id: &str, n: i64) -> Result<()> {
    if n == 0 {
        return Ok(());
    }
    let current = sqlx::query_scalar!("SELECT pending_bytes FROM users WHERE id = ?", id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(current) = current else {
        return Ok(());
    };
    if current < n {
        tracing::warn!(
            user = id,
            pending_bytes = current,
            refund = n,
            "refund exceeds pending_bytes (accounting drift); clamped at 0"
        );
    }
    let v = (current - n).max(0);
    sqlx::query!("UPDATE users SET pending_bytes = ? WHERE id = ?", v, id)
        .execute(conn)
        .await?;
    Ok(())
}

/// `used_bytes += delta`; returns the new value.
pub async fn adjust_used(conn: &mut SqliteConnection, id: &str, delta: i64) -> Result<i64> {
    sqlx::query_scalar!(
        r#"UPDATE users SET used_bytes = used_bytes + ? WHERE id = ? RETURNING used_bytes AS "v!""#,
        delta,
        id
    )
    .fetch_one(conn)
    .await
}

/// Increment `change_seq` and return the new value (call inside the mutating tx).
pub async fn next_change_seq(conn: &mut SqliteConnection, id: &str) -> Result<i64> {
    sqlx::query_scalar!(
        r#"UPDATE users SET change_seq = change_seq + 1 WHERE id = ? RETURNING change_seq AS "v!""#,
        id
    )
    .fetch_one(conn)
    .await
}

/// Model value of `pending_bytes` (§3.7) excluding in-flight PUT reservations:
/// Σ size of charged `direct` leases + Σ `reserved_bytes` of receiving/processing sessions.
pub async fn compute_pending(conn: &mut SqliteConnection, id: &str) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT
             (SELECT COALESCE(SUM(size), 0) FROM block_leases
               WHERE user_id = ?1 AND charged = 1 AND holder = 'direct')
           + (SELECT COALESCE(SUM(reserved_bytes), 0) FROM upload_sessions
               WHERE user_id = ?1 AND status IN ('receiving', 'processing')) AS "v!: i64""#,
        id
    )
    .fetch_one(conn)
    .await
}

/// Set `pending_bytes` to the model value plus `in_flight` (0 at startup/fsck). Returns it.
pub async fn recompute_pending(
    conn: &mut SqliteConnection,
    id: &str,
    in_flight: i64,
) -> Result<i64> {
    let v = compute_pending(&mut *conn, id).await? + in_flight;
    sqlx::query!("UPDATE users SET pending_bytes = ? WHERE id = ?", v, id)
        .execute(conn)
        .await?;
    Ok(v)
}

/// Recompute `pending_bytes` (reservation term = 0) for every user. Returns rows updated.
pub async fn recompute_pending_all(conn: &mut SqliteConnection) -> Result<u64> {
    let r = sqlx::query!(
        "UPDATE users SET pending_bytes =
             (SELECT COALESCE(SUM(l.size), 0) FROM block_leases l
               WHERE l.user_id = users.id AND l.charged = 1 AND l.holder = 'direct')
           + (SELECT COALESCE(SUM(s.reserved_bytes), 0) FROM upload_sessions s
               WHERE s.user_id = users.id AND s.status IN ('receiving', 'processing'))"
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// Model value of `used_bytes` (§3.11): Σ current-revision sizes of owned files, incl. trashed.
pub async fn compute_used(conn: &mut SqliteConnection, id: &str) -> Result<i64> {
    sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(r.size), 0) AS "v!: i64"
           FROM nodes n JOIN revisions r ON r.id = n.current_revision_id
           WHERE n.owner_id = ? AND n.kind = 'file'"#,
        id
    )
    .fetch_one(conn)
    .await
}

/// Set `used_bytes` to the model value; returns it.
pub async fn recompute_used(conn: &mut SqliteConnection, id: &str) -> Result<i64> {
    let v = compute_used(&mut *conn, id).await?;
    sqlx::query!("UPDATE users SET used_bytes = ? WHERE id = ?", v, id)
        .execute(conn)
        .await?;
    Ok(v)
}

/// Recompute `used_bytes` for every user. Returns rows updated.
pub async fn recompute_used_all(conn: &mut SqliteConnection) -> Result<u64> {
    let r = sqlx::query!(
        "UPDATE users SET used_bytes =
             (SELECT COALESCE(SUM(r.size), 0) FROM nodes n
               JOIN revisions r ON r.id = n.current_revision_id
              WHERE n.owner_id = users.id AND n.kind = 'file')"
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected())
}

/// Number of nodes (live and trashed, root included) the user owns (`users.node_count`, trigger-maintained).
pub async fn node_count(conn: &mut SqliteConnection, id: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar!("SELECT node_count FROM users WHERE id = ?", id)
            .fetch_optional(conn)
            .await?
            .unwrap_or(0),
    )
}

/// Σ `pending_bytes` of all users (metrics).
pub async fn total_pending(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar!(r#"SELECT COALESCE(SUM(pending_bytes), 0) AS "v!: i64" FROM users"#)
        .fetch_one(conn)
        .await
}
