//! `changes`: per-user change feed (§3.9).

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub user_id: String,
    pub seq: i64,
    pub kind: String,
    pub node_id: Option<String>,
    pub label_id: Option<String>,
    pub origin: Option<String>,
    /// JSON text (snapshot payload).
    pub payload: String,
    pub created_at: i64,
}

/// Input for [`append`].
#[derive(Debug, Clone, Copy)]
pub struct NewChange<'a> {
    pub user_id: &'a str,
    pub kind: &'a str,
    pub node_id: Option<&'a str>,
    pub label_id: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub payload: &'a str,
    pub now: i64,
}

/// Allocate the next per-user seq (`users.change_seq + 1`) and insert the event. Must run inside
/// the mutating tx. Returns the seq.
pub async fn append(conn: &mut SqliteConnection, c: &NewChange<'_>) -> Result<i64> {
    let seq = crate::users::next_change_seq(&mut *conn, c.user_id).await?;
    sqlx::query!(
        "INSERT INTO changes (user_id, seq, kind, node_id, label_id, origin, payload, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        c.user_id,
        seq,
        c.kind,
        c.node_id,
        c.label_id,
        c.origin,
        c.payload,
        c.now
    )
    .execute(conn)
    .await?;
    Ok(seq)
}

/// Events with `seq > after_seq`, ascending.
pub async fn list_since(
    conn: &mut SqliteConnection,
    user_id: &str,
    after_seq: i64,
    limit: i64,
) -> Result<Vec<Change>> {
    sqlx::query_as!(
        Change,
        "SELECT user_id, seq, kind, node_id, label_id, origin, payload, created_at
         FROM changes WHERE user_id = ? AND seq > ? ORDER BY seq LIMIT ?",
        user_id,
        after_seq,
        limit
    )
    .fetch_all(conn)
    .await
}

/// Oldest retained seq of a user (None if no events retained). A cursor `s` is expired iff
/// `s < oldest - 1` (or, with no retained events, `s < users.change_seq`).
pub async fn oldest_seq(conn: &mut SqliteConnection, user_id: &str) -> Result<Option<i64>> {
    sqlx::query_scalar!(
        r#"SELECT MIN(seq) AS "v: i64" FROM changes WHERE user_id = ?"#,
        user_id
    )
    .fetch_one(conn)
    .await
}

/// Retention: delete events created before `cutoff`. Returns rows deleted.
pub async fn delete_before(conn: &mut SqliteConnection, cutoff: i64) -> Result<u64> {
    let r = sqlx::query!("DELETE FROM changes WHERE created_at < ?", cutoff)
        .execute(conn)
        .await?;
    Ok(r.rows_affected())
}
