//! Search route: `GET /search?q&type&labels&modified_after&sort&cursor&limit` (names only, live nodes).

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::{SearchPage, SearchSort, SearchType};

use super::labels::label_ids;
use super::nodes::{query, DEFAULT_PAGE};
use super::user_id;
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::openapi::ErrorBody;
use crate::service::search::SearchQuery;
use crate::state::AppState;

/// Maximum length of `q` in bytes.
const MAX_QUERY_BYTES: usize = 255;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchParams {
    /// Whitespace-separated terms (at most 255 bytes); every term must occur in the name, compared by name key
    /// (case- and normalization-insensitive).
    #[serde(default)]
    q: String,
    /// `folder`, `file` (any file) or a file category matched by name extension: `image`, `video`, `audio`,
    /// `document`, `archive`.
    #[serde(rename = "type")]
    #[param(inline)]
    kind: Option<SearchType>,
    /// Comma-separated label ids (at most 100), all of which must be assigned.
    #[serde(default)]
    labels: String,
    /// Only nodes updated at or after this time (unix ms).
    modified_after: Option<i64>,
    /// `name` (name key, then id) or `modified` (newest first, then id descending).
    #[serde(default)]
    #[param(inline)]
    sort: SearchSort,
    /// `next` of the previous page (of the same sort).
    cursor: Option<String>,
    /// Page size, clamped to 1–1000 (default 200).
    limit: Option<u32>,
}

/// `GET /search` → `SearchPage`: one page of the caller's live nodes (never the root) matching every given filter,
/// plus every folder from the root down to the parent of each item of the page (`ancestors`, root named `""`).
/// Unknown, foreign or malformed label ids → 404.
#[utoipa::path(
    get,
    path = "/api/v1/search",
    operation_id = "search",
    tag = "nodes",
    security(("bearer" = []), ("session" = [])),
    params(SearchParams),
    responses(
        (status = 200, description = "One page of matching live nodes with their ancestor folders.",
            body = SearchPage),
        (status = 400, description = "`invalid_query`: malformed query, `q` longer than 255 bytes, unknown \
            `type` or `sort`, more than 100 labels; `invalid_cursor`.", body = ErrorBody),
        (status = 404, description = "`not_found`: unknown, foreign or malformed label id.", body = ErrorBody),
    ),
)]
pub async fn search(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<SearchParams>, QueryRejection>,
) -> ApiResult<Json<SearchPage>> {
    let q = query(q)?;
    if q.q.len() > MAX_QUERY_BYTES {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("q must be at most {MAX_QUERY_BYTES} bytes"),
        ));
    }
    let labels = label_ids(&q.labels)?;
    let search = SearchQuery {
        q: &q.q,
        kind: q.kind,
        labels: &labels,
        modified_after: q.modified_after,
        sort: q.sort,
    };
    Ok(Json(
        state
            .drive()
            .search(
                user_id(&auth)?,
                &search,
                q.cursor.as_deref(),
                q.limit.unwrap_or(DEFAULT_PAGE),
            )
            .await?,
    ))
}
