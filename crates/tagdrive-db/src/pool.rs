//! Connection pools: one writer connection (`BEGIN IMMEDIATE`) plus a small reader pool.

use std::path::Path;
use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Sqlite, Transaction};

use crate::Result;

/// Embedded migrations (`crates/tagdrive-db/migrations`).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// A write transaction that was opened with `BEGIN IMMEDIATE` on the writer connection.
pub type WriteTx = Transaction<'static, Sqlite>;
/// A pooled read-only connection.
pub type ReadConn = PoolConnection<Sqlite>;

/// Pool sizing knobs.
#[derive(Debug, Clone)]
pub struct DbOptions {
    /// Reader pool size (plan: 4).
    pub readers: u32,
    /// How long `begin_write`/`read` wait for a free connection.
    pub acquire_timeout: Duration,
}

impl Default for DbOptions {
    fn default() -> Self {
        Self {
            readers: 4,
            acquire_timeout: Duration::from_secs(30),
        }
    }
}

/// Database handle: a single-connection writer pool and a reader pool.
#[derive(Debug, Clone)]
pub struct Db {
    pub writer: SqlitePool,
    pub readers: SqlitePool,
}

/// Connect options carrying the §3.3 PRAGMAs (applied on every new connection).
pub fn connect_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000))
        .pragma("cache_size", "-2048")
        .pragma("mmap_size", "0")
        .pragma("temp_store", "FILE")
}

impl Db {
    /// Open (creating if missing) the database at `path`, run embedded migrations on the writer,
    /// then open the reader pool.
    pub async fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, DbOptions::default()).await
    }

    /// As [`Db::open`] with explicit pool options.
    pub async fn open_with(path: &Path, opts: DbOptions) -> Result<Self> {
        let base = connect_options(path);
        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .acquire_timeout(opts.acquire_timeout)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(base.clone().create_if_missing(true))
            .await?;
        MIGRATOR.run(&writer).await?;
        let readers = SqlitePoolOptions::new()
            .max_connections(opts.readers.max(1))
            .acquire_timeout(opts.acquire_timeout)
            .connect_with(base.pragma("query_only", "ON"))
            .await?;
        Ok(Self { writer, readers })
    }

    /// Begin a write transaction with `BEGIN IMMEDIATE` on the single writer connection.
    pub async fn begin_write(&self) -> Result<WriteTx> {
        self.writer.begin_with("BEGIN IMMEDIATE").await
    }

    /// Acquire a reader connection (`query_only=ON`).
    pub async fn read(&self) -> Result<ReadConn> {
        self.readers.acquire().await
    }

    /// Close both pools (waits for connections to be returned).
    pub async fn close(&self) {
        self.readers.close().await;
        self.writer.close().await;
    }
}
