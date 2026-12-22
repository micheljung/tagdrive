//! Files (plan §3.4, §3.6, §3.8): `POST /files`, `POST /files/{id}/revisions`, `GET /files/{id}/manifest`,
//! `GET /files/{id}/content` (Range / If-Range, RFC 6266/5987 `Content-Disposition`, `nosniff`, CSP sandbox).

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::{CommitResult, CreateFile, CreateRevision, ManifestPage};
use tagdrive_core::NodeId;

use super::{caller, idempotency_key, path_id, user_id};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::limits::read_json;
use crate::openapi::{Binary, ErrorBody};
use crate::service::Idempotent;
use crate::state::AppState;

fn commit_response(out: Idempotent<CommitResult>) -> Response {
    let status = StatusCode::from_u16(out.status).unwrap_or(StatusCode::OK);
    (status, Json(out.value)).into_response()
}

/// `POST /files` (`Idempotency-Key` supported): 201 + `{node, revision_id}`.
#[utoipa::path(
    post,
    path = "/api/v1/files",
    tag = "files",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("Idempotency-Key" = Option<String>, Header,
            description = "Replays the stored response for a repeated request (24 h)."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = CreateFile,
    responses(
        (status = 200, description = "`on_conflict=overwrite`: new revision of the existing file.",
            body = CommitResult),
        (status = 201, description = "File created from the manifest.", body = CommitResult),
        (status = 404, description = "`not_found`: no such parent of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`missing_blocks` (details: `hashes`); `name_conflict`; \
            `revision_conflict` (details: `current_revision_id`); `parent_trashed`; `not_a_folder`; \
            `not_a_file`; `max_depth_exceeded`.", body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body or manifest; `invalid_name`; \
            `manifest_size_mismatch`; `size_mismatch`; `idempotency_key_reused`.", body = ErrorBody),
        (status = 503, description = "`busy`: too many large request bodies in flight; retry later.",
            body = ErrorBody),
        (status = 507, description = "`quota_exceeded`; `node_limit_exceeded`.", body = ErrorBody),
    ),
)]
pub async fn create_file(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let max = state.config().limits.commit_body_max_bytes;
    let (req, _permit): (CreateFile, _) = read_json(state.limits(), body, max).await?;
    let idem = idempotency_key(&headers, &req)?;
    let out = state
        .storage()
        .create_file(&caller(&auth, &headers)?, &req, idem.as_ref())
        .await?;
    Ok(commit_response(out))
}

/// `POST /files/{id}/revisions` (`Idempotency-Key` supported): 200 + `{node, revision_id}`.
#[utoipa::path(
    post,
    path = "/api/v1/files/{id}/revisions",
    tag = "files",
    security(("bearer" = []), ("session" = [], "csrf" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "File id."),
        ("Idempotency-Key" = Option<String>, Header,
            description = "Replays the stored response for a repeated request (24 h)."),
        ("X-TagDrive-Client-Id" = Option<String>, Header, description = "Recorded as the change event's origin."),
    ),
    request_body = CreateRevision,
    responses(
        (status = 200, description = "New current revision committed.", body = CommitResult),
        (status = 404, description = "`not_found`: no such file of the caller.", body = ErrorBody),
        (status = 408, description = "`body_timeout`.", body = ErrorBody),
        (status = 409, description = "`revision_conflict`: stale `base_revision_id` (details: \
            `current_revision_id`); `missing_blocks` (details: `hashes`); `node_trashed`; `not_a_file`.",
            body = ErrorBody),
        (status = 413, description = "`payload_too_large`.", body = ErrorBody),
        (status = 422, description = "`invalid_request`: malformed body or manifest; `manifest_size_mismatch`; \
            `size_mismatch`; `idempotency_key_reused`.", body = ErrorBody),
        (status = 503, description = "`busy`: too many large request bodies in flight; retry later.",
            body = ErrorBody),
        (status = 507, description = "`quota_exceeded`.", body = ErrorBody),
    ),
)]
pub async fn create_revision(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let id: NodeId = path_id(&id)?;
    let max = state.config().limits.commit_body_max_bytes;
    let (req, _permit): (CreateRevision, _) = read_json(state.limits(), body, max).await?;
    let idem = idempotency_key(&headers, &(id, &req))?;
    let out = state
        .storage()
        .create_revision(&caller(&auth, &headers)?, id, &req, idem.as_ref())
        .await?;
    Ok(commit_response(out))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ManifestQuery {
    /// Index of the first entry (default 0).
    #[serde(default)]
    from: u64,
    /// Maximum number of entries, at most 10000 (default 1000).
    #[serde(default = "default_manifest_limit")]
    limit: u32,
}

fn default_manifest_limit() -> u32 {
    1000
}

/// `GET /files/{id}/manifest?from=&limit=` (≤ 10000 entries per page).
#[utoipa::path(
    get,
    path = "/api/v1/files/{id}/manifest",
    tag = "files",
    security(("bearer" = []), ("session" = [])),
    params(("id" = uuid::Uuid, Path, description = "File id."), ManifestQuery),
    responses(
        (status = 200, description = "One page of the current revision's block list.", body = ManifestPage),
        (status = 404, description = "`not_found`: no such file of the caller.", body = ErrorBody),
        (status = 409, description = "`not_a_file`.", body = ErrorBody),
    ),
)]
pub async fn manifest(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(q): Query<ManifestQuery>,
) -> ApiResult<Json<ManifestPage>> {
    Ok(Json(
        state
            .storage()
            .manifest_page(user_id(&auth)?, path_id(&id)?, q.from, q.limit)
            .await?,
    ))
}

