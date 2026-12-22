//! `tagdrive-blockstore` — content-addressed block store (`blocks/ab/cd/<hex>`).
//!
//! Write path: [`BlockStore::stage`] streams a body to `blocks/.tmp/` while hashing (no lock
//! held), then the caller takes [`HashLocks`] for the hash and calls [`BlockStore::promote`].

use std::future::Future;

use tagdrive_core::BlockHash;
use tokio::io::AsyncRead;

pub mod fs;
pub mod locks;

pub use fs::{DataDirLock, FsBlockStore, Staged};
pub use locks::HashLocks;

/// Block store errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("block body exceeds {max} bytes")]
    TooLarge { max: u64 },
    #[error("hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        expected: BlockHash,
        actual: BlockHash,
    },
    #[error("block {0} not found")]
    NotFound(BlockHash),
    #[error("data directory {0} is locked by another process")]
    Locked(std::path::PathBuf),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Content-addressed block storage. Used generically (not object-safe).
pub trait BlockStore: Send + Sync {
    /// Reader returned by [`BlockStore::open`].
    type Reader: AsyncRead + Unpin + Send + 'static;

    /// Stream `body` to a temporary file while hashing; fsyncs the file. Fails with
    /// [`Error::TooLarge`] if the body is longer than `max_len`. No lock is needed.
    fn stage<R>(&self, body: R, max_len: u64) -> impl Future<Output = Result<Staged>> + Send
    where
        R: AsyncRead + Unpin + Send;

    /// Move a staged block to its final location if absent, else discard it; fsyncs the target
    /// directory in both cases (prefix directories are pre-created durably when the store opens).
    /// Fails with [`Error::HashMismatch`] if the staged content does not hash to `expect`.
    /// The caller must hold `HashLocks[expect]`.
    fn promote(
        &self,
        staged: Staged,
        expect: &BlockHash,
    ) -> impl Future<Output = Result<()>> + Send;

    fn has(&self, hash: &BlockHash) -> impl Future<Output = Result<bool>> + Send;

    /// Open a block for reading; [`Error::NotFound`] if absent.
    fn open(&self, hash: &BlockHash) -> impl Future<Output = Result<Self::Reader>> + Send;

    /// Remove a block (no-op if absent). The caller must hold `HashLocks[hash]`.
    fn delete(&self, hash: &BlockHash) -> impl Future<Output = Result<()>> + Send;
}
