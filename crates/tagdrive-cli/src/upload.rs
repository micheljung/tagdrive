//! Block-protocol upload (plan §3.5/3.6): streaming CDC chunking → `POST /blocks/check` → concurrent `PUT` of
//! the missing blocks → commit with an `Idempotency-Key`. A `409 revision_conflict` (or a `409 name_conflict`
//! for a new file) turns the upload into a conflict copy next to the target.

use std::collections::HashSet;
use std::io::SeekFrom;
use std::path::Path;
use std::time::{Instant, UNIX_EPOCH};

use anyhow::Context as _;
use futures_util::{StreamExt as _, TryStreamExt as _};
use serde::Serialize;
use tagdrive_core::api::{CommitResult, OnConflict};
use tagdrive_core::chunk::AsyncStreamChunker;
use tagdrive_core::{BlockHash, ManifestEntry, NodeId};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use crate::client::{new_idempotency_key, Api, Target};
use crate::conflict::conflict_name;
use crate::http::api_error;

/// Concurrent `PUT /blocks` requests.
pub const PUT_CONCURRENCY: usize = 4;

/// `--json` statistics of an upload.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UploadStats {
    pub bytes_total: u64,
    pub bytes_sent: u64,
    pub blocks_total: u64,
    pub blocks_sent: u64,
    pub duration_ms: u64,
}

/// One chunk of a local file.
#[derive(Debug, Clone, Copy)]
pub struct LocalChunk {
    pub offset: u64,
    pub entry: ManifestEntry,
}

/// Chunks a local file with the server's chunker (streaming; one 4 MiB buffer).
pub async fn chunk_file(path: &Path) -> anyhow::Result<Vec<LocalChunk>> {
    let f = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("opening {}", path.display()))?;
    let mut c = AsyncStreamChunker::new(f);
    let mut out = Vec::new();
    while let Some(ch) = c.next_chunk().await? {
        out.push(LocalChunk {
            offset: ch.offset,
            entry: ManifestEntry {
                hash: ch.hash,
                size: ch.len(),
            },
        });
    }
    Ok(out)
}

async fn read_at(path: &Path, offset: u64, len: u32) -> anyhow::Result<Vec<u8>> {
    let mut f = tokio::fs::File::open(path).await?;
    f.seek(SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Checks which of the file's blocks the server is missing and uploads them ([`PUT_CONCURRENCY`] at a time).
async fn send_missing(
    api: &Api,
    path: &Path,
    chunks: &[LocalChunk],
    stats: &mut UploadStats,
) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    let unique: Vec<LocalChunk> = chunks
        .iter()
        .filter(|c| seen.insert(c.entry.hash))
        .copied()
        .collect();
    let hashes: Vec<BlockHash> = unique.iter().map(|c| c.entry.hash).collect();
    let missing: HashSet<BlockHash> = api.check(&hashes).await?.into_iter().collect();
    let todo: Vec<LocalChunk> = unique
        .into_iter()
        .filter(|c| missing.contains(&c.entry.hash))
        .collect();
    let sent: Vec<u64> = futures_util::stream::iter(todo)
        .map(|c| async move {
            let data = read_at(path, c.offset, c.entry.size).await?;
            if BlockHash::of(&data) != c.entry.hash {
                anyhow::bail!("{} changed while uploading", path.display());
            }
            api.put_block(&c.entry.hash, data.into()).await?;
            Ok::<_, anyhow::Error>(u64::from(c.entry.size))
        })
        .buffer_unordered(PUT_CONCURRENCY)
        .try_collect()
        .await?;
    stats.blocks_sent += sent.len() as u64;
    stats.bytes_sent += sent.iter().sum::<u64>();
    Ok(())
}

/// Where an upload goes, plus what a conflict copy needs.
#[derive(Debug, Clone)]
pub struct Plan {
    pub target: Target,
    /// Folder of the target (conflict copies go here).
    pub parent: NodeId,
    /// Target file name (conflict copies derive their name from it).
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub result: CommitResult,
    /// Set when the upload was stored as a conflict copy (its final name).
    pub conflict_copy: Option<String>,
    pub chunks: Vec<LocalChunk>,
    pub stats: UploadStats,
}

fn mtime_ms(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(m.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// Uploads `path` according to `plan`.
pub async fn upload(api: &Api, path: &Path, plan: &Plan) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let chunks = chunk_file(path).await?;
    let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
    let mut stats = UploadStats {
        bytes_total: entries.iter().map(|e| u64::from(e.size)).sum(),
        blocks_total: entries.len() as u64,
        ..UploadStats::default()
    };
    let client_mtime = mtime_ms(path);
    send_missing(api, path, &chunks, &mut stats).await?;
    let mut target = plan.target.clone();
    let mut key = new_idempotency_key();
    let mut conflict_copy = None;
    let mut resends = 0;
    let result = loop {
        match api.commit(&target, &entries, client_mtime, &key).await {
            Ok(r) => break r,
            Err(e) => {
                let Some(ae) = api_error(&e) else {
                    return Err(e);
                };
                if ae.is(409, "missing_blocks") && resends < 3 {
                    // Leases expired (or blocks were reaped) meanwhile: re-check and resend.
                    resends += 1;
                    send_missing(api, path, &chunks, &mut stats).await?;
                } else if conflict_copy.is_none()
                    && (ae.is(409, "revision_conflict") || ae.is(409, "name_conflict"))
                {
                    let copy = conflict_name(&plan.name);
                    eprintln!(
                        "conflict: {:?} changed on the server; uploading as {copy:?}",
                        plan.name
                    );
                    target = Target::New {
                        parent: plan.parent,
                        name: copy.clone(),
                        on_conflict: OnConflict::Rename,
                    };
                    // A different logical operation: a new key.
                    key = new_idempotency_key();
                    conflict_copy = Some(copy);
                } else {
                    return Err(e);
                }
            }
        }
    };
    if let Some(c) = conflict_copy.as_mut() {
        c.clone_from(&result.node.name);
    }
    stats.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(Outcome {
        result,
        conflict_copy,
        chunks,
        stats,
    })
}
