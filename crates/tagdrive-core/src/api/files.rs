//! Block protocol and file wire types (`/blocks`, `/files`).

use serde::{Deserialize, Serialize};

use crate::api::nodes::{NodeSnapshot, OnConflict};
use crate::hash::BlockHash;
use crate::ids::{NodeId, RevisionId};
use crate::manifest::ManifestEntry;

/// Maximum number of hashes in one `POST /blocks/check`.
pub const MAX_CHECK_HASHES: usize = 10_000;

/// `POST /blocks/check` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CheckBlocks {
    pub hashes: Vec<BlockHash>,
}

/// `POST /blocks/check` response: the requested hashes the caller does not possess (request order,
/// duplicates removed). Says nothing about blocks held by other users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CheckBlocksResult {
    pub missing: Vec<BlockHash>,
}

/// `PUT /blocks/{hash}` response (identical for new and already stored blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PutBlockResult {
    pub hash: BlockHash,
    pub size: u64,
}

/// `POST /files` body: create a new file from blocks the caller possesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateFile {
    pub parent_id: NodeId,
    pub name: String,
    #[serde(default)]
    pub on_conflict: OnConflict,
    /// Ordered manifest; offsets are derived by the server.
    pub blocks: Vec<ManifestEntry>,
    /// Optional total size; must equal the sum of block sizes when sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_mtime: Option<i64>,
}

/// `POST /files/{id}/revisions` body: replace the file content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateRevision {
    /// Revision the client's content is based on; must equal the current revision (else `409
    /// revision_conflict`). `None` only for a file without revision.
    pub base_revision_id: Option<RevisionId>,
    pub blocks: Vec<ManifestEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_mtime: Option<i64>,
}

/// Result of a commit (`POST /files`, `POST /files/{id}/revisions`, upload completion).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CommitResult {
    pub node: NodeSnapshot,
    pub revision_id: RevisionId,
}

/// One entry of a stored manifest, with its server-derived offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ManifestBlock {
    pub hash: BlockHash,
    pub offset: u64,
    pub size: u64,
}

/// `GET /files/{id}/manifest?from=<index>&limit=<n>` response: one page of the current revision's
/// manifest. `next` is the index to request next (None = last page).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ManifestPage {
    pub revision_id: RevisionId,
    pub size: u64,
    pub block_count: u64,
    pub blocks: Vec<ManifestBlock>,
    pub next: Option<u64>,
}
