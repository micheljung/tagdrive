//! Filesystem block store and data-directory lock.
//!
//! Layout under the data directory:
//! ```text
//! LOCK                     flock'ed by the running process (DataDirLock)
//! blocks/.tmp/<uuid>       staged bodies (cleared at startup)
//! blocks/ab/cd/<hex>       promoted blocks, hex = 64-char lowercase BLAKE3
//! ```

use std::collections::HashSet;
use std::fs::File as StdFile;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tagdrive_core::{BlockHash, Hasher};
use tokio::fs::{self, File};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::{BlockStore, Error, Result};

/// Read buffer used while staging.
const STAGE_BUF: usize = 64 * 1024;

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
    /// Two-byte prefixes whose `ab/` and `ab/cd/` directories this process has made durable.
    durable_prefixes: Mutex<HashSet<[u8; 2]>>,
}

impl FsBlockStore {
    /// Open (creating if needed) the store under `data_dir/blocks` and clear stale tmp files.
    pub async fn new(data_dir: impl AsRef<Path>) -> Result<Self> {
        let blocks = data_dir.as_ref().join("blocks");
        let tmp = blocks.join(".tmp");
        fs::create_dir_all(&tmp).await?;
        let store = Self {
            inner: Arc::new(Inner {
                blocks,
                tmp,
                durable_prefixes: Mutex::new(HashSet::new()),
            }),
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
    /// Blocking part of promote: ensure durable prefix dirs, rename-if-absent, fsync target dir.
    fn promote_blocking(&self, mut staged: Staged) -> Result<()> {
        let hex = staged.hash.to_hex();
        let d1 = self.blocks.join(&hex[0..2]);
        let d2 = d1.join(&hex[2..4]);
        let bytes = staged.hash.as_bytes();
        let prefix = [bytes[0], bytes[1]];

        let known = self
            .durable_prefixes
            .lock()
            .expect("prefix set poisoned")
            .contains(&prefix);
        if !known {
            create_dir_if_missing(&d1)?;
            create_dir_if_missing(&d2)?;
            // Make `cd` durable inside `ab`, and `ab` inside `blocks`. Done once per prefix per
            // process even if another process run created them, so a crash cannot lose them.
            fsync_dir(&d1)?;
            fsync_dir(&self.blocks)?;
            self.durable_prefixes
                .lock()
                .expect("prefix set poisoned")
                .insert(prefix);
        }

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
    async fn promote_fsyncs_new_dirs() {
        let (_dir, store) = store().await;
        let data = b"fresh prefix".to_vec();
        let h = BlockHash::of(&data);
        let hex = h.to_hex();
        let d1 = store.blocks_dir().join(&hex[0..2]);
        let d2 = d1.join(&hex[2..4]);
        assert!(!d1.exists());

        let staged = store.stage(&data[..], 1024).await.unwrap();
        store.promote(staged, &h).await.unwrap();
        assert!(d1.is_dir() && d2.is_dir());
        assert_eq!(store.block_path(&h), d2.join(&hex));
        assert_eq!(std::fs::read(d2.join(&hex)).unwrap(), data);
        assert!(store.has(&h).await.unwrap());
        let prefix = [h.as_bytes()[0], h.as_bytes()[1]];
        assert!(store
            .inner
            .durable_prefixes
            .lock()
            .unwrap()
            .contains(&prefix));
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
