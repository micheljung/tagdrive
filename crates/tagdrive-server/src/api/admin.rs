//! Admin endpoints (session-only, admin role): `GET /api/v1/admin/overview`,
//! `GET /api/v1/admin/users`, `PATCH /api/v1/admin/users/{id}`.

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::admin::{
    ActivityView, AdminOverview, AdminUserPage, AdminUserView, CategoryUsage, FileCategory,
    LargeFileView, UpdateUser, UserRef,
};
use tagdrive_core::api::changes::ChangeKind;
use tagdrive_db::users::{self, User};
use tagdrive_db::{admin as stats, sessions};

use super::health::disk_space;
use super::me::bytes;
use crate::auth::AdminUser;
use crate::error::{ApiError, ApiResult};
use crate::openapi::ErrorBody;
use crate::service::search::{ARCHIVE, AUDIO, DOCUMENT, IMAGE, VIDEO};
use crate::state::AppState;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;
const LARGEST_FILES: i64 = 10;
const RECENT_ACTIVITY: i64 = 15;
const DAY_MS: i64 = 24 * 3600 * 1000;

const CATEGORIES: [(FileCategory, &[&str]); 5] = [
    (FileCategory::Video, VIDEO),
    (FileCategory::Image, IMAGE),
    (FileCategory::Document, DOCUMENT),
    (FileCategory::Audio, AUDIO),
    (FileCategory::Archive, ARCHIVE),
];

fn category(extension: &str) -> FileCategory {
    CATEGORIES
        .iter()
        .find(|(_, exts)| exts.contains(&extension))
        .map_or(FileCategory::Other, |(c, _)| *c)
}

fn user_ref(id: &str, email: Option<String>, display_name: Option<String>) -> ApiResult<UserRef> {
    Ok(UserRef {
        id: id.parse().map_err(ApiError::internal)?,
        email,
        display_name,
    })
}

/// Instance-wide storage and activity figures.
#[utoipa::path(
    get,
    path = "/api/v1/admin/overview",
    tag = "admin",
    security(("session" = [])),
    responses(
        (status = 200, description = "Current figures.", body = AdminOverview),
        (status = 403, description = "`session_required`: bearer tokens are not accepted; `forbidden`: admin \
            role required; `account_disabled`.", body = ErrorBody),
    ),
)]
pub async fn overview(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
) -> ApiResult<Json<AdminOverview>> {
    let since = state.clock().now_ms().saturating_sub(DAY_MS);
    let mut conn = state.db().read().await.map_err(ApiError::internal)?;
    let totals = stats::totals(&mut conn, since)
        .await
        .map_err(ApiError::internal)?;

    let mut categories: Vec<CategoryUsage> = CATEGORIES
        .iter()
        .map(|(c, _)| *c)
        .chain([FileCategory::Other])
        .map(|category| CategoryUsage {
            category,
            files: 0,
            bytes: 0,
        })
        .collect();
    for row in stats::usage_by_extension(&mut conn)
        .await
        .map_err(ApiError::internal)?
    {
        let c = category(&row.extension);
        if let Some(total) = categories.iter_mut().find(|t| t.category == c) {
            total.files += bytes(row.files);
            total.bytes += bytes(row.bytes);
        }
    }
    categories.retain(|c| c.files > 0);

    let largest = stats::largest_files(&mut conn, LARGEST_FILES)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|f| {
            let extension = f
                .name_key
                .rsplit_once('.')
                .filter(|(stem, _)| !stem.is_empty())
                .map_or_else(String::new, |(_, e)| e.to_owned());
            let own = f.owner_id == admin.user_id;
            let category = category(&extension);
            // An unrecognised "extension" is free text from the name (`x.salary list`).
            let extension = if own || category != FileCategory::Other {
                extension
            } else {
                String::new()
            };
            Ok(LargeFileView {
                id: f.id.parse().map_err(ApiError::internal)?,
                name: own.then_some(f.name),
                owner: user_ref(&f.owner_id, f.owner_email, f.owner_name)?,
                category,
                extension,
                size: bytes(f.size),
            })
        })
        .collect::<ApiResult<Vec<_>>>()?;

    let activity = stats::recent_activity(&mut conn, RECENT_ACTIVITY)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|a| {
            let change = match a.kind.as_str() {
                "login" => None,
                k => Some(ChangeKind::parse(k).ok_or_else(|| {
                    ApiError::internal(std::io::Error::other(format!("unknown change kind {k:?}")))
                })?),
            };
            Ok(ActivityView {
                name: a.subject.filter(|_| a.user_id == admin.user_id),
                user: user_ref(&a.user_id, a.user_email, a.user_name)?,
                change,
                at: a.at,
            })
        })
        .collect::<ApiResult<Vec<_>>>()?;

    Ok(Json(AdminOverview {
        users: bytes(totals.users),
        users_new: bytes(totals.users_new),
        files: categories.iter().map(|c| c.files).sum(),
        files_new: bytes(totals.files_new),
        stored_bytes: bytes(totals.block_bytes),
        disk: disk_space(&state.config().storage.data_dir),
        categories,
        trashed_files: bytes(totals.trashed_files),
        trashed_bytes: bytes(totals.trashed_bytes),
        version_bytes: bytes(totals.version_bytes),
        largest,
        activity,
    }))
}

