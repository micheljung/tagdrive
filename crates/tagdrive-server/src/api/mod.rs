//! HTTP API. `/healthz` and `/readyz` live at the root; everything else under `/api/v1`.

pub mod health;

use axum::Router;

use crate::error::ApiError;
use crate::state::AppState;

/// Routes mounted under `/api/v1`. Later milestones merge their routers here (nodes, labels, blocks, files, uploads,
/// changes, me, admin, tokens, openapi).
pub fn v1_router() -> Router<AppState> {
    Router::new().fallback(|| async { ApiError::not_found() })
}
