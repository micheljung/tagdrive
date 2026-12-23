//! Search wire types (`GET /search`).

use serde::{Deserialize, Serialize};

use super::NodeSnapshot;
use crate::ids::NodeId;

/// Type filter of a search (`GET /search?type=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SearchType {
    Folder,
    /// Any file.
    File,
    /// Files whose name extension is in the server's image table (`png`, `jpg`, …); likewise the
    /// following variants.
    Image,
    Video,
    Audio,
    Document,
    Archive,
}

/// Order of search results (`GET /search?sort=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    /// By name key ascending, then id (default).
    #[default]
    Name,
    /// Most recently updated first (`updated_at` descending, then id descending).
    Modified,
}

/// A folder on the path from the root to a search result (`name` is empty for the root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SearchAncestor {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub name: String,
}

/// One page of `GET /search`: a paged list (`items`, `next`) plus the folders needed to show each item's location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SearchPage {
    pub items: Vec<NodeSnapshot>,
    pub next: Option<String>,
    /// Every folder from the root down to the parent of each item of this page (deduplicated, root included).
    pub ancestors: Vec<SearchAncestor>,
}