/// A parsed `Range` request against a file of known size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    /// No (usable) range: serve everything.
    Full,
    /// Half-open byte range `[start, end)`.
    Partial(u64, u64),
    /// 416.
    Unsatisfiable,
}

/// Parses a single `bytes=` range (`a-b`, `a-`, `-n`). Unknown units, multiple ranges and malformed values are
/// ignored (full response, RFC 9110 §14.2).
pub fn parse_range(value: Option<&str>, size: u64) -> RangeSpec {
    let Some(spec) = value.and_then(|v| v.trim().strip_prefix("bytes=")) else {
        return RangeSpec::Full;
    };
    if spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return RangeSpec::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let Ok(n) = b.parse::<u64>() else {
            return RangeSpec::Full;
        };
        if n == 0 || size == 0 {
            return RangeSpec::Unsatisfiable;
        }
        return RangeSpec::Partial(size - n.min(size), size);
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangeSpec::Full;
    };
    let end = if b.is_empty() {
        size
    } else {
        match b.parse::<u64>() {
            Ok(last) if last >= start => last.saturating_add(1).min(size),
            _ => return RangeSpec::Full,
        }
    };
    if start >= size {
        return RangeSpec::Unsatisfiable;
    }
    RangeSpec::Partial(start, end)
}

/// RFC 6266 attribute characters of RFC 5987 `attr-char` (left unencoded in `filename*`).
fn is_attr_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b)
}

