//! Label routes (plan §3.4): `GET/POST /labels`, `PATCH/DELETE /labels/{id}`, `PUT /nodes/{id}/labels`,
//! `POST/DELETE /nodes/{id}/labels/{label_id}`, `GET /labels/view?labels=<id>,<id>&mode=all|any`.

use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::{
    CreateLabel, ItemList, LabelSnapshot, LabelViewMode, NodeSnapshot, Page, SetLabels, UpdateLabel,
};
use tagdrive_core::{LabelId, NodeId};

use super::nodes::{node_response, query, DEFAULT_PAGE};
use super::{caller, path_id, user_id, SMALL_JSON_MAX};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::read_json;
use crate::state::AppState;

/// Maximum number of labels in one view query.
const MAX_VIEW_LABELS: usize = 100;

/// `GET /labels` → `{"items": [LabelSnapshot]}` ordered by name key.
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<ItemList<LabelSnapshot>>> {
    let items = state.drive().list_labels(user_id(&auth)?).await?;
    Ok(Json(ItemList { items }))
}

/// `POST /labels {name, color?}` → 201 `LabelSnapshot`.
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (req, _permit): (CreateLabel, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    let l = state
        .drive()
        .create_label(&caller(&auth, &headers)?, &req)
        .await?;
    Ok((StatusCode::CREATED, Json(l)).into_response())
}

/// `PATCH /labels/{id} {name?, color?}` → `LabelSnapshot`.
pub async fn update(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<LabelSnapshot>> {
    let id: LabelId = path_id(&id)?;
    let (req, _permit): (UpdateLabel, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    Ok(Json(
        state
            .drive()
            .update_label(&caller(&auth, &headers)?, id, &req)
            .await?,
    ))
}

/// `DELETE /labels/{id}` → 204 (assignments removed, nodes untouched).
pub async fn delete(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let id: LabelId = path_id(&id)?;
    state
        .drive()
        .delete_label(&caller(&auth, &headers)?, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /nodes/{id}/labels {"labels": [id…]}` → `NodeSnapshot` (replaces the node's label set).
pub async fn set_node_labels(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let id: NodeId = path_id(&id)?;
    let (req, _permit): (SetLabels, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    let n = state
        .drive()
        .set_labels(&caller(&auth, &headers)?, id, &req.labels)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `POST /nodes/{id}/labels/{label_id}` → `NodeSnapshot`.
pub async fn assign(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, label)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (id, label): (NodeId, LabelId) = (path_id(&id)?, path_id(&label)?);
    let n = state
        .drive()
        .assign_label(&caller(&auth, &headers)?, id, label)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `DELETE /nodes/{id}/labels/{label_id}` → `NodeSnapshot`.
pub async fn unassign(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, label)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (id, label): (NodeId, LabelId) = (path_id(&id)?, path_id(&label)?);
    let n = state
        .drive()
        .unassign_label(&caller(&auth, &headers)?, id, label)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

#[derive(Debug, Deserialize)]
pub struct ViewQuery {
    /// Comma-separated label ids.
    #[serde(default)]
    labels: String,
    #[serde(default)]
    mode: LabelViewMode,
    cursor: Option<String>,
    limit: Option<u32>,
}

/// `GET /labels/view?labels=<id>,<id>&mode=all|any&cursor&limit` → `Page<NodeSnapshot>` (live nodes only).
/// Unknown, foreign or malformed label ids → 404; no labels → 422 `invalid_request`.
pub async fn view(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<ViewQuery>, QueryRejection>,
) -> ApiResult<Json<Page<NodeSnapshot>>> {
    let q = query(q)?;
    let labels = q
        .labels
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(path_id)
        .collect::<ApiResult<Vec<LabelId>>>()?;
    if labels.len() > MAX_VIEW_LABELS {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("at most {MAX_VIEW_LABELS} labels per view"),
        ));
    }
    Ok(Json(
        state
            .drive()
            .label_view(
                user_id(&auth)?,
                &labels,
                q.mode,
                q.cursor.as_deref(),
                q.limit.unwrap_or(DEFAULT_PAGE),
            )
            .await?,
    ))
}
