//! Instance-wide aggregates for the admin overview. These deliberately span all owners; callers decide what an
//! admin may see of another user's rows.

use sqlx::SqliteConnection;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Totals {
    pub users: i64,
    pub users_new: i64,
    pub files_new: i64,
    pub trashed_files: i64,
    pub trashed_bytes: i64,
    pub version_bytes: i64,
    pub block_bytes: i64,
}

/// `*_new` count rows created at or after `since`.
pub async fn totals(conn: &mut SqliteConnection, since: i64) -> Result<Totals> {
    sqlx::query_as!(
        Totals,
        r#"SELECT
             (SELECT COUNT(*) FROM users) AS "users!: i64",
             (SELECT COUNT(*) FROM users WHERE created_at >= ?1) AS "users_new!: i64",
             (SELECT COUNT(*) FROM nodes WHERE kind = 'file' AND trashed_at IS NULL AND created_at >= ?1)
               AS "files_new!: i64",
             (SELECT COUNT(*) FROM nodes WHERE kind = 'file' AND trashed_at IS NOT NULL) AS "trashed_files!: i64",
             (SELECT COALESCE(SUM(size), 0) FROM nodes WHERE kind = 'file' AND trashed_at IS NOT NULL)
               AS "trashed_bytes!: i64",
             (SELECT COALESCE(SUM(size), 0) FROM revisions WHERE superseded_at IS NOT NULL)
               AS "version_bytes!: i64",
             (SELECT COALESCE(SUM(size), 0) FROM blocks) AS "block_bytes!: i64""#,
        since
    )
    .fetch_one(conn)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionUsage {
    /// Lowercase, without the dot; empty when the name has none.
    pub extension: String,
    pub files: i64,
    pub bytes: i64,
}

/// Live (not trashed) files grouped by name extension.
pub async fn usage_by_extension(conn: &mut SqliteConnection) -> Result<Vec<ExtensionUsage>> {
    // `rtrim(x, <all non-dot chars of x>)` strips the trailing extension, leaving the prefix up to the last dot.
    sqlx::query_as!(
        ExtensionUsage,
        r#"SELECT CASE WHEN length(rtrim(name_key, replace(name_key, '.', ''))) > 1
                    THEN substr(name_key, length(rtrim(name_key, replace(name_key, '.', ''))) + 1)
                    ELSE '' END AS "extension!: String",
                  COUNT(*) AS "files!: i64",
                  COALESCE(SUM(size), 0) AS "bytes!: i64"
           FROM nodes WHERE kind = 'file' AND trashed_at IS NULL
           GROUP BY 1"#
    )
    .fetch_all(conn)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeFile {
    pub id: String,
    pub owner_id: String,
    pub owner_email: Option<String>,
    pub owner_name: Option<String>,
    pub name: String,
    pub name_key: String,
    pub size: i64,
}

pub async fn largest_files(conn: &mut SqliteConnection, limit: i64) -> Result<Vec<LargeFile>> {
    sqlx::query_as!(
        LargeFile,
        r#"SELECT n.id AS "id!", n.owner_id AS "owner_id!", u.email AS owner_email,
                  u.display_name AS owner_name, n.name AS "name!", n.name_key AS "name_key!", n.size AS "size!"
           FROM nodes n JOIN users u ON u.id = n.owner_id
           WHERE n.kind = 'file' AND n.trashed_at IS NULL
           ORDER BY n.size DESC, n.id LIMIT ?"#,
        limit
    )
    .fetch_all(conn)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub user_id: String,
    pub user_email: Option<String>,
    pub user_name: Option<String>,
    /// A change-feed kind, or `login`.
    pub kind: String,
    /// Node or label name from the event snapshot.
    pub subject: Option<String>,
    pub at: i64,
}

/// Newest change events of all users, merged with each user's latest sign-in.
pub async fn recent_activity(conn: &mut SqliteConnection, limit: i64) -> Result<Vec<Activity>> {
    sqlx::query_as!(
        Activity,
        r#"SELECT a.user_id AS "user_id!: String", u.email AS user_email, u.display_name AS user_name,
                  a.kind AS "kind!: String", a.subject AS "subject: String", a.at AS "at!: i64"
           FROM (
             SELECT * FROM (
               SELECT user_id, kind, created_at AS at,
                      COALESCE(json_extract(payload, '$.node.name'), json_extract(payload, '$.label.name'))
                        AS subject
               FROM changes
               -- Creating a user's root folder is not something the user did.
               WHERE kind != 'node.created' OR json_extract(payload, '$.node.parent_id') IS NOT NULL
               ORDER BY created_at DESC LIMIT ?1)
             UNION ALL
             SELECT * FROM (
               SELECT id AS user_id, 'login' AS kind, last_login_at AS at, NULL AS subject
               FROM users WHERE last_login_at IS NOT NULL ORDER BY last_login_at DESC LIMIT ?1)
           ) a JOIN users u ON u.id = a.user_id
           ORDER BY a.at DESC LIMIT ?1"#,
        limit
    )
    .fetch_all(conn)
    .await
}
