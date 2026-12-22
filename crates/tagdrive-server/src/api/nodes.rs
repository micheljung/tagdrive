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
use crate::state::AppState;

/// Default page size of listings.
pub(crate) const DEFAULT_PAGE: u32 = 200;

/// `?cursor=<next>&limit=<n>` of paged listings (limit clamped to 1..=1000 by the service).
#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub cursor: Option<String>,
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
pub async fn root(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Response> {
    let n = state.drive().ensure_root(user_id(&auth)?).await?;
    Ok(node_response(StatusCode::OK, n))
}

/// One node (live or trashed) owned by the caller; anything else → 404.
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
pub async fn path(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<ItemList<NodeSnapshot>>> {
    let items = state.drive().path(user_id(&auth)?, path_id(&id)?).await?;
    Ok(Json(ItemList { items }))
}

/// `GET /tree?cursor&limit` → `Page<NodeSnapshot>` of all nodes (incl. root and trashed), by id.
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
