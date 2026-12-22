//! `pull <remote-folder> <local-dir>`: one-way mirror of a remote folder (plan §3.9).
//!
//! 1. **Fetch remote state.** First run (or after `410 cursor_expired`): the normative resync procedure —
//!    `GET /changes/cursor` **first**, then every page of `GET /tree`, then replay `GET /changes?cursor=` from the
//!    taken cursor. Later runs only replay the change feed from the stored cursor. Events carry full snapshots and
//!    are applied as idempotent upserts/deletes keyed by node id.
//! 2. **Reconcile.** The desired local layout is every live node below the mirrored folder. Files whose path
//!    changed (rename/move) or that disappeared (trash/purge/moved out) are first moved to `.tagdrive/stash/`,
//!    then moved into their new place; files with a new revision are rebuilt block by block: blocks of the
//!    previously written revision (from the stored manifest, verified by hash) are copied from the old local
//!    file, only the others are fetched with `GET /blocks/{hash}`. Local edits are never overwritten: an edited
//!    file is kept as a local conflict copy.
//! 3. **Commit.** The state file is written atomically last, so an interrupted pull is simply re-run.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context as _};
use serde::Serialize;
use tagdrive_core::api::{ChangeKind, NodeKind};
use tagdrive_core::{name, BlockHash, ManifestEntry, NodeId, RevisionId};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};

use crate::client::Api;
use crate::conflict::conflict_name;
use crate::http::api_error;
use crate::state::{local_path, stamp, LocalEntry, MirrorState, RemoteNode, META_DIR};

/// `--json` statistics of a pull.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PullStats {
    /// Whether the full resync procedure ran (first pull or expired cursor).
    pub resync: bool,
    /// Change events replayed.
    pub events: u64,
    /// Files in the mirror after the pull.
    pub files_total: u64,
    /// Files (re)written with new content.
    pub files_fetched: u64,
    /// Total size of the (re)written files.
    pub bytes_total: u64,
    /// Blocks and body bytes fetched with `GET /blocks/{hash}`.
    pub blocks_fetched: u64,
    pub bytes_fetched: u64,
    /// Blocks and bytes reused from the previous local version.
    pub blocks_reused: u64,
    pub bytes_reused: u64,
    pub files_moved: u64,
    pub files_deleted: u64,
    /// Local edits preserved as local conflict copies.
    pub local_conflicts: u64,
    pub duration_ms: u64,
}

/// A desired local entry.
#[derive(Debug, Clone)]
struct Desired {
    path: String,
    kind: NodeKind,
    revision_id: Option<RevisionId>,
}

/// Pulls remote folder `folder` into `dir`.
pub async fn pull(
    api: &Api,
    server: &str,
    folder: NodeId,
    dir: &Path,
) -> anyhow::Result<PullStats> {
    let started = Instant::now();
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut state = match MirrorState::load(dir)? {
        Some(s) if s.folder_id != folder => bail!(
            "{} already mirrors folder {}; use another directory",
            dir.display(),
            s.folder_id
        ),
        Some(s) => s,
        None => MirrorState::new(server, folder),
    };
    let mut stats = PullStats::default();
    fetch_remote(api, &mut state, &mut stats).await?;
    match state.remote.get(&folder) {
        Some(f) if !f.trashed && f.kind == NodeKind::Folder => {}
        _ => bail!("remote folder {folder} no longer exists (trashed or deleted)"),
    }
    reconcile(api, &mut state, dir, &mut stats).await?;
    state.save(dir)?;
    stats.files_total = state
        .local
        .values()
        .filter(|e| e.kind == NodeKind::File)
        .count() as u64;
    stats.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(stats)
}

