//! Node (file/folder) wire types.

use serde::{Deserialize, Serialize};

use crate::ids::{LabelId, NodeId, RevisionId};

/// Kind of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Folder,
    File,
}

impl NodeKind {
    /// Database / wire spelling (`"folder"` / `"file"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
        }
    }

    /// Parse the database / wire spelling.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "folder" => Some(Self::Folder),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// Full state of a node as returned by node endpoints and carried by change events.
///
/// `parent_id` is `None` only for the user's root folder. Trashed nodes carry `trashed_at` and
/// `trash_root_id` (the node whose deletion trashed them; equal to `id` for a trash root, which
/// also carries `original_parent_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct NodeSnapshot {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub kind: NodeKind,
    /// Stored (NFC) name; empty for the root folder.
    pub name: String,
    /// Size of the current revision in bytes (0 for folders).
    pub size: u64,
    pub current_revision_id: Option<RevisionId>,
    /// Metadata version; incremented on every change. Sent back as `If-Match: "<version>"`.
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub trashed_at: Option<i64>,
    pub trash_root_id: Option<NodeId>,
    pub original_parent_id: Option<NodeId>,
    /// Labels attached to the node, ordered by label name key.
    pub labels: Vec<LabelId>,
}

/// What to do when the target name is already taken by a live sibling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum OnConflict {
    /// Fail with `409 name_conflict` (default).
    #[default]
    Reject,
    /// Auto-rename to `name (1).ext`, `name (2).ext`, …
    Rename,
}

/// `POST /folders` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateFolder {
    pub parent_id: NodeId,
    pub name: String,
    #[serde(default)]
    pub on_conflict: OnConflict,
}

/// `PATCH /nodes/{id}` body: rename and/or move. Absent fields are kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UpdateNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<NodeId>,
    #[serde(default)]
    pub on_conflict: OnConflict,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_folder_defaults_to_reject() {
        let id = NodeId::new();
        let v: CreateFolder =
            serde_json::from_str(&format!(r#"{{"parent_id":"{id}","name":"a"}}"#)).unwrap();
        assert_eq!(v.on_conflict, OnConflict::Reject);
        let v: UpdateNode = serde_json::from_str(r#"{"on_conflict":"rename"}"#).unwrap();
        assert_eq!(v.on_conflict, OnConflict::Rename);
        assert_eq!(
            NodeKind::parse(NodeKind::File.as_str()),
            Some(NodeKind::File)
        );
        assert_eq!(
            serde_json::to_string(&NodeKind::Folder).unwrap(),
            r#""folder""#
        );
    }
}
