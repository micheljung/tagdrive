//! `GET /api/v1/me`.

use serde::{Deserialize, Serialize};

use crate::ids::UserId;

/// The authenticated user and their storage usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Me {
    pub id: UserId,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub is_admin: bool,
    pub quota_bytes: u64,
    /// Σ current-revision sizes of owned files, including trashed ones.
    pub used_bytes: u64,
    /// Bytes reserved by in-progress uploads.
    pub pending_bytes: u64,
}
