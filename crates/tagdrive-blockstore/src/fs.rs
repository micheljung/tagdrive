//! Filesystem block store and data-directory lock.
//!
//! Layout under the data directory:
//! ```text
//! LOCK                     flock'ed by the running process (DataDirLock)
//! blocks/.tmp/<uuid>       staged bodies (cleared at startup)
//! blocks/.prefixes-v1      marker: all 256 + 65 536 prefix directories exist and are durable
//! blocks/ab/cd/<hex>       promoted blocks, hex = 64-char lowercase BLAKE3
//! ```
//!
//! All prefix directories are created (and their entries fsynced) once when the store is opened, so promote does
//! the same work for every hash: no per-request "first block under this prefix" branch whose extra fsyncs would
//! be a timing oracle on other users' blocks (security review M1).

use std::fs::File as StdFile;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tagdrive_core::{BlockHash, Hasher};
use tokio::fs::{self, File};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::{BlockStore, Error, Result};

/// Read buffer used while staging.
const STAGE_BUF: usize = 64 * 1024;

/// Marker file written after every prefix directory was created and made durable.
pub const PREFIX_MARKER: &str = ".prefixes-v1";

/// Threads creating prefix directories on first open.
const PREFIX_THREADS: usize = 16;

/// A fully written, fsynced temporary block with its computed hash and length.
/// Dropping it (without a successful promote) deletes the temporary file.
#[derive(Debug)]
pub struct Staged {
    tmp: TmpFile,
    hash: BlockHash,
    len: u64,
}

impl Staged {
    pub fn hash(&self) -> &BlockHash {
        &self.hash
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Deletes the file on drop unless disarmed.
#[derive(Debug)]
struct TmpFile(Option<PathBuf>);

impl TmpFile {
    fn path(&self) -> &Path {
        self.0.as_deref().expect("tmp file already consumed")
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TmpFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Block store on a local filesystem. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FsBlockStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    blocks: PathBuf,
    tmp: PathBuf,
}

impl FsBlockStore {
    /// Open (creating if needed) the store under `data_dir/blocks`, make sure every prefix directory exists and
    /// is durable (fast path: [`PREFIX_MARKER`]) and clear stale tmp files.
    pub async fn new(data_dir: impl AsRef<Path>) -> Result<Self> {
        let blocks = data_dir.as_ref().join("blocks");
        let tmp = blocks.join(".tmp");
        fs::create_dir_all(&tmp).await?;
        let dir = blocks.clone();
        blocking(move || ensure_prefix_dirs(&dir).map_err(Error::from)).await?;
        let store = Self {
            inner: Arc::new(Inner { blocks, tmp }),
        };
        store.clear_tmp().await?;
        Ok(store)
    }

    /// Remove all staged leftovers in `blocks/.tmp`; returns how many were removed.
    /// Only safe while no stage is in flight (startup).
    pub async fn clear_tmp(&self) -> Result<usize> {
        let mut removed = 0;
        let mut dir = fs::read_dir(&self.inner.tmp).await?;
        while let Some(entry) = dir.next_entry().await? {
            let path = entry.path();
            let res = if entry.file_type().await?.is_dir() {
                fs::remove_dir_all(&path).await
            } else {
                fs::remove_file(&path).await
            };
            match res {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(removed)
    }

    /// `blocks/` directory.
    pub fn blocks_dir(&self) -> &Path {
        &self.inner.blocks
    }

    /// `blocks/.tmp/` directory.
    pub fn tmp_dir(&self) -> &Path {
        &self.inner.tmp
    }

    /// Final path of a block: `blocks/ab/cd/<hex>`.
    pub fn block_path(&self, hash: &BlockHash) -> PathBuf {
        let hex = hash.to_hex();
        self.inner
            .blocks
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(&hex)
    }
}

impl Inner {
    /// Blocking part of promote: rename-if-absent, fsync the target directory (both branches). The prefix
    /// directories already exist durably ([`ensure_prefix_dirs`]).
    fn promote_blocking(&self, mut staged: Staged) -> Result<()> {
        let hex = staged.hash.to_hex();
        let d2 = self.blocks.join(&hex[0..2]).join(&hex[2..4]);
        let target = d2.join(&hex);
        match std::fs::symlink_metadata(&target) {
            Ok(_) => drop(staged), // already present: discard tmp
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::rename(staged.tmp.path(), &target)?;
                staged.tmp.disarm();
            }
            Err(e) => return Err(e.into()),
        }
        fsync_dir(&d2)?;
        Ok(())
    }
}

/// Creates the missing `ab/` and `ab/cd/` directories under `blocks` and makes their entries durable (fsync of
/// every `ab/` and of `blocks/`), then writes and fsyncs [`PREFIX_MARKER`]. A no-op if the marker exists.
fn ensure_prefix_dirs(blocks: &Path) -> io::Result<()> {
    let marker = blocks.join(PREFIX_MARKER);
    if marker.is_file() {
        return Ok(());
    }
    let per_thread = 256 / PREFIX_THREADS;
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..PREFIX_THREADS)
            .map(|t| {
                s.spawn(move || -> io::Result<()> {
                    for a in t * per_thread..(t + 1) * per_thread {
                        let d1 = blocks.join(format!("{a:02x}"));
                        create_dir_if_missing(&d1)?;
                        for b in 0..256 {
                            create_dir_if_missing(&d1.join(format!("{b:02x}")))?;
                        }
                        fsync_dir(&d1)?;
                    }
                    Ok(())
                })
            })
            .collect();
        workers.into_iter().try_for_each(|w| {
            w.join()
                .map_err(|_| io::Error::other("prefix worker panicked"))?
        })
    })?;
    fsync_dir(blocks)?;
    let f = StdFile::create(&marker)?;
    f.sync_all()?;
    fsync_dir(blocks)
}

fn create_dir_if_missing(dir: &Path) -> io::Result<()> {
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

fn fsync_dir(dir: &Path) -> io::Result<()> {
    StdFile::open(dir)?.sync_all()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::Io(io::Error::other(e)))?
}

impl BlockStore for FsBlockStore {
    type Reader = File;

