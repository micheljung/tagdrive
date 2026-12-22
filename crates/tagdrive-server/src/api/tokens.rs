//! Personal access tokens (session-only): `GET/POST /api/v1/tokens`, `DELETE /api/v1/tokens/{id}`.

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use tagdrive_core::api::tokens::{CreateToken, CreatedToken, TokenInfo, TokenList};
use tagdrive_db::tokens::{self, ApiToken};

use crate::auth::{days_ms, tokens as pat, SessionUser};
use crate::error::{ApiError, ApiResult};
use crate::openapi::ErrorBody;
use crate::state::AppState;

const MAX_NAME_CHARS: usize = 100;
const MAX_EXPIRY_DAYS: u32 = 365;
/// Active (non-revoked) tokens per user.
const MAX_ACTIVE_TOKENS: usize = 50;

fn info(t: ApiToken) -> TokenInfo {
    TokenInfo {
        id: t.id,
        name: t.name,
        prefix: t.prefix,
        created_at: t.created_at,
        last_used_at: t.last_used_at,
        expires_at: t.expires_at,
        revoked_at: t.revoked_at,
    }
}

/// The caller's tokens (including revoked and expired ones).
#[utoipa::path(
    get,
    path = "/api/v1/tokens",
    operation_id = "list_tokens",
    tag = "tokens",
    security(("session" = [])),
    responses(
        (status = 200, description = "The caller's tokens.", body = TokenList),
        (status = 403, description = "`session_required`: bearer tokens cannot manage tokens; \
            `account_disabled`.", body = ErrorBody),
    ),
)]
pub async fn list(
    State(state): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<TokenList>> {
    let mut conn = state.db().read().await.map_err(ApiError::internal)?;
    let tokens = tokens::list_for_user(&mut conn, &user.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(TokenList {
        tokens: tokens.into_iter().map(info).collect(),
    }))
}

/// Creates a token; the secret is returned only in this response.
#[utoipa::path(
    post,
    path = "/api/v1/tokens",
    operation_id = "create_token",
    tag = "tokens",
    security(("session" = [], "csrf" = [])),
    request_body = CreateToken,
    responses(
        (status = 201, description = "Token created.", body = CreatedToken),
        (status = 400, description = "`invalid_body`: malformed JSON body.", body = ErrorBody),
        (status = 403, description = "`session_required`: bearer tokens cannot manage tokens; `csrf`; \
            `account_disabled`.", body = ErrorBody),
        (status = 409, description = "`too_many_tokens`: at most 50 active tokens per user.", body = ErrorBody),
        (status = 422, description = "`invalid_name`: name must be 1–100 printable characters; \
            `invalid_expiry`: `expires_in_days` must be 1–365.", body = ErrorBody),
    ),
)]
pub async fn create(
    State(state): State<AppState>,
    SessionUser(user): SessionUser,
    body: Result<Json<CreateToken>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<CreatedToken>)> {
    let Json(req) = body.map_err(|e| ApiError::bad_request("invalid_body", e.body_text()))?;
    let name = req.name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_name",
            format!("token name must be 1–{MAX_NAME_CHARS} printable characters"),
        ));
    }
    let days = match req.expires_in_days {
        None => state.config().auth.pat_default_days,
        Some(d) if (1..=MAX_EXPIRY_DAYS).contains(&d) => u64::from(d),
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_expiry",
                format!("expires_in_days must be between 1 and {MAX_EXPIRY_DAYS}"),
            ))
        }
    };
    let now = state.clock().now_ms();
    let new = pat::generate();
    let row = ApiToken {
        id: uuid_v7(),
        user_id: user.user_id.clone(),
        name: name.to_owned(),
        token_hash: new.hash,
        prefix: new.prefix,
        created_at: now,
        last_used_at: None,
        expires_at: Some(now.saturating_add(days_ms(days))),
        revoked_at: None,
    };
    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    let active = tokens::list_for_user(&mut tx, &user.user_id)
        .await
        .map_err(ApiError::internal)?
        .iter()
        .filter(|t| t.revoked_at.is_none() && t.expires_at.is_none_or(|e| e > now))
        .count();
    if active >= MAX_ACTIVE_TOKENS {
        return Err(ApiError::conflict(
            "too_many_tokens",
            format!("at most {MAX_ACTIVE_TOKENS} active tokens per user; revoke one first"),
        ));
    }
    tokens::insert(&mut tx, &row)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedToken {
            info: info(row),
            token: new.secret,
        }),
    ))
}

/// Revokes one of the caller's tokens.
#[utoipa::path(
    delete,
    path = "/api/v1/tokens/{id}",
    operation_id = "revoke_token",
    tag = "tokens",
    security(("session" = [], "csrf" = [])),
    params(("id" = uuid::Uuid, Path, description = "Token id.")),
    responses(
        (status = 204, description = "Token revoked."),
        (status = 403, description = "`session_required`: bearer tokens cannot manage tokens; `csrf`; \
            `account_disabled`.", body = ErrorBody),
        (status = 404, description = "`not_found`: no such token of the caller.", body = ErrorBody),
    ),
)]
pub async fn revoke(
    State(state): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let now = state.clock().now_ms();
    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    let revoked = tokens::revoke(&mut tx, &user.user_id, &id, now)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    if revoked {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

fn uuid_v7() -> String {
    // Token ids share the UUIDv7 format of the typed ids.
    tagdrive_core::UserId::new().into_uuid().to_string()
}
