//! `GET /nodes/root` and `GET /nodes/{id}` (thin over the drive service; the remaining node routes are M4b).

use axum::extract::{Path, State};
use axum::Json;
use tagdrive_core::api::NodeSnapshot;

use super::{path_id, user_id};
use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::state::AppState;

/// The caller's root folder (created on first access).
pub async fn root(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<NodeSnapshot>> {
    Ok(Json(state.drive().ensure_root(user_id(&auth)?).await?))
}

/// One node (live or trashed) owned by the caller; anything else → 404.
pub async fn get_node(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<NodeSnapshot>> {
    Ok(Json(
        state
            .drive()
            .get_node(user_id(&auth)?, path_id(&id)?)
            .await?,
    ))
}
