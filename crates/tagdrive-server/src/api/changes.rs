//! Change feed routes (plan §3.9): `GET /changes/cursor`, `GET /changes?cursor&limit≤1000&wait≤30` (long-poll).
//!
//! Long-poll without lost wake-ups: the handler subscribes to the user's [`tokio::sync::Notify`] and creates and
//! `enable()`s the `Notified` future **before** querying, so a commit (which notifies after its tx) landing between
//! the query and the wait still wakes it. Graceful shutdown ends a pending wait early with an empty page.

use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use tagdrive_core::api::{ChangeCursor, ChangesPage};

use super::nodes::query;
use super::user_id;
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::hooks::HookPoint;
use crate::openapi::ErrorBody;
use crate::state::AppState;

/// Longest accepted `wait` (seconds); larger values are clamped.
pub const MAX_WAIT_SECS: u64 = 30;
/// Default and maximum `limit`.
const DEFAULT_LIMIT: u32 = 1000;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ChangesQuery {
    /// Position in the feed (`GET /changes/cursor` or `cursor` of the previous page); required.
    cursor: Option<String>,
    /// Maximum number of events, 1–1000 (default 1000).
    limit: Option<u32>,
    /// Seconds to wait for an event when none is pending (0 = return immediately; clamped to 30).
    #[serde(default)]
    wait: u64,
}

/// `GET /changes/cursor` → `{"cursor": "..."}` positioned at the latest event.
#[utoipa::path(
    get,
    path = "/api/v1/changes/cursor",
    operation_id = "changes_cursor",
    tag = "changes",
    security(("bearer" = []), ("session" = [])),
    responses((status = 200, description = "A cursor positioned at the latest event.", body = ChangeCursor)),
)]
pub async fn cursor(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<ChangeCursor>> {
    let cursor = state.drive().cursor(user_id(&auth)?).await?;
    Ok(Json(ChangeCursor { cursor }))
}

/// `GET /changes?cursor=<c>&limit=<n>&wait=<s>` → `ChangesPage`. A wait that times out returns no events and the
/// unchanged cursor. Expired cursor → 410 `cursor_expired`; malformed → 400 `invalid_cursor`.
#[utoipa::path(
    get,
    path = "/api/v1/changes",
    operation_id = "list_changes",
    tag = "changes",
    security(("bearer" = []), ("session" = [])),
    params(ChangesQuery),
    responses(
        (status = 200, description = "Events after the cursor (empty with the unchanged cursor when a wait \
            times out).", body = ChangesPage),
        (status = 400, description = "`invalid_cursor`: missing or malformed cursor; `invalid_query`.",
            body = ErrorBody),
        (status = 410, description = "`cursor_expired`: events were pruned; resync via `GET /tree`.",
            body = ErrorBody),
    ),
)]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<ChangesQuery>, QueryRejection>,
) -> ApiResult<Json<ChangesPage>> {
    let q = query(q)?;
    let Some(cursor) = q.cursor.as_deref() else {
        return Err(ApiError::bad_request(
            "invalid_cursor",
            "cursor is required (GET /changes/cursor)",
        ));
    };
    let user = user_id(&auth)?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    let wait = Duration::from_secs(q.wait.min(MAX_WAIT_SECS));
    if wait.is_zero() {
        return Ok(Json(state.drive().list_changes(user, cursor, limit).await?));
    }
    let deadline = tokio::time::Instant::now() + wait;
    let notify = state.notify().subscribe(&auth.user_id);
    let mut shutdown = state.shutdown_signal();
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let page = state.drive().list_changes(user, cursor, limit).await?;
        if !page.events.is_empty() || tokio::time::Instant::now() >= deadline {
            return Ok(Json(page));
        }
        state.storage().hook(HookPoint::ChangesBeforeWait).await?;
        tokio::select! {
            biased;
            () = &mut notified => {}
            () = tokio::time::sleep_until(deadline) => return Ok(Json(page)),
            _ = shutdown.wait_for(|stop| *stop) => return Ok(Json(page)),
        }
    }
}