/// `attachment; filename="<ASCII fallback>"; filename*=UTF-8''<percent-encoded>` (RFC 6266 / RFC 5987).
pub fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' && c != '%' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if fallback.trim().is_empty() {
        "download".to_owned()
    } else {
        fallback
    };
    let mut encoded = String::with_capacity(name.len() * 3);
    for b in name.bytes() {
        if is_attr_char(b) {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn header_value(s: &str) -> ApiResult<HeaderValue> {
    HeaderValue::from_str(s).map_err(ApiError::internal)
}

/// `GET /files/{id}/content`: snapshot of the current revision, streamed; `ETag` = revision id.
#[utoipa::path(
    get,
    path = "/api/v1/files/{id}/content",
    tag = "files",
    security(("bearer" = []), ("session" = [])),
    params(
        ("id" = uuid::Uuid, Path, description = "File id."),
        ("Range" = Option<String>, Header,
            description = "A single `bytes=a-b`, `bytes=a-` or `bytes=-n` range; anything else serves the whole file."),
        ("If-Range" = Option<String>, Header,
            description = "The `ETag`; on mismatch `Range` is ignored and the current revision is served."),
    ),
    responses(
        (status = 200, description = "The whole file.", body = Binary, content_type = "application/octet-stream",
            headers(
                ("ETag" = String, description = "`\"<revision id>\"`"),
                ("Content-Disposition" = String, description = "`attachment` with RFC 6266/5987 file name."),
                ("Accept-Ranges" = String, description = "`bytes`"),
            )),
        (status = 206, description = "The requested range.", body = Binary, content_type = "application/octet-stream",
            headers(
                ("ETag" = String, description = "`\"<revision id>\"`"),
                ("Content-Range" = String, description = "`bytes a-b/size`"),
                ("Content-Disposition" = String, description = "`attachment` with RFC 6266/5987 file name."),
            )),
        (status = 404, description = "`not_found`: no such file of the caller.", body = ErrorBody),
        (status = 409, description = "`not_a_file`.", body = ErrorBody),
        (status = 416, description = "`range_not_satisfiable`.", body = ErrorBody,
            headers(("Content-Range" = String, description = "`bytes */size`"))),
    ),
)]
pub async fn content(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let snap = state
        .storage()
        .content_snapshot(user_id(&auth)?, path_id(&id)?)
        .await?;
    let etag = format!("\"{}\"", snap.revision_id);
    let if_range_ok = headers
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| v.trim() == etag);
    let range = if if_range_ok {
        parse_range(
            headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
            snap.size,
        )
    } else {
        RangeSpec::Full
    };
    let mut h = HeaderMap::new();
    h.insert(header::ETAG, header_value(&etag)?);
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        header_value(&content_disposition(&snap.name))?,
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
        HeaderValue::from_static("private, no-cache"),
    );
    let (status, start, end) = match range {
        RangeSpec::Full => (StatusCode::OK, 0, snap.size),
        RangeSpec::Partial(s, e) => {
            h.insert(
                header::CONTENT_RANGE,
                header_value(&format!("bytes {s}-{}/{}", e - 1, snap.size))?,
            );
            (StatusCode::PARTIAL_CONTENT, s, e)
        }
        RangeSpec::Unsatisfiable => {
            let mut e = ApiError::new(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "range_not_satisfiable",
                "requested range is outside the file",
            )
            .into_response();
            e.headers_mut().insert(
                header::CONTENT_RANGE,
                header_value(&format!("bytes */{}", snap.size))?,
            );
            e.headers_mut().insert(header::ETAG, header_value(&etag)?);
            return Ok(e);
        }
    };
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    let body = Body::from_stream(state.storage().stream_range(snap.revision_id, start, end));
    Ok((status, h, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        use RangeSpec::*;
        assert_eq!(parse_range(None, 10), Full);
        assert_eq!(parse_range(Some("bytes=0-4"), 10), Partial(0, 5));
        assert_eq!(parse_range(Some("bytes=5-"), 10), Partial(5, 10));
        assert_eq!(parse_range(Some("bytes=-3"), 10), Partial(7, 10));
        assert_eq!(parse_range(Some("bytes=-30"), 10), Partial(0, 10));
        assert_eq!(parse_range(Some("bytes=8-100"), 10), Partial(8, 10));
        assert_eq!(parse_range(Some("bytes=10-"), 10), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 10), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-2"), 10), Full);
        assert_eq!(parse_range(Some("bytes=0-1,4-5"), 10), Full);
        assert_eq!(parse_range(Some("items=0-1"), 10), Full);
        assert_eq!(parse_range(Some("bytes=x-1"), 10), Full);
        assert_eq!(parse_range(Some("bytes=0-0"), 0), Unsatisfiable);
    }

    #[test]
    fn disposition_rfc6266_5987() {
        assert_eq!(
            content_disposition("report.pdf"),
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
        assert_eq!(
            content_disposition("Grüße \"x\".txt"),
            "attachment; filename=\"Gr__e _x_.txt\"; filename*=UTF-8''Gr%C3%BC%C3%9Fe%20%22x%22.txt"
        );
        assert_eq!(
            content_disposition("日本"),
            "attachment; filename=\"__\"; filename*=UTF-8''%E6%97%A5%E6%9C%AC"
        );
    }
}