/// Brings `state.remote` and `state.cursor` up to date.
async fn fetch_remote(
    api: &Api,
    state: &mut MirrorState,
    stats: &mut PullStats,
) -> anyhow::Result<()> {
    if let Some(cursor) = state.cursor.clone() {
        match replay(api, state, cursor, stats).await {
            Ok(()) => return Ok(()),
            Err(e) if api_error(&e).is_some_and(|a| a.is(410, "cursor_expired")) => {
                eprintln!("change cursor expired; running a full resync");
            }
            Err(e) => return Err(e),
        }
    }
    // Resync: the cursor is taken BEFORE listing, so changes racing with the listing are replayed afterwards.
    stats.resync = true;
    let cursor = api.changes_cursor().await?;
    state.remote = api
        .tree()
        .await?
        .iter()
        .map(|n| (n.id, RemoteNode::from(n)))
        .collect();
    replay(api, state, cursor, stats).await
}

/// Applies change events from `cursor` until the feed is drained.
async fn replay(
    api: &Api,
    state: &mut MirrorState,
    mut cursor: String,
    stats: &mut PullStats,
) -> anyhow::Result<()> {
    loop {
        let page = api.changes(&cursor).await?;
        for ev in &page.events {
            stats.events += 1;
            let Some(n) = &ev.node else { continue };
            if ev.kind == ChangeKind::NodeDeleted {
                state.remote.remove(&n.id);
            } else {
                state.remote.insert(n.id, RemoteNode::from(n));
            }
        }
        cursor = page.cursor;
        state.cursor = Some(cursor.clone());
        if !page.has_more {
            return Ok(());
        }
    }
}

/// Live nodes below the mirrored folder, keyed by id, with their relative paths.
fn desired(state: &MirrorState) -> BTreeMap<NodeId, Desired> {
    let mut memo: HashMap<NodeId, Option<String>> = HashMap::new();
    memo.insert(state.folder_id, Some(String::new()));
    fn path_of(
        id: NodeId,
        state: &MirrorState,
        memo: &mut HashMap<NodeId, Option<String>>,
        depth: usize,
    ) -> Option<String> {
        if let Some(p) = memo.get(&id) {
            return p.clone();
        }
        let r = (|| {
            if depth > 4096 {
                return None;
            }
            let n = state.remote.get(&id)?;
            if n.trashed || name::validate_name(&n.name).is_err() {
                return None;
            }
            let parent = path_of(n.parent_id?, state, memo, depth + 1)?;
            if parent.is_empty() && name::name_key(&n.name) == name::name_key(META_DIR) {
                return None;
            }
            Some(if parent.is_empty() {
                n.name.clone()
            } else {
                format!("{parent}/{}", n.name)
            })
        })();
        memo.insert(id, r.clone());
        r
    }
    let mut out = BTreeMap::new();
    for (id, n) in &state.remote {
        if *id == state.folder_id {
            continue;
        }
        if let Some(path) = path_of(*id, state, &mut memo, 0) {
            out.insert(
                *id,
                Desired {
                    path,
                    kind: n.kind,
                    revision_id: n.revision_id,
                },
            );
        }
    }
    out
}

fn locally_modified(root: &Path, e: &LocalEntry) -> bool {
    match stamp(&local_path(root, &e.path)) {
        Some((size, mtime)) => size != e.size || mtime != e.mtime_ms,
        None => false,
    }
}

/// Moves an untracked or locally edited file at `path` aside to a conflict-copy name in the same directory.
fn keep_aside(path: &Path) -> anyhow::Result<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_owned();
    let mut candidate = path.with_file_name(conflict_name(&file_name));
    let mut n = 1;
    while candidate.exists() {
        candidate = path.with_file_name(name::numbered(&conflict_name(&file_name), n));
        n += 1;
    }
    std::fs::rename(path, &candidate)?;
    eprintln!(
        "kept local changes of {} as {}",
        path.display(),
        candidate.display()
    );
    Ok(candidate)
}

