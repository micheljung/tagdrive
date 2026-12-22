//! Request authentication extractors.
//!
//! - [`AuthUser`]: session cookie **or** `Authorization: Bearer tdp_…` (PAT). An `Authorization` header always wins
//!   over cookies and must be valid.
//! - [`SessionUser`]: session cookie only; bearer → 403 `session_required` (token management, admin).
//! - [`AdminUser`]: [`SessionUser`] whose user is currently an admin (read from the DB on every request) and whose
//!   session is younger than `auth.admin_session_hours`.
//!
//! Every request re-reads the user row: disabled users get 403 `account_disabled`; users whose last web login is
//! older than `auth.max_offline_days` get 401 `reauth_required`. CSRF for cookie requests is enforced by
//! [`super::csrf`] middleware before handlers run.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, HeaderMap};
use tagdrive_db::users::User;
use tagdrive_db::{sessions, tokens, users};

use super::{days_ms, get_cookie, hours_ms, session, sha256, Cookies, REAUTH_MESSAGE};
use crate::error::ApiError;
use crate::state::AppState;

/// How the request was authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthVia {
    Session {
        /// SHA-256 of the cookie value (sessions primary key).
        id_hash: Vec<u8>,
        created_at: i64,
    },
    Token {
        token_id: String,
    },
}

/// An authenticated user (session or PAT).
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: String,
    pub is_admin: bool,
    pub via: AuthVia,
}

impl AuthUser {
    pub fn is_session(&self) -> bool {
        matches!(self.via, AuthVia::Session { .. })
    }
}

/// A session-authenticated user (bearer tokens rejected with 403).
#[derive(Debug, Clone)]
pub struct SessionUser(pub AuthUser);

/// A session-authenticated admin.
#[derive(Debug, Clone)]
pub struct AdminUser(pub AuthUser);

fn unauthenticated() -> ApiError {
    ApiError::unauthorized("unauthenticated", "authentication required")
}

fn invalid_token() -> ApiError {
    ApiError::unauthorized("invalid_token", "invalid, expired or revoked token")
}

/// Rejects disabled and long-offline users.
fn check_user(state: &AppState, user: &User, now: i64) -> Result<(), ApiError> {
    if user.disabled {
        return Err(ApiError::forbidden(
            "account_disabled",
            "this account has been disabled",
        ));
    }
    let max_offline = days_ms(state.config().auth.max_offline_days);
    match user.last_login_at {
        Some(t) if now.saturating_sub(t) <= max_offline => Ok(()),
        _ => Err(ApiError::unauthorized("reauth_required", REAUTH_MESSAGE)),
    }
}

/// Bearer token from `Authorization`; `Err` if the header is present but not a bearer token.
fn bearer(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let Some(v) = headers.get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let v = v.to_str().map_err(|_| invalid_token())?;
    match v.split_once(' ') {
        Some((scheme, tok)) if scheme.eq_ignore_ascii_case("bearer") => Ok(Some(tok.trim())),
        _ => Err(invalid_token()),
    }
}

async fn authenticate(headers: &HeaderMap, state: &AppState) -> Result<AuthUser, ApiError> {
    let now = state.clock().now_ms();
    if let Some(tok) = bearer(headers)? {
        let hash = super::tokens::hash_if_well_formed(tok).ok_or_else(invalid_token)?;
        let mut conn = state.db().read().await.map_err(ApiError::internal)?;
        let t = tokens::get_by_hash(&mut conn, &hash)
            .await
            .map_err(ApiError::internal)?
            .filter(|t| t.revoked_at.is_none() && t.expires_at.is_none_or(|e| e > now))
            .ok_or_else(invalid_token)?;
        let user = users::get(&mut conn, &t.user_id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(invalid_token)?;
        drop(conn);
        check_user(state, &user, now)?;
        if t.last_used_at
            .is_none_or(|u| now - u >= super::tokens::LAST_USED_INTERVAL_MS)
        {
            let mut w = state
                .db()
                .writer
                .acquire()
                .await
                .map_err(ApiError::internal)?;
            tokens::touch_last_used(&mut w, &t.id, now)
                .await
                .map_err(ApiError::internal)?;
        }
        return Ok(AuthUser {
            user_id: user.id,
            is_admin: user.is_admin,
            via: AuthVia::Token { token_id: t.id },
        });
    }

    let cookies = Cookies::for_config(state.config());
    let secret = get_cookie(headers, cookies.session).ok_or_else(unauthenticated)?;
    let id_hash = sha256(secret.as_bytes());
    let mut conn = state.db().read().await.map_err(ApiError::internal)?;
    let s = sessions::get_valid(&mut conn, &id_hash, now)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(unauthenticated)?;
    let user = users::get(&mut conn, &s.user_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(unauthenticated)?;
    drop(conn);
    check_user(state, &user, now)?;
    if session::needs_touch(&s, now) {
        let idle = now.saturating_add(hours_ms(state.config().auth.session_idle_hours));
        let mut w = state
            .db()
            .writer
            .acquire()
            .await
            .map_err(ApiError::internal)?;
        sessions::touch(&mut w, &id_hash, now, idle)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(AuthUser {
        user_id: user.id,
        is_admin: user.is_admin,
        via: AuthVia::Session {
            id_hash,
            created_at: s.created_at,
        },
    })
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(u) = parts.extensions.get::<AuthUser>() {
            return Ok(u.clone());
        }
        let u = authenticate(&parts.headers, state).await?;
        parts.extensions.insert(u.clone());
        Ok(u)
    }
}

impl FromRequestParts<AppState> for SessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let u = AuthUser::from_request_parts(parts, state).await?;
        if !u.is_session() {
            return Err(ApiError::forbidden(
                "session_required",
                "this endpoint requires a web session; bearer tokens are not accepted",
            ));
        }
        Ok(Self(u))
    }
}

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let SessionUser(u) = SessionUser::from_request_parts(parts, state).await?;
        if !u.is_admin {
            return Err(ApiError::forbidden("forbidden", "admin role required"));
        }
        // A session created before the user became admin is not capped; enforce the admin lifetime here too.
        if let AuthVia::Session { created_at, .. } = u.via {
            let cap = hours_ms(state.config().auth.admin_session_hours);
            if state.clock().now_ms().saturating_sub(created_at) >= cap {
                return Err(ApiError::forbidden(
                    "admin_reauth_required",
                    "admin access requires a recent login; log in again",
                ));
            }
        }
        Ok(Self(u))
    }
}
