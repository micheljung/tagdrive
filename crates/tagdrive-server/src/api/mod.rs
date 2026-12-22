//! HTTP API. `/healthz` and `/readyz` live at the root; everything else under `/api/v1`.

pub mod admin;
pub mod health;
pub mod me;
pub mod tokens;

use axum::routing::{delete, get, patch};
use axum::Router;

use crate::error::ApiError;
use crate::state::AppState;

/// Routes mounted under `/api/v1`. Later milestones merge their routers here (nodes, labels, blocks, files, uploads,
/// changes, me, admin, tokens, openapi).
pub fn v1_router() -> Router<AppState> {
    Router::new()
        .merge(auth_routes())
        .fallback(|| async { ApiError::not_found() })
}

/// `me`, personal access tokens and admin routes (M3).
fn auth_routes() -> Router<AppState> {
    Router::new()
        .route("/me", get(me::get_me))
        .route("/tokens", get(tokens::list).post(tokens::create))
        .route("/tokens/{id}", delete(tokens::revoke))
        .route("/admin/users", get(admin::list_users))
        .route("/admin/users/{id}", patch(admin::update_user))
}
