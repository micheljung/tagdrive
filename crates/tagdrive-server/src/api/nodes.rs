//! Node routes (plan §3.4): `GET /nodes/root`, `GET /nodes/{id}`, `GET /nodes/{id}/children`, `GET /nodes/{id}/path`,
//! `GET /tree`, `POST /folders`, `PATCH /nodes/{id}` (`If-Match`), `DELETE /nodes/{id}` (→ trash).
//!
//! Every single-node response carries `ETag: "<version>"`; the same value is accepted as `If-Match`.

use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::{CreateFolder, ItemList, NodeSnapshot, Page, UpdateNode};
use tagdrive_core::NodeId;

use super::{caller, idempotency_key, path_id, user_id, SMALL_JSON_MAX};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::read_json;
use crate::openapi::{Binary, ErrorBody};
use crate::state::AppState;

/// Default page size of listings.
pub(crate) const DEFAULT_PAGE: u32 = 200;

/// `?cursor=<next>&limit=<n>` of paged listings (limit clamped to 1..=1000 by the service).
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// `next` of the previous page.
    pub cursor: Option<String>,
    /// Page size, clamped to 1–1000 (default 200).
    pub limit: Option<u32>,
}

impl PageQuery {
    pub(crate) fn limit(&self) -> u32 {
        self.limit.unwrap_or(DEFAULT_PAGE)
    }
}

/// Query string → `T`; malformed → 400 `invalid_query`.
pub(crate) fn query<T>(q: Result<Query<T>, QueryRejection>) -> ApiResult<T> {
    q.map(|Query(v)| v)
        .map_err(|e| ApiError::bad_request("invalid_query", e.body_text()))
}

/// A node response with `ETag: "<version>"`.
pub(crate) fn node_response(status: StatusCode, n: NodeSnapshot) -> Response {
    let etag = HeaderValue::from_str(&format!("\"{}\"", n.version))
        .expect("a quoted integer is a valid header value");
    (status, [(header::ETAG, etag)], Json(n)).into_response()
}

/// `If-Match: "<version>"` (quotes optional; `*` = no precondition). Anything else → 400 `invalid_if_match`.
pub(crate) fn if_match(headers: &HeaderMap) -> ApiResult<Option<i64>> {
    let Some(v) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let bad = || ApiError::bad_request("invalid_if_match", "If-Match must be \"<version>\"");
    let s = v.to_str().map_err(|_| bad())?.trim();
    if s == "*" {
        return Ok(None);
    }
    let s = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
    s.parse::<i64>().map(Some).map_err(|_| bad())
}

/// The caller's root folder (created on first access).
#[utoipa::path(
    get,
    path = "/api/v1/nodes/root",
    operation_id = "root_node",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    responses(
        (status = 200, description = "The root folder.", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
    ),
)]
pub async fn root(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Response> {
    let n = state.drive().ensure_root(user_id(&auth)?).await?;
    Ok(node_response(StatusCode::OK, n))
}

/// One node (live or trashed) owned by the caller; anything else → 404.
#[utoipa::path(
    get,
    path = "/api/v1/nodes/{id}",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Node id.")),
    responses(
        (status = 200, description = "The node.", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 404, description = "`not_found`: no such node of the caller.", body = ErrorBody),
    ),
)]
pub async fn get_node(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let n = state
        .drive()
        .get_node(user_id(&auth)?, path_id(&id)?)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `GET /nodes/{id}/children?cursor&limit` → `Page<NodeSnapshot>` (live children by name key).
#[utoipa::path(
    get,
    path = "/api/v1/nodes/{id}/children",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Folder id."), PageQuery),
    responses(
        (status = 200, description = "One page of live children, ordered by name key.",
            body = Page<NodeSnapshot>),
        (status = 400, description = "`invalid_query`; `invalid_cursor`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such node of the caller.", body = ErrorBody),
        (status = 409, description = "`not_a_folder`.", body = ErrorBody),
    ),
)]
pub async fn children(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    q: Result<Query<PageQuery>, QueryRejection>,
) -> ApiResult<Json<Page<NodeSnapshot>>> {
    let id: NodeId = path_id(&id)?;
    let q = query(q)?;
    Ok(Json(
        state
            .drive()
            .children(user_id(&auth)?, id, q.cursor.as_deref(), q.limit())
            .await?,
    ))
}

/// `GET /nodes/{id}/path` → `{"items": [root, …, node]}`.
#[utoipa::path(
    get,
    path = "/api/v1/nodes/{id}/path",
    operation_id = "node_path",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Node id.")),
    responses(
        (status = 200, description = "Ancestors from the root down to the node itself.",
            body = ItemList<NodeSnapshot>),
        (status = 404, description = "`not_found`: no such node of the caller.", body = ErrorBody),
    ),
)]
pub async fn path(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<ItemList<NodeSnapshot>>> {
    let items = state.drive().path(user_id(&auth)?, path_id(&id)?).await?;
    Ok(Json(ItemList { items }))
}

/// `GET /tree?cursor&limit` → `Page<NodeSnapshot>` of all nodes (incl. root and trashed), by id.
#[utoipa::path(
    get,
    path = "/api/v1/tree",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(PageQuery),
    responses(
        (status = 200, description = "One page of all the caller's nodes (root and trashed included), by id.",
            body = Page<NodeSnapshot>),
        (status = 400, description = "`invalid_query`; `invalid_cursor`.", body = ErrorBody),
    ),
)]
pub async fn tree(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<PageQuery>, QueryRejection>,
) -> ApiResult<Json<Page<NodeSnapshot>>> {
    let q = query(q)?;
    Ok(Json(
        state
            .drive()
            .tree(user_id(&auth)?, q.cursor.as_deref(), q.limit())
            .await?,
    ))
}

