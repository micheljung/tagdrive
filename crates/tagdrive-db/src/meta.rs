//! `schema_meta` key/value rows (`name_key_version`, `chunker`).

use sqlx::SqliteConnection;

use crate::Result;

pub const NAME_KEY_VERSION: &str = "name_key_version";
pub const CHUNKER: &str = "chunker";

pub async fn get(conn: &mut SqliteConnection, key: &str) -> Result<Option<String>> {
    sqlx::query_scalar!("SELECT value FROM schema_meta WHERE key = ?", key)
        .fetch_optional(conn)
        .await
}

/// Insert or overwrite.
pub async fn set(conn: &mut SqliteConnection, key: &str, value: &str) -> Result<()> {
    sqlx::query!(
        "INSERT INTO schema_meta (key, value) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        key,
        value
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Insert only if absent. Returns true if inserted.
pub async fn set_if_absent(conn: &mut SqliteConnection, key: &str, value: &str) -> Result<bool> {
    let r = sqlx::query!(
        "INSERT INTO schema_meta (key, value) VALUES (?, ?) ON CONFLICT DO NOTHING",
        key,
        value
    )
    .execute(conn)
    .await?;
    Ok(r.rows_affected() == 1)
}
