//! Local mirror state of a pulled folder: `<dir>/.tagdrive/state.json`.
//!
//! Holds the change-feed cursor, a model of every remote node of the user (needed to follow moves into and out of
//! the mirrored subtree) and, per materialized local file/folder, its relative path, revision and block manifest
//! (the source of block-level delta pulls).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use tagdrive_core::api::{NodeKind, NodeSnapshot};
use tagdrive_core::{ManifestEntry, NodeId, RevisionId};

/// Directory holding the mirror's metadata (never synced).
pub const META_DIR: &str = ".tagdrive";
const STATE_FILE: &str = "state.json";
const STATE_VERSION: u32 = 1;

/// What the mirror knows about one remote node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNode {
    pub parent_id: Option<NodeId>,
    pub kind: NodeKind,
    pub name: String,
    pub revision_id: Option<RevisionId>,
    pub size: u64,
    pub trashed: bool,
}

impl From<&NodeSnapshot> for RemoteNode {
    fn from(n: &NodeSnapshot) -> Self {
        Self {
            parent_id: n.parent_id,
            kind: n.kind,
            name: n.name.clone(),
            revision_id: n.current_revision_id,
            size: n.size,
            trashed: n.trashed_at.is_some(),
        }
    }
}

/// A file or folder materialized in the mirror directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEntry {
    /// Path relative to the mirror root, `/`-separated.
    pub path: String,
    pub kind: NodeKind,
    /// Revision whose content was written (files).
    #[serde(default)]
    pub revision_id: Option<RevisionId>,
    /// Size and mtime when written: a mismatch means the file was edited locally.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime_ms: i64,
    /// Block manifest of the written revision (files).
    #[serde(default)]
    pub blocks: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorState {
    pub version: u32,
    pub server: String,
    /// The mirrored remote folder.
    pub folder_id: NodeId,
    /// Change-feed cursor (`None` until the first resync completed).
    pub cursor: Option<String>,
    pub remote: BTreeMap<NodeId, RemoteNode>,
    pub local: BTreeMap<NodeId, LocalEntry>,
}

impl MirrorState {
    pub fn new(server: &str, folder_id: NodeId) -> Self {
        Self {
            version: STATE_VERSION,
            server: server.to_owned(),
            folder_id,
            cursor: None,
            remote: BTreeMap::new(),
            local: BTreeMap::new(),
        }
    }

    pub fn file(root: &Path) -> PathBuf {
        root.join(META_DIR).join(STATE_FILE)
    }

    /// The state of mirror `root`, if it is one.
    pub fn load(root: &Path) -> anyhow::Result<Option<Self>> {
        let p = Self::file(root);
        match std::fs::read(&p) {
            Ok(b) => {
                let s: Self = serde_json::from_slice(&b)
                    .with_context(|| format!("parsing {}", p.display()))?;
                anyhow::ensure!(
                    s.version == STATE_VERSION,
                    "{}: unsupported state version {}",
                    p.display(),
                    s.version
                );
                Ok(Some(s))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }

    /// Atomic write (tmp + fsync + rename).
    pub fn save(&self, root: &Path) -> anyhow::Result<()> {
        let dir = root.join(META_DIR);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("state.json.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, &serde_json::to_vec(self)?)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, Self::file(root))?;
        Ok(())
    }

    /// The mirror containing `path` (walking up from it): `(root, state)`.
    pub fn find(path: &Path) -> anyhow::Result<Option<(PathBuf, Self)>> {
        let abs = std::path::absolute(path)?;
        for dir in abs.ancestors().skip(1) {
            if let Some(s) = Self::load(dir)? {
                return Ok(Some((dir.to_path_buf(), s)));
            }
        }
        Ok(None)
    }

    /// Node id of the local entry at relative `path`.
    pub fn local_at(&self, path: &str) -> Option<(NodeId, &LocalEntry)> {
        self.local
            .iter()
            .find(|(_, e)| e.path == path)
            .map(|(id, e)| (*id, e))
    }
}

/// `(size, mtime ms)` of a local file.
pub fn stamp(path: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    Some((m.len(), mtime))
}

/// Relative `/`-path → filesystem path under `root`.
pub fn local_path(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}
