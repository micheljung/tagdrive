//! Admin endpoints (session-only, admin role): `GET /api/v1/admin/users`, `PATCH /api/v1/admin/users/{id}`.

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::admin::{AdminUserPage, AdminUserView, UpdateUser};
use tagdrive_db::sessions;
use tagdrive_db::users::{self, User};

use super::me::bytes;
use crate::auth::AdminUser;
use crate::error::{ApiError, ApiResult};
use crate::openapi::ErrorBody;
use crate::state::AppState;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;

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
