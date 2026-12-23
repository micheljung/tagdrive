//! HTTP API. `/healthz` and `/readyz` live at the root; everything else under `/api/v1`.

pub mod admin;
pub mod blocks;
pub mod changes;
pub mod files;
pub mod health;
pub mod labels;
pub mod me;
pub mod nodes;
pub mod search;
pub mod tokens;
pub mod trash;
pub mod uploads;

use std::str::FromStr;

use axum::body::Body;
use axum::http::{header, HeaderMap};
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use futures_util::TryStreamExt as _;
use serde::Serialize;
use tokio::io::AsyncRead;
use tokio_util::io::StreamReader;

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::{IdleTimeout, Limits, TimedOut};
use crate::service::{Caller, IdempotencyKey};
use crate::state::AppState;

/// Client id header recorded as `origin` on change events.
pub const CLIENT_ID_HEADER: &str = "x-tagdrive-client-id";
/// Idempotency key header of mutating POSTs.
pub const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
/// Maximum accepted client id length.
const MAX_CLIENT_ID: usize = 128;
/// Body limit of small JSON requests (`POST /uploads`).
pub(crate) const SMALL_JSON_MAX: u64 = 64 * 1024;

/// Routes mounted under `/api/v1`. Later milestones merge their routers here (nodes, labels, blocks, files, uploads,
/// changes, me, admin, tokens, openapi).
pub fn v1_router() -> Router<AppState> {
    Router::new()
        .merge(auth_routes())
        .merge(storage_routes())
        .merge(drive_routes())
        .route("/openapi.json", get(crate::openapi::serve))
        .fallback(|| async { ApiError::not_found() })
}

/// `me`, personal access tokens and admin routes (M3).
fn auth_routes() -> Router<AppState> {
    Router::new()
        .route("/me", get(me::get_me))
        .route("/tokens", get(tokens::list).post(tokens::create))
        .route("/tokens/{id}", delete(tokens::revoke))
        .route("/admin/overview", get(admin::overview))
        .route("/admin/users", get(admin::list_users))
        .route("/admin/users/{id}", patch(admin::update_user))
}

/// Nodes, search, labels, trash and the change feed (M4b).
fn drive_routes() -> Router<AppState> {
    Router::new()
        .route("/nodes/root", get(nodes::root))
        .route(
            "/nodes/{id}",
            get(nodes::get_node)
                .patch(nodes::update_node)
                .delete(nodes::delete_node),
        )
        .route("/nodes/{id}/children", get(nodes::children))
        .route("/nodes/{id}/path", get(nodes::path))
        .route("/nodes/{id}/archive", get(nodes::archive))
        .route("/nodes/{id}/labels", put(labels::set_node_labels))
        .route(
            "/nodes/{id}/labels/{label_id}",
            post(labels::assign).delete(labels::unassign),
        )
        .route("/tree", get(nodes::tree))
        .route("/search", get(search::search))
        .route("/folders", post(nodes::create_folder))
        .route("/labels", get(labels::list).post(labels::create))
        .route("/labels/view", get(labels::view))
        .route("/labels/{id}", patch(labels::update).delete(labels::delete))
        .route("/trash", get(trash::list).delete(trash::empty))
        .route("/trash/{id}", delete(trash::purge))
        .route("/trash/{id}/restore", post(trash::restore))
        .route("/changes/cursor", get(changes::cursor))
        .route("/changes", get(changes::list))
}

/// Blocks, files and upload sessions.
fn storage_routes() -> Router<AppState> {
    Router::new()
        .route("/blocks/check", post(blocks::check))
        .route(
            "/blocks/{hash}",
            put(blocks::put_block).get(blocks::get_block),
        )
        .route("/files", post(files::create_file))
        .route("/files/{id}/revisions", post(files::create_revision))
        .route("/files/{id}/manifest", get(files::manifest))
        .route("/files/{id}/content", get(files::content))
        .route("/uploads", post(uploads::create))
        .route(
            "/uploads/{id}",
            get(uploads::status)
                .head(uploads::head)
                .patch(uploads::append)
                .delete(uploads::delete),
        )
        .route("/uploads/{id}/complete", post(uploads::complete))
}

/// The request's [`Caller`]: authenticated user plus `X-TagDrive-Client-Id` (ignored unless 1–128 visible ASCII).
pub(crate) fn caller(auth: &AuthUser, headers: &HeaderMap) -> ApiResult<Caller> {
    let user = parse_db_id(&auth.user_id)?;
    let c = Caller::new(user);
    Ok(
        match headers.get(CLIENT_ID_HEADER).and_then(|v| v.to_str().ok()) {
            Some(id)
                if !id.is_empty()
                    && id.len() <= MAX_CLIENT_ID
                    && id.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                c.with_origin(id)
            }
            _ => c,
        },
    )
}

/// The authenticated user's id.
pub(crate) fn user_id<T: FromStr>(auth: &AuthUser) -> ApiResult<T> {
    parse_db_id(&auth.user_id)
}

fn parse_db_id<T: FromStr>(s: &str) -> ApiResult<T> {
    s.parse()
        .map_err(|_| ApiError::internal(format!("malformed user id {s:?}")))
}

/// Path id → typed id; malformed ids are indistinguishable from missing resources (404).
pub(crate) fn path_id<T: FromStr>(s: &str) -> ApiResult<T> {
    s.parse().map_err(|_| ApiError::not_found())
}

/// `Idempotency-Key` (if sent) bound to `request` (route-specific identifying data + body).
pub(crate) fn idempotency_key(
    headers: &HeaderMap,
    request: &impl Serialize,
) -> ApiResult<Option<IdempotencyKey>> {
    match headers.get(IDEMPOTENCY_KEY_HEADER) {
        None => Ok(None),
        Some(v) => {
            let key = v.to_str().map_err(|_| {
                ApiError::new(
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_request",
                    "Idempotency-Key must be visible ASCII",
                )
            })?;
            Ok(Some(IdempotencyKey::for_request(key, request)?))
        }
    }
}

/// `Content-Length` as a number (None if absent; malformed → 400).
pub(crate) fn content_length(headers: &HeaderMap) -> ApiResult<Option<u64>> {
    headers
        .get(header::CONTENT_LENGTH)
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    ApiError::bad_request("bad_content_length", "invalid Content-Length")
                })
        })
        .transpose()
}

/// Streams a request body as `AsyncRead` (never buffered as a whole) that fails when no data arrives for
/// `limits.body_idle_timeout_secs`; the returned flag tells the handler to answer 408 `body_timeout`.
pub(crate) fn body_reader(
    limits: &Limits,
    body: Body,
) -> (impl AsyncRead + Unpin + Send + use<>, TimedOut) {
    IdleTimeout::new(
        StreamReader::new(body.into_data_stream().map_err(std::io::Error::other)),
        limits.body_idle_timeout(),
    )
}
