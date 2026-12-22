//! Change feed wire types (`GET /changes`, plan §3.9).

use serde::{Deserialize, Serialize};

use super::labels::LabelSnapshot;
use super::nodes::NodeSnapshot;

/// Kind of a change event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ChangeKind {
    /// A node was created (carries the new node).
    #[serde(rename = "node.created")]
    NodeCreated,
    /// A node was renamed or moved.
    #[serde(rename = "node.updated")]
    NodeUpdated,
    /// A file got a new current revision.
    #[serde(rename = "node.revision")]
    NodeRevision,
    /// A node's label set changed.
    #[serde(rename = "node.labels")]
    NodeLabels,
    /// A node moved to the trash (one event per affected node).
    #[serde(rename = "node.trashed")]
    NodeTrashed,
    /// A node was restored from the trash (one event per affected node).
    #[serde(rename = "node.restored")]
    NodeRestored,
    /// A node was permanently deleted (carries its last state; one event per node).
    #[serde(rename = "node.deleted")]
    NodeDeleted,
    #[serde(rename = "label.created")]
    LabelCreated,
    #[serde(rename = "label.updated")]
    LabelUpdated,
    /// A label was deleted; clients drop its id from every node's `labels` (no per-node events).
    #[serde(rename = "label.deleted")]
    LabelDeleted,
}

impl ChangeKind {
    pub const ALL: [Self; 10] = [
        Self::NodeCreated,
        Self::NodeUpdated,
        Self::NodeRevision,
        Self::NodeLabels,
        Self::NodeTrashed,
        Self::NodeRestored,
        Self::NodeDeleted,
        Self::LabelCreated,
        Self::LabelUpdated,
        Self::LabelDeleted,
    ];

    /// Wire / database spelling, e.g. `"node.created"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NodeCreated => "node.created",
            Self::NodeUpdated => "node.updated",
            Self::NodeRevision => "node.revision",
            Self::NodeLabels => "node.labels",
            Self::NodeTrashed => "node.trashed",
            Self::NodeRestored => "node.restored",
            Self::NodeDeleted => "node.deleted",
            Self::LabelCreated => "label.created",
            Self::LabelUpdated => "label.updated",
            Self::LabelDeleted => "label.deleted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Snapshot payload of an event, as stored in `changes.payload`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChangePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<LabelSnapshot>,
}

/// One change event. `node.*` events carry `node`, `label.*` events carry `label`; both are full
/// snapshots so clients apply them as idempotent upserts/deletes keyed by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChangeEvent {
    /// Per-user, strictly increasing sequence number.
    pub seq: i64,
    pub kind: ChangeKind,
    /// Client id (`X-TagDrive-Client-Id`) of the request that caused the change.
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<LabelSnapshot>,
    /// Commit time (unix ms).
    pub at: i64,
}

/// `GET /changes` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChangesPage {
    pub events: Vec<ChangeEvent>,
    /// Cursor to pass on the next call (positioned after the last returned event).
    pub cursor: String,
    /// More events are available immediately.
    pub has_more: bool,
}

/// `GET /changes/cursor` response: a cursor positioned at the user's latest event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChangeCursor {
    pub cursor: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_spelling_round_trips() {
        for k in ChangeKind::ALL {
            assert_eq!(ChangeKind::parse(k.as_str()), Some(k));
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.as_str())
            );
        }
        assert_eq!(ChangeKind::parse("nope"), None);
    }
}
