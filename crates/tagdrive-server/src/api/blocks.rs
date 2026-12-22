//! Block protocol (plan §3.4/§3.5): `POST /blocks/check`, `PUT /blocks/{hash}`, `GET /blocks/{hash}`.
//!
//! Upload bodies are streamed straight into the block store (never buffered; `scripts/check-no-buffering.sh`).

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use tagdrive_core::api::files::MAX_CHECK_HASHES;
use tagdrive_core::api::{CheckBlocks, CheckBlocksResult, PutBlockResult};
use tagdrive_core::BlockHash;
use tokio_util::io::ReaderStream;

use super::{body_reader, content_length};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::read_json;
use crate::state::AppState;

/// Streaming buffer for block downloads.
const STREAM_BUF: usize = 64 * 1024;

fn parse_hash(s: &str) -> ApiResult<BlockHash> {
    s.parse()
        .map_err(|_| ApiError::bad_request("invalid_hash", "expected 64 hex characters"))
}

/// `POST /blocks/check {hashes}` → `{missing}` (only hashes the caller does not possess).
pub async fn check(
    State(state): State<AppState>,
    auth: AuthUser,
    body: Body,
) -> ApiResult<Json<CheckBlocksResult>> {
    let max = state.config().limits.check_body_max_bytes;
    let (req, _permit): (CheckBlocks, _) = read_json(state.limits(), body, max).await?;
    if req.hashes.len() > MAX_CHECK_HASHES {
        return Err(ApiError::payload_too_large(format!(
            "at most {MAX_CHECK_HASHES} hashes per request"
        )));
    }
    let missing = state
        .storage()
        .check_blocks(&auth.user_id, &req.hashes)
        .await?;
    Ok(Json(CheckBlocksResult { missing }))
}

/// `PUT /blocks/{hash}` (`Content-Length` ≤ 4 MiB required). Always `200 {"hash","size"}` on success.
pub async fn put_block(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hash): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<PutBlockResult>> {
    let hash = parse_hash(&hash)?;
    let len = content_length(&headers)?;
    let (reader, timed_out) = body_reader(state.limits(), body);
    let r = state
        .storage()
        .put_block(&auth.user_id, hash, len, reader)
        .await
        .map_err(|e| timed_out.map(e))?;
    Ok(Json(r))
}

/// `GET /blocks/{hash}`: owner-only (possession), streamed.
pub async fn get_block(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hash): Path<String>,
) -> ApiResult<Response> {
    let hash = parse_hash(&hash).map_err(|_| ApiError::not_found())?;
    let (file, size) = state.storage().open_block(&auth.user_id, &hash).await?;
    let body = Body::from_stream(ReaderStream::with_capacity(file, STREAM_BUF));
    Ok((
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_LENGTH, HeaderValue::from(size)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            ),
        ],
        body,
    )
        .into_response())
}