fn view(u: User) -> ApiResult<AdminUserView> {
    Ok(AdminUserView {
        id: u.id.parse().map_err(ApiError::internal)?,
        email: u.email,
        display_name: u.display_name,
        is_admin: u.is_admin,
        disabled: u.disabled,
        quota_bytes: bytes(u.quota_bytes),
        used_bytes: bytes(u.used_bytes),
        pending_bytes: bytes(u.pending_bytes),
        created_at: u.created_at,
        last_login_at: u.last_login_at,
    })
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// `next_after` of the previous page.
    after: Option<String>,
    /// Page size, 1–500 (default 50).
    limit: Option<i64>,
}

/// All users, paged by id.
#[utoipa::path(
    get,
    path = "/api/v1/admin/users",
    tag = "admin",
    security(("session" = [])),
    params(ListQuery),
    responses(
        (status = 200, description = "One page of users.", body = AdminUserPage),
        (status = 400, description = "`invalid_query`: malformed query or `limit` out of range.",
            body = ErrorBody),
        (status = 403, description = "`session_required`: bearer tokens are not accepted; `forbidden`: admin \
            role required; `account_disabled`.", body = ErrorBody),
    ),
)]
pub async fn list_users(
    State(state): State<AppState>,
    _admin: AdminUser,
    q: Result<Query<ListQuery>, QueryRejection>,
) -> ApiResult<Json<AdminUserPage>> {
    let Query(q) = q.map_err(|e| ApiError::bad_request("invalid_query", e.body_text()))?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("limit must be between 1 and {MAX_LIMIT}"),
        ));
    }
    let mut conn = state.db().read().await.map_err(ApiError::internal)?;
    let mut rows = users::list(&mut conn, q.after.as_deref(), limit + 1)
        .await
        .map_err(ApiError::internal)?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let users = rows.into_iter().map(view).collect::<ApiResult<Vec<_>>>()?;
    let next_after = if more {
        users.last().map(|u| u.id)
    } else {
        None
    };
    Ok(Json(AdminUserPage { users, next_after }))
}

/// Sets a user's quota and/or disabled flag (disabling also ends the user's sessions).
#[utoipa::path(
    patch,
    path = "/api/v1/admin/users/{id}",
    tag = "admin",
    security(("session" = [], "csrf" = [])),
    params(("id" = uuid::Uuid, Path, description = "User id.")),
    request_body = UpdateUser,
    responses(
        (status = 200, description = "The updated user.", body = AdminUserView),
        (status = 400, description = "`invalid_body`: malformed JSON body.", body = ErrorBody),
        (status = 403, description = "`session_required`: bearer tokens are not accepted; `forbidden`: admin \
            role required; `csrf`; `account_disabled`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such user.", body = ErrorBody),
        (status = 409, description = "`cannot_disable_self`: admins cannot disable their own account.",
            body = ErrorBody),
        (status = 422, description = "`invalid_quota`: `quota_bytes` is too large.", body = ErrorBody),
    ),
)]
pub async fn update_user(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    body: Result<Json<UpdateUser>, JsonRejection>,
) -> ApiResult<Json<AdminUserView>> {
    let Json(req) = body.map_err(|e| ApiError::bad_request("invalid_body", e.body_text()))?;
    if req.disabled == Some(true) && id == admin.user_id {
        return Err(ApiError::conflict(
            "cannot_disable_self",
            "admins cannot disable their own account",
        ));
    }
    let quota = req
        .quota_bytes
        .map(|q| {
            i64::try_from(q).map_err(|_| {
                ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_quota",
                    "quota_bytes is too large",
                )
            })
        })
        .transpose()?;
    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    if users::get(&mut tx, &id)
        .await
        .map_err(ApiError::internal)?
        .is_none()
    {
        return Err(ApiError::not_found());
    }
    if let Some(q) = quota {
        users::set_quota(&mut tx, &id, q)
            .await
            .map_err(ApiError::internal)?;
    }
    if let Some(d) = req.disabled {
        users::set_disabled(&mut tx, &id, d)
            .await
            .map_err(ApiError::internal)?;
        if d {
            sessions::delete_for_user(&mut tx, &id)
                .await
                .map_err(ApiError::internal)?;
        }
    }
    let u = users::get(&mut tx, &id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(ApiError::not_found)?;
    tx.commit().await.map_err(ApiError::internal)?;
    tracing::info!(admin = %admin.user_id, user = %id, quota = ?req.quota_bytes, disabled = ?req.disabled, "admin updated user");
    Ok(Json(view(u)?))
}
