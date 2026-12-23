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
use crate::openapi::ErrorBody;
use crate::state::AppState;

/// Maximum number of labels in one view query.
const MAX_VIEW_LABELS: usize = 100;

/// `GET /labels` → `{"items": [LabelSnapshot]}` ordered by name key.
#[utoipa::path(
    get,
    path = "/api/v1/labels",
    operation_id = "list_labels",
    tag = "labels",
    security(("bearer" = []), ("session" = [])),
    responses((status = 200, description = "All the caller's labels, ordered by name key.",
        body = ItemList<LabelSnapshot>)),
)]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<ItemList<LabelSnapshot>>> {
    let items = state.drive().list_labels(user_id(&auth)?).await?;
    Ok(Json(ItemList { items }))
}

/// `POST /labels {name, color?}` → 201 `LabelSnapshot`.
#[utoipa::path(
    post,
    path = "/api/v1/labels",
    operation_id = "create_label",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = CreateLabel,
    responses(
        (status = 201, description = "Label created.", body = LabelSnapshot),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`name_conflict`: a label with this name exists.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body or color; `invalid_name`.",
            body = ErrorBody),
    ),
)]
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
#[utoipa::path(
    patch,
    path = "/api/v1/labels/{id}",
    operation_id = "update_label",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Label id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = UpdateLabel,
    responses(
        (status = 200, description = "The updated label.", body = LabelSnapshot),
        (status = 404, description = "`not_found`: no such label of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`name_conflict`: a label with this name exists.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body or color; `invalid_name`.",
            body = ErrorBody),
    ),
)]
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
#[utoipa::path(
    delete,
    path = "/api/v1/labels/{id}",
    operation_id = "delete_label",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Label id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    responses(
        (status = 204, description = "Label deleted; its assignments are removed, nodes are untouched."),
        (status = 404, description = "`not_found`: no such label of the caller.", body = ErrorBody),
    ),
)]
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
#[utoipa::path(
    put,
    path = "/api/v1/nodes/{id}/labels",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Node id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = SetLabels,
    responses(
        (status = 200, description = "The node with its new label set.", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 404, description = "`not_found`: no such node or label of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`node_trashed`.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body.", body = ErrorBody),
    ),
)]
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
#[utoipa::path(
    post,
    path = "/api/v1/nodes/{id}/labels/{label_id}",
    operation_id = "assign_label",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Node id."),
        ("label_id" = uuid::Uuid, Path, description = "Label id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    responses(
        (status = 200, description = "The node (assigning an assigned label is a no-op).", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 404, description = "`not_found`: no such node or label of the caller.", body = ErrorBody),
        (status = 409, description = "`node_trashed`.", body = ErrorBody),
    ),
)]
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
#[utoipa::path(
    delete,
    path = "/api/v1/nodes/{id}/labels/{label_id}",
    operation_id = "unassign_label",
    tag = "labels",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Node id."),
        ("label_id" = uuid::Uuid, Path, description = "Label id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    responses(
        (status = 200, description = "The node (removing an unassigned label is a no-op).", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 404, description = "`not_found`: no such node or label of the caller.", body = ErrorBody),
        (status = 409, description = "`node_trashed`.", body = ErrorBody),
    ),
)]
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

/// Comma-separated label ids of a view or search query (empty entries ignored). Malformed ids → 404 (as
/// unknown ones); more than [`MAX_VIEW_LABELS`] → 400 `invalid_query`.
pub(crate) fn label_ids(s: &str) -> ApiResult<Vec<LabelId>> {
    let labels = s
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(path_id)
        .collect::<ApiResult<Vec<LabelId>>>()?;
    if labels.len() > MAX_VIEW_LABELS {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("at most {MAX_VIEW_LABELS} labels per query"),
        ));
    }
    Ok(labels)
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ViewQuery {
    /// Comma-separated label ids (1–100).
    #[serde(default)]
    labels: String,
    /// `all`: nodes carrying every label; `any`: nodes carrying at least one.
    #[serde(default)]
    #[param(inline)]
    mode: LabelViewMode,
    /// `next` of the previous page.
    cursor: Option<String>,
    /// Page size, clamped to 1–1000 (default 200).
    limit: Option<u32>,
}

/// `GET /labels/view?labels=<id>,<id>&mode=all|any&cursor&limit` → `Page<NodeSnapshot>` (live nodes only).
/// Unknown, foreign or malformed label ids → 404; no labels → 422 `invalid_request`.
#[utoipa::path(
    get,
    path = "/api/v1/labels/view",
    operation_id = "label_view",
    tag = "labels",
    security(("bearer" = []), ("session" = [])),
    params(ViewQuery),
    responses(
        (status = 200, description = "One page of live nodes matching the labels.", body = Page<NodeSnapshot>),
        (status = 400, description = "`invalid_query`: malformed query or more than 100 labels; \
            `invalid_cursor`.", body = ErrorBody),
        (status = 404, description = "`not_found`: unknown, foreign or malformed label id.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: no labels given.", body = ErrorBody),
    ),
)]
pub async fn view(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<ViewQuery>, QueryRejection>,
) -> ApiResult<Json<Page<NodeSnapshot>>> {
    let q = query(q)?;
    let labels = label_ids(&q.labels)?;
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
