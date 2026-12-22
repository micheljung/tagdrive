//! Concurrency limits sized to the RSS budget (plan §3.2 `limits`, §3.13):
//!
//! - `ingest_permits` (default 2): server-side chunking of completed upload sessions (one ≤ 4 MiB buffer each);
//!   owned by [`crate::service::storage::StorageService`].
//! - `json_body_permits` (default 2): large JSON bodies (commit ≤ 8 MiB, check ≤ 1 MiB) are only read while
//!   holding a permit; see [`read_json`].

use std::sync::Arc;

use axum::body::Body;
use http_body_util::{BodyExt as _, Limited};
use serde::de::DeserializeOwned;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::LimitsConfig;
use crate::error::{ApiError, ApiResult};

/// Request-body permits.
#[derive(Debug, Clone)]
pub struct Limits {
    json_body: Arc<Semaphore>,
}

impl Limits {
    pub fn new(cfg: &LimitsConfig) -> Self {
        Self {
            json_body: Arc::new(Semaphore::new(cfg.json_body_permits.max(1) as usize)),
        }
    }

    /// Waits for a JSON-body permit.
    pub async fn json_permit(&self) -> OwnedSemaphorePermit {
        Arc::clone(&self.json_body)
            .acquire_owned()
            .await
            .expect("json permit semaphore is never closed")
    }
}

/// Reads and parses a JSON body of at most `max` bytes while holding a `json_body_permits` permit. The permit is
/// returned so the caller keeps it while the parsed value is alive. Oversized → 413, malformed → 422.
pub async fn read_json<T: DeserializeOwned>(
    limits: &Limits,
    body: Body,
    max: u64,
) -> ApiResult<(T, OwnedSemaphorePermit)> {
    let permit = limits.json_permit().await;
    let limit = usize::try_from(max).unwrap_or(usize::MAX);
    let collected = Limited::new(body, limit).collect().await.map_err(|e| {
        if e.is::<http_body_util::LengthLimitError>() {
            ApiError::payload_too_large(format!("request body exceeds {max} bytes"))
        } else {
            ApiError::bad_request("bad_body", "could not read request body")
        }
    })?;
    let bytes = collected.to_bytes();
    let value = serde_json::from_slice(&bytes).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            format!("invalid JSON body: {e}"),
        )
    })?;
    Ok((value, permit))
}
