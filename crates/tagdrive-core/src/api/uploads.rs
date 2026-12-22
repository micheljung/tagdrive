//! Resumable upload-session wire types (`/uploads`, plan §3.7).

use serde::{Deserialize, Serialize};

use crate::api::nodes::OnConflict;
use crate::ids::{NodeId, RevisionId, UploadId};

/// Request header carrying the byte offset of a `PATCH` body; also returned by `HEAD`/`PATCH`.
pub const UPLOAD_OFFSET_HEADER: &str = "upload-offset";
/// Response header of `HEAD /uploads/{id}` with the declared size.
pub const UPLOAD_LENGTH_HEADER: &str = "upload-length";

/// `POST /uploads` body. A new file needs `parent_id` + `name`; an overwrite names `target_node_id`
/// (parent and name are then taken from the target) and optionally `base_revision_id` (defaults to
/// the target's current revision at session creation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateUpload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Declared total size in bytes.
    pub size: u64,
    #[serde(default)]
    pub on_conflict: OnConflict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision_id: Option<RevisionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_mtime: Option<i64>,
}

/// Session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum UploadState {
    Receiving,
    Processing,
    Committed,
    Failed,
    Aborted,
}

impl UploadState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Receiving => "receiving",
            Self::Processing => "processing",
            Self::Committed => "committed",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "receiving" => Self::Receiving,
            "processing" => Self::Processing,
            "committed" => Self::Committed,
            "failed" => Self::Failed,
            "aborted" => Self::Aborted,
            _ => return None,
        })
    }

    /// `committed`, `failed` or `aborted`.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Committed | Self::Failed | Self::Aborted)
    }
}

/// Session status (`POST /uploads`, `GET /uploads/{id}`, `POST /uploads/{id}/complete`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UploadStatus {
    pub id: UploadId,
    pub status: UploadState,
    pub parent_id: NodeId,
    pub name: String,
    pub target_node_id: Option<NodeId>,
    pub declared_size: u64,
    /// Durable byte count; the next `PATCH` must start here.
    pub received_bytes: u64,
    /// Set once `committed`.
    pub result_node_id: Option<NodeId>,
    pub result_revision_id: Option<RevisionId>,
    /// Error code (`failed`/`aborted`), e.g. `quota_exceeded`, `parent_trashed`, `expired`.
    pub error: Option<String>,
    pub expires_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_spelling_roundtrip() {
        for s in [
            UploadState::Receiving,
            UploadState::Processing,
            UploadState::Committed,
            UploadState::Failed,
            UploadState::Aborted,
        ] {
            assert_eq!(UploadState::parse(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
        assert!(UploadState::Committed.is_terminal() && !UploadState::Processing.is_terminal());
    }
}