/// `POST /folders` (`Idempotency-Key` supported) → 201 `NodeSnapshot`.
#[utoipa::path(
    post,
    path = "/api/v1/folders",
    tag = "nodes",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("Idempotency-Key" = Option<String>, Header,
            description = "Replays the stored response for a repeated request (24 h)."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = CreateFolder,
    responses(
        (status = 201, description = "Folder created.", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 404, description = "`not_found`: no such parent of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`name_conflict` (`on_conflict=fail`); `parent_trashed`; `not_a_folder`; \
            `max_depth_exceeded`.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body; `invalid_name`; \
            `idempotency_key_reused`: same key, different request.", body = ErrorBody),
        (status = 507, description = "`node_limit_exceeded`.", body = ErrorBody),
    ),
)]
pub async fn create_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (req, _permit): (CreateFolder, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    let idem = idempotency_key(&headers, &req)?;
    let n = state
        .drive()
        .create_folder(&caller(&auth, &headers)?, &req, idem.as_ref())
        .await?;
    Ok(node_response(StatusCode::CREATED, n))
}

/// `PATCH /nodes/{id}` (rename/move; optional `If-Match`, stale → 412 + `current_version`) → `NodeSnapshot`.
#[utoipa::path(
    patch,
    path = "/api/v1/nodes/{id}",
    tag = "nodes",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Node id."),
        ("If-Match" = Option<String>, Header, description = "`\"<version>\"` (ETag) or `*`."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = UpdateNode,
    responses(
        (status = 200, description = "The renamed and/or moved node.", body = NodeSnapshot,
            headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 400, description = "`invalid_if_match`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such node (or target parent) of the caller.",
            body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`name_conflict`; `node_trashed`; `parent_trashed`; `not_a_folder`; \
            `cycle`; `root_immutable`; `max_depth_exceeded`.", body = ErrorBody),
        (status = 412, description = "`precondition_failed`: stale `If-Match` (details: `current_version`).",
            body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body; `invalid_name`.", body = ErrorBody),
    ),
)]
pub async fn update_node(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let id: NodeId = path_id(&id)?;
    let expected = if_match(&headers)?;
    let (req, _permit): (UpdateNode, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    let n = state
        .drive()
        .update_node(&caller(&auth, &headers)?, id, &req, expected)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `DELETE /nodes/{id}` (optional `If-Match`): move to the trash → `NodeSnapshot` of the trashed node.
#[utoipa::path(
    delete,
    path = "/api/v1/nodes/{id}",
    tag = "nodes",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Node id."),
        ("If-Match" = Option<String>, Header, description = "`\"<version>\"` (ETag) or `*`."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    responses(
        (status = 200, description = "The node, now in the trash (with everything under it).",
            body = NodeSnapshot, headers(("ETag" = String, description = "`\"<version>\"`"))),
        (status = 400, description = "`invalid_if_match`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such node of the caller.", body = ErrorBody),
        (status = 409, description = "`node_trashed`: already in the trash; `root_immutable`.", body = ErrorBody),
        (status = 412, description = "`precondition_failed`: stale `If-Match` (details: `current_version`).",
            body = ErrorBody),
    ),
)]
pub async fn delete_node(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let id: NodeId = path_id(&id)?;
    let expected = if_match(&headers)?;
    let n = state
        .drive()
        .trash_node(&caller(&auth, &headers)?, id, expected)
        .await?;
    Ok(node_response(StatusCode::OK, n))
}

/// `GET /nodes/{id}/archive`: the folder and everything live below it as a streamed ZIP.
#[utoipa::path(
    get,
    path = "/api/v1/nodes/{id}/archive",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Folder id.")),
    responses(
        (status = 200, description = "ZIP64 archive (stored entries), streamed.", body = Binary,
            content_type = "application/zip",
            headers(("Content-Disposition" = String, description = "`attachment; filename=<folder>.zip`"))),
        (status = 404, description = "`not_found`: no such node of the caller.", body = ErrorBody),
        (status = 409, description = "`not_a_folder`.", body = ErrorBody),
    ),
)]
pub async fn archive(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let plan = state
        .storage()
        .archive_plan(user_id(&auth)?, path_id(&id)?)
        .await?;
    let disposition = super::files::content_disposition(&format!("{}.zip", plan.name));
    let mut h = HeaderMap::new();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(ApiError::internal)?,
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    let body = Body::from_stream(state.storage().archive_stream(plan));
    Ok((StatusCode::OK, h, body).into_response())
}
