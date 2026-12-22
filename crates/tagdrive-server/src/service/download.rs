//! File content downloads (plan §3.8): the current revision is resolved once at request start (snapshot); its
//! manifest is then read in pages of `download.manifest_page_rows` rows, each block streamed with a 64 KiB buffer.
//!
//! The snapshot stays readable while it is current or superseded for less than `gc.grace`. Once reaped, a missing
//! manifest page or block **aborts** the stream (an `Err` item, which makes hyper drop the connection); bytes are
//! never substituted.

use std::io;

use bytes::{Bytes, BytesMut};
use futures_util::Stream;
use tagdrive_blockstore::BlockStore as _;
use tagdrive_core::{BlockHash, NodeId, UserId};
use tagdrive_db::nodes::KIND_FILE;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use super::storage::StorageService;
use super::{authz, ServiceError, ServiceResult};

/// Streaming read buffer.
const READ_BUF: usize = 64 * 1024;

/// What a download serves.
#[derive(Debug, Clone)]
pub struct ContentSnapshot {
    pub revision_id: String,
    pub size: u64,
    pub name: String,
}

fn abort(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

impl StorageService {
    /// Resolves the file's current revision (snapshot) for `GET /files/{id}/content`.
    pub async fn content_snapshot(
        &self,
        user: UserId,
        node_id: NodeId,
    ) -> ServiceResult<ContentSnapshot> {
        let mut conn = self.db().read().await?;
        let node = authz::node(&mut conn, &user.to_string(), node_id).await?;
        if node.kind != KIND_FILE {
            return Err(ServiceError::NotAFile);
        }
        let revision_id = node
            .current_revision_id
            .ok_or_else(|| ServiceError::Internal("file without revision".into()))?;
        let rev = tagdrive_db::revisions::get(&mut conn, &revision_id)
            .await?
            .ok_or_else(|| ServiceError::Internal("current revision missing".into()))?;
        Ok(ContentSnapshot {
            revision_id,
            size: u64::try_from(rev.size).unwrap_or(0),
            name: node.name,
        })
    }

    /// Streams bytes `[start, end)` of revision `revision_id`. A producer task reads manifest pages and blocks
    /// (bounded channel of 2 × 64 KiB); any inconsistency yields one `Err` item and ends the stream.
    pub fn stream_range(
        &self,
        revision_id: String,
        start: u64,
        end: u64,
    ) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
        let svc = self.clone();
        tokio::spawn(async move {
            if let Err(e) = svc.produce(&revision_id, start, end, &tx).await {
                tracing::warn!(error = %e, "download aborted");
                let _ = tx.send(Err(e)).await;
            }
        });
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
    }

    async fn produce(
        &self,
        rev: &str,
        start: u64,
        end: u64,
        tx: &mpsc::Sender<io::Result<Bytes>>,
    ) -> io::Result<()> {
        if start >= end {
            return Ok(());
        }
        let db_err = |e: tagdrive_db::Error| abort(format!("manifest read failed: {e}"));
        let to_i64 = |v: u64| i64::try_from(v).map_err(|_| abort("offset out of range"));
        let first = {
            let mut conn = self.db().read().await.map_err(db_err)?;
            tagdrive_db::revisions::block_at_offset(&mut conn, rev, to_i64(start)?)
                .await
                .map_err(db_err)?
                .ok_or_else(|| abort("revision no longer available"))?
        };
        let page_rows = self.settings().manifest_page_rows;
        let mut next_idx = first.idx;
        let mut pos = start;
        loop {
            let rows = {
                let mut conn = self.db().read().await.map_err(db_err)?;
                tagdrive_db::revisions::blocks_page(&mut conn, rev, next_idx, page_rows)
                    .await
                    .map_err(db_err)?
            };
            if rows.is_empty() {
                return Err(abort("revision no longer available"));
            }
            for r in rows {
                if r.idx != next_idx {
                    return Err(abort("manifest changed during download"));
                }
                next_idx += 1;
                let (b_off, b_size) = (
                    u64::try_from(r.offset).unwrap_or(0),
                    u64::try_from(r.size).unwrap_or(0),
                );
                if pos < b_off || pos >= b_off + b_size {
                    return Err(abort("manifest changed during download"));
                }
                let hash = BlockHash::from_bytes(
                    r.block_hash
                        .as_slice()
                        .try_into()
                        .map_err(|_| abort("malformed hash"))?,
                );
                let to = end.min(b_off + b_size);
                if !self.send_block(&hash, pos - b_off, to - pos, tx).await? {
                    return Ok(()); // client went away
                }
                pos = to;
                if pos >= end {
                    return Ok(());
                }
            }
        }
    }

    /// Sends `len` bytes of block `hash` starting at `from`. Returns false if the receiver is gone.
    async fn send_block(
        &self,
        hash: &BlockHash,
        from: u64,
        len: u64,
        tx: &mpsc::Sender<io::Result<Bytes>>,
    ) -> io::Result<bool> {
        let mut file = self
            .blocks()
            .open(hash)
            .await
            .map_err(|e| abort(format!("block unavailable: {e}")))?;
        if from > 0 {
            file.seek(io::SeekFrom::Start(from)).await?;
        }
        let mut left = len;
        while left > 0 {
            let want = usize::try_from(left.min(READ_BUF as u64)).unwrap_or(READ_BUF);
            let mut buf = BytesMut::with_capacity(want);
            let mut taken = (&mut file).take(want as u64);
            while buf.len() < want {
                if taken.read_buf(&mut buf).await? == 0 {
                    return Err(abort("block shorter than its manifest entry"));
                }
            }
            left -= buf.len() as u64;
            if tx.send(Ok(buf.freeze())).await.is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
