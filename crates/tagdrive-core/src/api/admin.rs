//! Admin endpoints (`/api/v1/admin/*`, session-only, admin role).

use serde::{Deserialize, Serialize};

use super::changes::ChangeKind;
use crate::ids::{NodeId, UserId};

/// A user as seen by admins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AdminUserView {
    pub id: UserId,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub is_admin: bool,
    pub disabled: bool,
    pub quota_bytes: u64,
    pub used_bytes: u64,
    pub pending_bytes: u64,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// `GET /admin/users?after=<id>&limit=<n>` response (keyset pagination by id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AdminUserPage {
    pub users: Vec<AdminUserView>,
    /// Pass as `after` to fetch the next page; `None` on the last page.
    pub next_after: Option<UserId>,
}

/// `PATCH /admin/users/{id}` body; absent fields are unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateUser {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
}

/// The data volume. `used + free` can be less than `total` (blocks reserved by the filesystem).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DiskSpace {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
}

/// File category, derived from the name extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum FileCategory {
    Video,
    Image,
    Document,
    Audio,
    Archive,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CategoryUsage {
    pub category: FileCategory,
    pub files: u64,
    pub bytes: u64,
}

/// Who a file or event belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UserRef {
    pub id: UserId,
    pub email: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LargeFileView {
    pub id: NodeId,
    pub owner: UserRef,
    /// Only for the caller's own files; other users' names are private.
    pub name: Option<String>,
    /// Lowercase name extension, empty when there is none. For other users' files also empty unless it is a
    /// recognised file type.
    pub extension: String,
    pub category: FileCategory,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActivityView {
    pub user: UserRef,
    /// `None` is a sign-in.
    pub change: Option<ChangeKind>,
    /// Node or label name; only for the caller's own events.
    pub name: Option<String>,
    pub at: i64,
}

/// `GET /admin/overview` response: instance-wide figures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AdminOverview {
    pub users: u64,
    /// Users first seen in the last 24 hours.
    pub users_new: u64,
    /// Files not in the trash.
    pub files: u64,
    /// Files created in the last 24 hours.
    pub files_new: u64,
    /// Bytes of unique blocks in the block store (after deduplication).
    pub stored_bytes: u64,
    /// `None` if the volume cannot be queried.
    pub disk: Option<DiskSpace>,
    /// Files not in the trash, by type; categories without files are omitted.
    pub categories: Vec<CategoryUsage>,
    pub trashed_files: u64,
    pub trashed_bytes: u64,
    /// Superseded file versions still retained.
    pub version_bytes: u64,
    /// Largest files first, at most 10.
    pub largest: Vec<LargeFileView>,
    /// Newest first, at most 15.
    pub activity: Vec<ActivityView>,
}