async fn reconcile(
    api: &Api,
    state: &mut MirrorState,
    root: &Path,
    stats: &mut PullStats,
) -> anyhow::Result<()> {
    let want = desired(state);
    let meta = root.join(META_DIR);
    let stash = meta.join("stash");
    let tmp = meta.join("tmp");
    std::fs::create_dir_all(&stash)?;
    std::fs::create_dir_all(&tmp)?;

    // Phase 1: files that move or disappear go to the stash (edited files that disappear stay, untracked).
    let mut stashed: HashSet<NodeId> = HashSet::new();
    let mut old_dirs: Vec<String> = Vec::new();
    let ids: Vec<NodeId> = state.local.keys().copied().collect();
    for id in ids {
        let e = state.local[&id].clone();
        let target = want.get(&id);
        if e.kind == NodeKind::Folder {
            if target.is_none_or(|d| d.path != e.path) {
                old_dirs.push(e.path.clone());
            }
            continue;
        }
        if target.is_some_and(|d| d.path == e.path && d.kind == NodeKind::File) {
            continue;
        }
        let p = local_path(root, &e.path);
        if !p.exists() {
            continue;
        }
        if target.is_none() && locally_modified(root, &e) {
            eprintln!(
                "{} was removed on the server but edited locally; keeping it untracked",
                p.display()
            );
            state.local.remove(&id);
            continue;
        }
        std::fs::rename(&p, stash.join(id.to_string()))
            .with_context(|| format!("moving {}", p.display()))?;
        stashed.insert(id);
    }

    // Phase 2: folders (parents first).
    let mut dirs: Vec<(&NodeId, &Desired)> = want
        .iter()
        .filter(|(_, d)| d.kind == NodeKind::Folder)
        .collect();
    dirs.sort_by_key(|(_, d)| d.path.matches('/').count());
    for (id, d) in dirs {
        let p = local_path(root, &d.path);
        if p.is_file() {
            keep_aside(&p)?;
        }
        std::fs::create_dir_all(&p).with_context(|| format!("creating {}", p.display()))?;
        state.local.insert(
            *id,
            LocalEntry {
                path: d.path.clone(),
                kind: NodeKind::Folder,
                revision_id: None,
                size: 0,
                mtime_ms: 0,
                blocks: Vec::new(),
            },
        );
    }

    // Phase 3: files.
    for (id, d) in want.iter().filter(|(_, d)| d.kind == NodeKind::File) {
        let target = local_path(root, &d.path);
        let prev = state
            .local
            .get(id)
            .filter(|e| e.kind == NodeKind::File)
            .cloned();
        let source = match &prev {
            Some(_) if stashed.contains(id) => Some(stash.join(id.to_string())),
            Some(e) if local_path(root, &e.path).is_file() => Some(local_path(root, &e.path)),
            _ => None,
        };
        let edited = prev.as_ref().is_some_and(|e| {
            source.as_ref().is_some_and(|s| {
                stamp(s).is_some_and(|(size, mtime)| size != e.size || mtime != e.mtime_ms)
            })
        });
        let unchanged = prev
            .as_ref()
            .is_some_and(|e| e.revision_id == d.revision_id && d.revision_id.is_some());
        if unchanged && !edited {
            if let Some(src) = &source {
                if *src != target {
                    if target.exists() {
                        keep_aside(&target)?;
                    }
                    std::fs::rename(src, &target)?;
                    stats.files_moved += 1;
                }
                if let Some(e) = state.local.get_mut(id) {
                    e.path.clone_from(&d.path);
                    if let Some((size, mtime)) = stamp(&target) {
                        e.size = size;
                        e.mtime_ms = mtime;
                    }
                }
                continue;
            }
        }
        if unchanged && edited && source.as_ref() == Some(&target) {
            // Same remote revision, local edit in place: nothing to pull.
            continue;
        }
        // New content (or missing/edited local file): rebuild from blocks.
        let mut reuse_from = source.clone();
        if edited {
            if let Some(src) = &source {
                // Keep the local edit next to the target (it still serves as a block source).
                let at = if *src == target {
                    src.clone()
                } else {
                    std::fs::rename(src, &target).ok();
                    target.clone()
                };
                reuse_from = Some(keep_aside(&at)?);
                stats.local_conflicts += 1;
            }
        } else if target.exists() && source.as_ref() != Some(&target) {
            // An untracked local file occupies the path.
            keep_aside(&target)?;
        }
        let old_blocks = if edited {
            Vec::new()
        } else {
            prev.as_ref().map(|e| e.blocks.clone()).unwrap_or_default()
        };
        let part = tmp.join(id.to_string());
        let (revision_id, blocks) =
            fetch_file(api, *id, &old_blocks, reuse_from.as_deref(), &part, stats).await?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&part, &target).with_context(|| format!("writing {}", target.display()))?;
        if stashed.contains(id) {
            let _ = std::fs::remove_file(stash.join(id.to_string()));
        }
        let (size, mtime_ms) = stamp(&target).unwrap_or((0, 0));
        stats.files_fetched += 1;
        stats.bytes_total += size;
        state.local.insert(
            *id,
            LocalEntry {
                path: d.path.clone(),
                kind: NodeKind::File,
                revision_id: Some(revision_id),
                size,
                mtime_ms,
                blocks,
            },
        );
    }

    // Phase 4: drop what is gone.
    for id in &stashed {
        let p = stash.join(id.to_string());
        if p.exists() {
            std::fs::remove_file(&p)?;
            stats.files_deleted += 1;
        }
    }
    state.local.retain(|id, _| want.contains_key(id));
    old_dirs.sort_by_key(|p| std::cmp::Reverse(p.matches('/').count()));
    for d in old_dirs {
        let still_wanted = state.local.values().any(|e| e.path == d);
        if !still_wanted {
            // Only removes empty directories; anything left inside is the user's.
            let _ = std::fs::remove_dir(local_path(root, &d));
        }
    }
    Ok(())
}

