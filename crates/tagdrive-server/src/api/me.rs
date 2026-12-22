//! `GET /api/v1/me`: the authenticated user (session or PAT) with quota and usage.

use axum::extract::State;
use axum::Json;
use tagdrive_core::api::me::Me;
use tagdrive_db::users;

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Non-negative DB counter as `u64`.
pub(crate) fn bytes(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// The authenticated user with quota and usage.
#[utoipa::path(
    get,
    path = "/api/v1/me",
    tag = "me",
    security(("bearer" = []), ("session" = [])),
    responses((status = 200, description = "The authenticated user.", body = Me)),
)]
pub async fn get_me(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<Me>> {
    let mut conn = state.db().read().await.map_err(ApiError::internal)?;
    let u = users::get(&mut conn, &auth.user_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(Me {
        id: u.id.parse().map_err(ApiError::internal)?,
        email: u.email,
        display_name: u.display_name,
        is_admin: u.is_admin,
        quota_bytes: bytes(u.quota_bytes),
        used_bytes: bytes(u.used_bytes),
        pending_bytes: bytes(u.pending_bytes),
    }))
}
