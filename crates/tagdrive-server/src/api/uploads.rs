//! Upload sessions (plan §3.7): `POST /uploads`, `HEAD`/`GET`/`PATCH`/`DELETE /uploads/{id}`,
//! `POST /uploads/{id}/complete` (202 + status; poll `GET /uploads/{id}`).
//!
//! `PATCH` bodies are streamed into the staging file (never buffered; `scripts/check-no-buffering.sh`).

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use tagdrive_core::api::uploads::{UPLOAD_LENGTH_HEADER, UPLOAD_OFFSET_HEADER};
use tagdrive_core::api::{CreateUpload, UploadStatus};
use tagdrive_core::UploadId;

use super::{
    body_reader, caller, content_length, idempotency_key, path_id, user_id, SMALL_JSON_MAX,
};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::read_json;
use crate::openapi::{Binary, ErrorBody};
use crate::state::AppState;

fn offset_headers(received: u64, declared: Option<u64>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(UPLOAD_OFFSET_HEADER, HeaderValue::from(received));
    if let Some(d) = declared {
        h.insert(UPLOAD_LENGTH_HEADER, HeaderValue::from(d));
    }
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h
}

/// `POST /uploads` (`Idempotency-Key` supported): 201 + status.
#[utoipa::path(
    post,
    path = "/api/v1/uploads",
    operation_id = "create_upload",
    tag = "uploads",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("Idempotency-Key" = Option<String>, Header,
            description = "Replays the stored response for a repeated request (24 h)."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = CreateUpload,
    responses(
        (status = 201, description = "Session created (`receiving`).", body = UploadStatus),
        (status = 404, description = "`not_found`: no such parent or target of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`name_conflict`; `revision_conflict` (details: `current_revision_id`); \
            `node_trashed`; `parent_trashed`; `not_a_file`; `not_a_folder`.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`: body or declared size too large.", body = ErrorBody),
        (status = 422, description = "`invalid_request`; `invalid_name`; `idempotency_key_reused`.",
            body = ErrorBody),
        (status = 429, description = "`too_many_uploads`: too many open sessions.", body = ErrorBody),
        (status = 507, description = "`quota_exceeded`; `upload_staging_limit`.", body = ErrorBody),
    ),
)]
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (req, _permit): (CreateUpload, _) = read_json(state.limits(), body, SMALL_JSON_MAX).await?;
    let idem = idempotency_key(&headers, &req)?;
    let out = state
        .storage()
        .create_upload(&caller(&auth, &headers)?, &req, idem.as_ref())
        .await?;
    let status = StatusCode::from_u16(out.status).unwrap_or(StatusCode::CREATED);
    Ok((status, Json(out.value)).into_response())
}

/// `GET /uploads/{id}`: status and result.
#[utoipa::path(
    get,
    path = "/api/v1/uploads/{id}",
    operation_id = "upload_status",
    tag = "uploads",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Upload session id.")),
    responses(
        (status = 200, description = "Session status; `result_*` are set once `committed`.", body = UploadStatus),
        (status = 404, description = "`not_found`: no such session of the caller.", body = ErrorBody),
    ),
)]
pub async fn status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<UploadStatus>> {
    Ok(Json(
        state
            .storage()
            .upload_status(user_id(&auth)?, path_id(&id)?)
            .await?,
    ))
}

/// `HEAD /uploads/{id}`: `Upload-Offset` (durable `received_bytes`) and `Upload-Length`.
#[utoipa::path(
    head,
    path = "/api/v1/uploads/{id}",
    operation_id = "upload_offset",
    tag = "uploads",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "Upload session id.")),
    responses(
        (status = 200, description = "Resume position.", headers(
            ("Upload-Offset" = u64, description = "Durably received bytes; the next `PATCH` starts here."),
            ("Upload-Length" = u64, description = "Declared size."),
        )),
        (status = 404, description = "No such session of the caller (no body)."),
    ),
)]
pub async fn head(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let s = state
        .storage()
        .upload_status(user_id(&auth)?, path_id(&id)?)
        .await?;
    Ok((
        StatusCode::OK,
        offset_headers(s.received_bytes, Some(s.declared_size)),
    )
        .into_response())
}

/// `PATCH /uploads/{id}` with `Upload-Offset`: append the streamed body; 204 + new `Upload-Offset`.
#[utoipa::path(
    patch,
    path = "/api/v1/uploads/{id}",
    operation_id = "append_upload",
    tag = "uploads",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Upload session id."),
        ("Upload-Offset" = u64, Header, description = "Byte offset of this body; must equal the durable offset."),
        ("Content-Length" = Option<u64>, Header, description = "Length of this chunk."),
    ),
    request_body(content = Binary, content_type = "application/octet-stream",
        description = "The next bytes of the file."),
    responses(
        (status = 204, description = "Appended.", headers(
            ("Upload-Offset" = u64, description = "New durable offset."),
        )),
        (status = 400, description = "`upload_offset_required`; `bad_content_length`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such session of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`offset_mismatch` (details: current offset); `upload_busy`: another \
            request is appending; `upload_not_receiving`.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`: beyond the declared size or the chunk limit.",
            body = ErrorBody),
        (status = 422, description = "`invalid_request`.", body = ErrorBody),
    ),
)]
pub async fn append(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let id: UploadId = path_id(&id)?;
    let offset = headers
        .get(UPLOAD_OFFSET_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .ok_or_else(|| {
            ApiError::bad_request("upload_offset_required", "Upload-Offset header required")
        })?;
    let len = content_length(&headers)?;
    let (reader, timed_out) = body_reader(state.limits(), body);
    let received = state
        .storage()
        .append_upload(user_id(&auth)?, id, offset, len, reader)
        .await
        .map_err(|e| timed_out.map(e))?;
    Ok((StatusCode::NO_CONTENT, offset_headers(received, None)).into_response())
}

/// `POST /uploads/{id}/complete`: 202 + status (`processing`, or the current state if already finished).
#[utoipa::path(
    post,
    path = "/api/v1/uploads/{id}/complete",
    operation_id = "complete_upload",
    tag = "uploads",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "Upload session id."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    responses(
        (status = 202, description = "Processing started (or the final state if already finished); poll \
            `GET /uploads/{id}`.", body = UploadStatus),
        (status = 404, description = "`not_found`: no such session of the caller.", body = ErrorBody),
        (status = 409, description = "`upload_incomplete` (details: received and declared size); \
            `upload_busy`; `upload_not_receiving`; `revision_conflict`; `node_trashed`.", body = ErrorBody),
        (status = 422, description = "`size_mismatch`.", body = ErrorBody),
    ),
)]
pub async fn complete(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let s = state
        .storage()
        .complete_upload(&caller(&auth, &headers)?, path_id(&id)?)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(s)).into_response())
}

/// `DELETE /uploads/{id}`: abort (`processing` → 409). 204.
#[utoipa::path(
    delete,
    path = "/api/v1/uploads/{id}",
    operation_id = "delete_upload",
    tag = "uploads",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(("id" = uuid::Uuid, Path, description = "Upload session id.")),
    responses(
        (status = 204, description = "Session aborted and its staged data released."),
        (status = 404, description = "`not_found`: no such session of the caller.", body = ErrorBody),
        (status = 409, description = "`upload_processing`: completion is running; `upload_busy`.",
            body = ErrorBody),
    ),
)]
pub async fn delete(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    state
        .storage()
        .delete_upload(user_id(&auth)?, path_id(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
