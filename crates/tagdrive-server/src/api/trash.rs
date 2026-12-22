//! Trash routes (plan §3.4, §3.11): `GET /trash`, `POST /trash/{id}/restore` (`Idempotency-Key`),
//! `DELETE /trash/{id}` (purge), `DELETE /trash` (empty).

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use tagdrive_core::api::{Deleted, NodeSnapshot, Page};
use tagdrive_core::NodeId;

use super::nodes::{node_response, query, PageQuery};
use super::{caller, idempotency_key, path_id, user_id};
use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::service::trash::ROUTE_RESTORE;
use crate::state::AppState;

/// `GET /trash?cursor&limit` → `Page<NodeSnapshot>` of trash roots ordered by trash time.
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<PageQuery>, QueryRejection>,
) -> ApiResult<Json<Page<NodeSnapshot>>> {
    let q = query(q)?;
    Ok(Json(
        state
            .drive()
            .list_trash(user_id(&auth)?, q.cursor.as_deref(), q.limit())
            .await?,
    ))
}

/// `POST /trash/{id}/restore` (`Idempotency-Key` supported) → `NodeSnapshot` of the restored root.
pub async fn restore(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let id: NodeId = path_id(&id)?;
    let idem = idempotency_key(&headers, &(ROUTE_RESTORE, id))?;
    let n = state
        .drive()
        .restore(&caller(&auth, &headers)?, id, idem.as_ref())
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `DELETE /trash/{id}`: purge one trash root (with everything under it) → `{"deleted": n}`.
pub async fn purge(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Deleted>> {
    let id: NodeId = path_id(&id)?;
    let deleted = state.drive().purge(&caller(&auth, &headers)?, id).await?;
    Ok(Json(Deleted { deleted }))
}

/// `DELETE /trash`: empty the trash → `{"deleted": n}`.
pub async fn empty(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Deleted>> {
    let deleted = state.drive().empty_trash(&caller(&auth, &headers)?).await?;
    Ok(Json(Deleted { deleted }))
}
