//! `tagdrive admin fsck [--repair]` (plan §3.10): offline consistency check of block files vs. metadata.
//!
//! Integrity errors (exit 1, never auto-fixed): a referenced block (manifest or lease) without a `blocks` row or
//! without its file, or a block file whose size differs from its row. Fixable issues (exit 3 without `--repair`):
//! orphan block files, unreferenced rows without a file, unreferenced rows not queued for GC, `used_bytes` /
//! `pending_bytes` drift, leftover `blocks/.tmp` files, orphan staging files, leases of finished sessions.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tagdrive_core::api::UploadState;
use tagdrive_core::BlockHash;
use tagdrive_db::Db;

use crate::app::DB_FILE;
use crate::service::storage::STAGING_DIR;

/// Outcome of a check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FsckReport {
    /// Data-loss level inconsistencies.
    pub integrity_errors: Vec<String>,
    /// Fixable inconsistencies (fixed when `repaired`).
    pub issues: Vec<String>,
    pub repaired: bool,
}

impl FsckReport {
    /// No integrity error and no issue.
    pub fn is_clean(&self) -> bool {
        self.integrity_errors.is_empty() && self.issues.is_empty()
    }
}

fn block_path(blocks: &Path, hash: &BlockHash) -> PathBuf {
    let hex = hash.to_hex();
    blocks.join(&hex[0..2]).join(&hex[2..4]).join(&hex)
}

fn hash_of(bytes: &[u8]) -> anyhow::Result<BlockHash> {
    Ok(BlockHash::from_bytes(bytes.try_into().map_err(|_| {
        anyhow::anyhow!("malformed hash in database")
    })?))
}

fn list_dir(dir: &Path) -> anyhow::Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Ok(rd) => Ok(rd.collect::<Result<Vec<_>, _>>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn remove(path: &Path) -> anyhow::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Runs the check on `data_dir` (the caller holds the data-dir lock; the server must not be running).
pub async fn run(data_dir: &Path, repair: bool) -> anyhow::Result<FsckReport> {
    let mut r = FsckReport {
        repaired: repair,
        ..FsckReport::default()
    };
    let db = Db::open(&data_dir.join(DB_FILE)).await?;
    let blocks = data_dir.join("blocks");
    let now = tagdrive_core::Clock::now_ms(&tagdrive_core::SystemClock);

    // Leftover staged PUT bodies.
    for e in list_dir(&blocks.join(".tmp"))? {
        r.issues
            .push(format!("leftover tmp file {}", e.path().display()));
        if repair {
            remove(&e.path())?;
        }
    }

    // Block files: orphans (no row) and size mismatches.
    let mut conn = db.writer.acquire().await?;
    for d1 in list_dir(&blocks)? {
        if d1.file_name() == ".tmp" || !d1.file_type()?.is_dir() {
            continue;
        }
        for d2 in list_dir(&d1.path())? {
            for f in list_dir(&d2.path())? {
                let name = f.file_name().to_string_lossy().into_owned();
                let row = match name.parse::<BlockHash>() {
                    Ok(h) if block_path(&blocks, &h) == f.path() => {
                        tagdrive_db::blocks::get(&mut conn, h.as_bytes()).await?
                    }
                    _ => None,
                };
                match row {
                    None => {
                        r.issues
                            .push(format!("orphan block file {}", f.path().display()));
                        if repair {
                            remove(&f.path())?;
                        }
                    }
                    Some(b) if i64::try_from(f.metadata()?.len()).ok() != Some(b.size) => {
                        r.integrity_errors.push(format!(
                            "block {name}: file size {} differs from recorded size {}",
                            f.metadata()?.len(),
                            b.size
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    // Block rows: file must exist.
    let mut after: Option<Vec<u8>> = None;
    loop {
        let page = tagdrive_db::blocks::list_page(&mut conn, after.as_deref(), 1000).await?;
        let Some(last) = page.last() else { break };
        after = Some(last.hash.clone());
        for b in &page {
            let h = hash_of(&b.hash)?;
            if block_path(&blocks, &h).is_file() {
                continue;
            }
            if tagdrive_db::blocks::is_referenced(&mut conn, &b.hash).await? {
                r.integrity_errors
                    .push(format!("referenced block {h} has no file"));
            } else {
                r.issues
                    .push(format!("unreferenced block row {h} has no file"));
                if repair {
                    tagdrive_db::gc::delete_block_if_unreferenced(&mut conn, &b.hash).await?;
                    tagdrive_db::gc::remove(&mut conn, &b.hash).await?;
                }
            }
        }
    }

    // References without a block row.
    for h in tagdrive_db::blocks::referenced_without_row(&mut conn, 1000).await? {
        r.integrity_errors
            .push(format!("referenced block {} has no row", hash_of(&h)?));
    }
    drop(conn);

    let mut tx = db.begin_write().await?;
    // Unreferenced rows that GC would never look at.
    let n = tagdrive_db::gc::enqueue_unreferenced_unqueued(&mut tx, now).await?;
    if n > 0 {
        r.issues
            .push(format!("{n} unreferenced block rows not queued for GC"));
    }
    // Usage and pending accounting.
    for uid in tagdrive_db::users::all_ids(&mut tx).await? {
        let Some(u) = tagdrive_db::users::get(&mut tx, &uid).await? else {
            continue;
        };
        let used = tagdrive_db::users::compute_used(&mut tx, &uid).await?;
        if used != u.used_bytes {
            r.issues.push(format!(
                "user {uid}: used_bytes {} != computed {used}",
                u.used_bytes
            ));
            tagdrive_db::users::recompute_used(&mut tx, &uid).await?;
        }
        let pending = tagdrive_db::users::compute_pending(&mut tx, &uid).await?;
        if pending != u.pending_bytes {
            r.issues.push(format!(
                "user {uid}: pending_bytes {} != computed {pending}",
                u.pending_bytes
            ));
            tagdrive_db::users::recompute_pending(&mut tx, &uid, 0).await?;
        }
    }
    // Leases of finished or unknown sessions.
    let active = |s: Option<String>| {
        s.as_deref()
            .and_then(UploadState::parse)
            .is_some_and(|st| !st.is_terminal())
    };
    for holder in tagdrive_db::leases::upload_holders(&mut tx).await? {
        let st = tagdrive_db::uploads::get(&mut tx, &holder)
            .await?
            .map(|s| s.status);
        if !active(st) {
            r.issues
                .push(format!("leases held by finished upload session {holder}"));
            tagdrive_db::leases::release_holder(&mut tx, &holder, now).await?;
        }
    }
    // Staging files without an active session.
    let mut orphans = Vec::new();
    for e in list_dir(&data_dir.join(STAGING_DIR))? {
        let name = e.file_name().to_string_lossy().into_owned();
        let st = match name.strip_suffix(".part") {
            Some(id) => tagdrive_db::uploads::get(&mut tx, id)
                .await?
                .map(|s| s.status),
            None => None,
        };
        if !active(st) {
            r.issues
                .push(format!("orphan staging file {}", e.path().display()));
            orphans.push(e.path());
        }
    }
    if repair {
        tx.commit().await?;
        for p in orphans {
            remove(&p)?;
        }
    } else {
        tx.rollback().await?;
    }
    db.close().await;
    Ok(r)
}
