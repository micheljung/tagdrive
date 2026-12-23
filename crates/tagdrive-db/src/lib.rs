//! `tagdrive-db` — the only crate that issues SQL (plan §3.2).
//!
//! Repository functions take `&mut SqliteConnection` so services can compose them inside one
//! transaction (`Db::begin_write` issues `BEGIN IMMEDIATE` on the single writer connection).
//! Rows use raw types: `String` ids (UUIDv7 text), `Vec<u8>`/`&[u8]` 32-byte hashes, `i64` unix ms.

pub mod admin;
pub mod blocks;
pub mod changes;
pub mod gc;
pub mod idempotency;
pub mod labels;
pub mod leases;
pub mod meta;
pub mod nodes;
pub mod oidc;
pub mod pool;
pub mod revisions;
pub mod search;
pub mod sessions;
pub mod tokens;
pub mod uploads;
pub mod users;

pub use pool::{Db, DbOptions, ReadConn, WriteTx};
/// Error type of all repository functions (re-exported so callers need no direct `sqlx` dependency).
pub use sqlx::Error;
pub use sqlx::SqliteConnection;

/// Result type of all repository functions.
pub type Result<T, E = sqlx::Error> = std::result::Result<T, E>;

/// True if `err` is a UNIQUE / PRIMARY KEY constraint violation (e.g. sibling `name_key` clash).
pub fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(e) if e.is_unique_violation())
}

/// True if `err` is a FOREIGN KEY constraint violation (e.g. deleting a non-empty folder).
/// An `ON DELETE RESTRICT` action is reported by SQLite as `SQLITE_CONSTRAINT_TRIGGER` (1811)
/// rather than `SQLITE_CONSTRAINT_FOREIGNKEY`, so the message is checked as well.
pub fn is_foreign_key_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(e)
        if e.is_foreign_key_violation() || e.message().contains("FOREIGN KEY constraint failed"))
}