/// Writes the current revision of `node` to `out`, copying blocks of `old` found in `source` (verified by hash)
/// and fetching the rest. Returns the written revision and its manifest.
async fn fetch_file(
    api: &Api,
    node: NodeId,
    old: &[ManifestEntry],
    source: Option<&Path>,
    out: &Path,
    stats: &mut PullStats,
) -> anyhow::Result<(RevisionId, Vec<ManifestEntry>)> {
    let (revision_id, _size, remote) = api.manifest(node).await?;
    let mut have: HashMap<BlockHash, (u64, u32)> = HashMap::new();
    let mut off = 0u64;
    for e in old {
        have.entry(e.hash).or_insert((off, e.size));
        off += u64::from(e.size);
    }
    let mut src = match source {
        Some(p) if !have.is_empty() => tokio::fs::File::open(p).await.ok(),
        _ => None,
    };
    let mut f = tokio::fs::File::create(out)
        .await
        .with_context(|| format!("creating {}", out.display()))?;
    let mut manifest = Vec::with_capacity(remote.len());
    let mut buf = Vec::new();
    for b in &remote {
        let size = u32::try_from(b.size).context("block larger than 4 GiB")?;
        manifest.push(ManifestEntry { hash: b.hash, size });
        let mut reused = false;
        if let (Some(s), Some(&(at, len))) = (src.as_mut(), have.get(&b.hash)) {
            buf.resize(len as usize, 0);
            if s.seek(SeekFrom::Start(at)).await.is_ok()
                && s.read_exact(&mut buf).await.is_ok()
                && BlockHash::of(&buf) == b.hash
            {
                f.write_all(&buf).await?;
                stats.blocks_reused += 1;
                stats.bytes_reused += u64::from(len);
                reused = true;
            }
        }
        if !reused {
            let data = api.get_block(&b.hash).await?;
            f.write_all(&data).await?;
            stats.blocks_fetched += 1;
            stats.bytes_fetched += data.len() as u64;
        }
    }
    f.flush().await?;
    f.sync_all().await?;
    Ok((revision_id, manifest))
}