    async fn stage<R>(&self, mut body: R, max_len: u64) -> Result<Staged>
    where
        R: AsyncRead + Unpin + Send,
    {
        let path = self.inner.tmp.join(uuid::Uuid::now_v7().to_string());
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await?;
        let tmp = TmpFile(Some(path));
        let mut hasher = Hasher::new();
        let mut buf = vec![0u8; STAGE_BUF];
        let mut len: u64 = 0;
        loop {
            let n = body.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            len += n as u64;
            if len > max_len {
                return Err(Error::TooLarge { max: max_len });
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        Ok(Staged {
            tmp,
            hash: hasher.finalize(),
            len,
        })
    }

    async fn promote(&self, staged: Staged, expect: &BlockHash) -> Result<()> {
        if staged.hash != *expect {
            return Err(Error::HashMismatch {
                expected: *expect,
                actual: staged.hash,
            });
        }
        let inner = self.inner.clone();
        blocking(move || inner.promote_blocking(staged)).await
    }

    async fn has(&self, hash: &BlockHash) -> Result<bool> {
        Ok(fs::try_exists(self.block_path(hash)).await?)
    }

    async fn open(&self, hash: &BlockHash) -> Result<File> {
        match File::open(self.block_path(hash)).await {
            Ok(f) => Ok(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Error::NotFound(*hash)),
            Err(e) => Err(e.into()),
        }
    }

    async fn delete(&self, hash: &BlockHash) -> Result<()> {
        match fs::remove_file(self.block_path(hash)).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Exclusive `flock` on `data_dir/LOCK`, held for the lifetime of the value. Guarantees a single
/// server process per data directory.
#[derive(Debug)]
pub struct DataDirLock {
    _file: StdFile,
    path: PathBuf,
}

impl DataDirLock {
    /// Take the lock without blocking; [`Error::Locked`] if another holder exists.
    pub fn acquire(data_dir: impl AsRef<Path>) -> Result<Self> {
        let data_dir = data_dir.as_ref();
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("LOCK");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file, path }),
            Err(std::fs::TryLockError::WouldBlock) => Err(Error::Locked(path)),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::HashLocks;

    async fn store() -> (tempfile::TempDir, FsBlockStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlockStore::new(dir.path()).await.unwrap();
        (dir, store)
    }

    fn tmp_count(store: &FsBlockStore) -> usize {
        std::fs::read_dir(store.tmp_dir()).unwrap().count()
    }

    async fn read_block(store: &FsBlockStore, h: &BlockHash) -> Vec<u8> {
        let mut out = Vec::new();
        store
            .open(h)
            .await
            .unwrap()
            .read_to_end(&mut out)
            .await
            .unwrap();
        out
    }

    #[tokio::test]
    async fn stage_verifies_hash() {
        let (_dir, store) = store().await;
        let data = vec![7u8; 200_000];
        let staged = store.stage(&data[..], 1 << 20).await.unwrap();
        assert_eq!(*staged.hash(), BlockHash::of(&data));
        assert_eq!(staged.len(), data.len() as u64);
        assert_eq!(tmp_count(&store), 1);

        let wrong = BlockHash::of(b"other");
        match store.promote(staged, &wrong).await {
            Err(Error::HashMismatch { expected, actual }) => {
                assert_eq!(expected, wrong);
                assert_eq!(actual, BlockHash::of(&data));
            }
            other => panic!("expected hash mismatch, got {other:?}"),
        }
        assert_eq!(tmp_count(&store), 0, "mismatch must remove tmp");
        assert!(!store.has(&BlockHash::of(&data)).await.unwrap());
        assert!(!store.has(&wrong).await.unwrap());

        // Body longer than max_len is rejected and leaves nothing behind.
        match store.stage(&data[..], 199_999).await {
            Err(Error::TooLarge { max }) => assert_eq!(max, 199_999),
            other => panic!("expected too large, got {other:?}"),
        }
        assert_eq!(tmp_count(&store), 0);
        // Exactly max_len is fine.
        let staged = store.stage(&data[..], 200_000).await.unwrap();
        store.promote(staged, &BlockHash::of(&data)).await.unwrap();
        assert_eq!(read_block(&store, &BlockHash::of(&data)).await, data);
    }

    #[tokio::test]
    async fn promote_existing_discards() {
        let (_dir, store) = store().await;
        let data = b"same content".to_vec();
        let h = BlockHash::of(&data);
        let first = store.stage(&data[..], 1024).await.unwrap();
        store.promote(first, &h).await.unwrap();
        let mtime = std::fs::metadata(store.block_path(&h))
            .unwrap()
            .modified()
            .unwrap();

        let second = store.stage(&data[..], 1024).await.unwrap();
        assert_eq!(tmp_count(&store), 1);
        store.promote(second, &h).await.unwrap();
        assert_eq!(tmp_count(&store), 0, "duplicate tmp must be discarded");
        let after = std::fs::metadata(store.block_path(&h))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(mtime, after, "existing block must not be replaced");
        assert_eq!(read_block(&store, &h).await, data);
        let parent = store.block_path(&h).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn prefix_dirs_precreated_at_open() {
        let (dir, store) = store().await;
        let blocks = store.blocks_dir();
        assert!(blocks.join(PREFIX_MARKER).is_file());
        let top: Vec<_> = std::fs::read_dir(blocks)
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_dir() && e.file_name() != ".tmp")
            .collect();
        assert_eq!(top.len(), 256);
        for d1 in &top {
            assert_eq!(std::fs::read_dir(d1.path()).unwrap().count(), 256);
        }
        // Promote into an existing (empty) prefix needs no directory creation.
        let data = b"fresh prefix".to_vec();
        let h = BlockHash::of(&data);
        let staged = store.stage(&data[..], 1024).await.unwrap();
        store.promote(staged, &h).await.unwrap();
        assert_eq!(std::fs::read(store.block_path(&h)).unwrap(), data);

        // A missing directory is re-created on the next open unless the marker says all exist.
        let hex = h.to_hex();
        let other = blocks
            .join(if &hex[0..2] == "00" { "01" } else { "00" })
            .join("00");
        std::fs::remove_dir(&other).unwrap();
        std::fs::remove_file(blocks.join(PREFIX_MARKER)).unwrap();
        let reopened = FsBlockStore::new(dir.path()).await.unwrap();
        assert!(other.is_dir());
        assert!(reopened.blocks_dir().join(PREFIX_MARKER).is_file());
        assert!(reopened.has(&h).await.unwrap());
    }

    #[tokio::test]
    async fn tmp_cleanup_on_drop() {
        let (dir, store) = store().await;
        let staged = store.stage(&b"abandoned"[..], 1024).await.unwrap();
        assert_eq!(tmp_count(&store), 1);
        drop(staged);
        assert_eq!(tmp_count(&store), 0);

        // Leftovers from a crash are cleared when the store is opened.
        std::fs::write(store.tmp_dir().join("stale"), b"x").unwrap();
        std::fs::create_dir(store.tmp_dir().join("stale-dir")).unwrap();
        let reopened = FsBlockStore::new(dir.path()).await.unwrap();
        assert_eq!(tmp_count(&reopened), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_same_hash() {
        let (_dir, store) = store().await;
        let locks = Arc::new(HashLocks::new());
        let data: Arc<Vec<u8>> = Arc::new((0..300_000u32).map(|i| (i % 251) as u8).collect());
        let h = BlockHash::of(&data);
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let (store, locks, data) = (store.clone(), locks.clone(), data.clone());
                tokio::spawn(async move {
                    let staged = store.stage(&data[..], 1 << 20).await?;
                    let _guard = locks.lock(&h).await;
                    store.promote(staged, &h).await
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        assert_eq!(tmp_count(&store), 0);
        assert_eq!(read_block(&store, &h).await, *data);
        let parent = store.block_path(&h).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn open_missing_and_delete() {
        let (_dir, store) = store().await;
        let h = BlockHash::of(b"gone");
        assert!(matches!(store.open(&h).await, Err(Error::NotFound(x)) if x == h));
        store.delete(&h).await.unwrap();
        let staged = store.stage(&b"gone"[..], 16).await.unwrap();
        store.promote(staged, &h).await.unwrap();
        assert!(store.has(&h).await.unwrap());
        store.delete(&h).await.unwrap();
        assert!(!store.has(&h).await.unwrap());
        // Empty bodies are valid blocks at this layer.
        let empty = store.stage(&b""[..], 0).await.unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn second_data_dir_lock_fails() {
        let dir = tempfile::tempdir().unwrap();
        let first = DataDirLock::acquire(dir.path()).unwrap();
        assert_eq!(first.path(), dir.path().join("LOCK"));
        match DataDirLock::acquire(dir.path()) {
            Err(Error::Locked(p)) => assert_eq!(p, dir.path().join("LOCK")),
            other => panic!("expected Locked, got {other:?}"),
        }
        drop(first);
        DataDirLock::acquire(dir.path()).expect("lock is released on drop");
    }
}
