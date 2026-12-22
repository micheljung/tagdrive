//! Admin endpoints (`/api/v1/admin/*`, session-only, admin role).

use serde::{Deserialize, Serialize};

use crate::ids::UserId;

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
