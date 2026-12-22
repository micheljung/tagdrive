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
