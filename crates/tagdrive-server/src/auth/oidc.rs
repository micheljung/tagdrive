//! OpenID Connect authorization-code flow with PKCE (S256) for the web UI (§3.12).
//!
//! - Discovery runs in the background at startup with exponential backoff; until it succeeds `/auth/login` answers
//!   503 and `/readyz` reports not ready.
//! - Discovered endpoints must be https:// (http:// only in the development mode, see
//!   [`Config::insecure_idp_allowed`]); token, userinfo and JWKS endpoints must be on the issuer's host unless
//!   `oidc.allow_cross_origin_endpoints`.
//! - `GET /auth/login?return_to=`: relative, visible-ASCII `return_to` only (else `/`); random `state`, `nonce`, PKCE
//!   verifier and a binding value set as the login cookie, whose SHA-256 is stored with the pending login (10 min).
//!   At most `auth.max_pending_logins` unexpired pending logins exist; beyond that 503 `login_busy`.
//! - `GET /auth/callback`: `state` format checked before any DB access, single-use `state` (`DELETE … RETURNING`),
//!   binding cookie must match, code exchange, id_token validation (iss, aud, azp, exp, nbf, iat skew, nonce,
//!   alg ∈ RS256/ES256/EdDSA), optional userinfo with `sub` equality before merging claims, JIT user upsert (default
//!   quota on creation), `is_admin` recomputed, new session (any incoming session deleted), 303 to `return_to`. The
//!   binding cookie is cleared on success and on every error once the binding was verified.
//! - `POST /auth/logout`: CSRF-checked; deletes the session and clears the cookie.
//! - At most [`AUTH_CONCURRENCY`] `/auth/*` requests run at once; others wait up to [`AUTH_QUEUE_TIMEOUT`], then
//!   get 503 `auth_busy`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context as _};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::Validation;
use serde::Deserialize;
use serde_json::{Map, Value};
use tagdrive_db::{oidc as logins, sessions, users};
use tokio::sync::{watch, Semaphore};
use url::Url;

use super::http::{basic_auth, HttpClient};
use super::jwks::{Jwks, ALLOWED_ALGS};
use super::{csrf, ct_eq, get_cookie, random_b64, session, sha256, Cookies, LOGIN_TTL_SECS};
use crate::config::{Config, Secret};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Maximum number of concurrently processed `/auth/*` requests (each may hold the DB writer or wait on the IdP).
pub const AUTH_CONCURRENCY: usize = 32;
/// How long an `/auth/*` request waits for a free slot before 503 `auth_busy`.
pub const AUTH_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);
/// Length of a `state` value: base64url (no padding) of 32 random bytes.
const STATE_LEN: usize = 43;

/// Allowed clock skew for `exp`, `nbf` and `iat` (seconds).
const CLOCK_SKEW_SECS: i64 = 60;
/// Claims that come only from the id_token; userinfo never overrides them.
const PROTOCOL_CLAIMS: [&str; 15] = [
    "iss",
    "sub",
    "aud",
    "azp",
    "exp",
    "iat",
    "nbf",
    "nonce",
    "auth_time",
    "at_hash",
    "c_hash",
    "acr",
    "amr",
    "sid",
    "jti",
];

/// Discovered provider metadata and keys.
pub struct Provider {
    /// Issuer exactly as published by the IdP (used for `iss` validation and as the user key).
    pub issuer: String,
    authorization_endpoint: Url,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    jwks: Jwks,
}

#[derive(Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: Url,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    jwks_uri: String,
}

/// OIDC relying party.
pub struct Oidc {
    http: HttpClient,
    /// Configured issuer without trailing slash.
    issuer: String,
    client_id: String,
    client_secret: Secret,
    scopes: String,
    redirect_uri: String,
    use_userinfo: bool,
    admin_claim: String,
    admin_value: String,
    jwks_min_refresh: Duration,
    /// Accept http:// discovered endpoints (development mode).
    insecure_http: bool,
    /// Accept token/userinfo/JWKS endpoints on another host than the issuer.
    allow_cross_origin_endpoints: bool,
    provider: OnceLock<Provider>,
}

impl Oidc {
    /// Builds the client from configuration (no network IO).
    pub fn new(config: &Config) -> anyhow::Result<Self> {
        let http = HttpClient::new(Duration::from_secs(15)).context("build HTTP client")?;
        let issuer = config
            .oidc
            .issuer
            .as_ref()
            .map(|u| u.as_str().trim_end_matches('/').to_owned())
            .unwrap_or_default();
        let redirect_uri = match &config.server.public_url {
            Some(u) => {
                let mut base = u.clone();
                if !base.path().ends_with('/') {
                    base.set_path(&format!("{}/", base.path()));
                }
                base.join("auth/callback")
                    .context("derive redirect_uri")?
                    .to_string()
            }
            None => String::new(),
        };
        Ok(Self {
            http,
            issuer,
            client_id: config.oidc.client_id.clone(),
            client_secret: config.oidc.client_secret.clone(),
            scopes: config.oidc.scopes.join(" "),
            redirect_uri,
            use_userinfo: config.oidc.use_userinfo,
            admin_claim: config.oidc.admin_claim.clone(),
            admin_value: config.oidc.admin_value.clone(),
            jwks_min_refresh: Duration::from_secs(config.auth.jwks_refresh_min_secs),
            insecure_http: config.insecure_idp_allowed(),
            allow_cross_origin_endpoints: config.oidc.allow_cross_origin_endpoints,
            provider: OnceLock::new(),
        })
    }

    /// Discovered provider, `None` until discovery succeeded.
    pub fn provider(&self) -> Option<&Provider> {
        self.provider.get()
    }

    pub fn is_ready(&self) -> bool {
        self.provider.get().is_some()
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// One discovery attempt: metadata (issuer must match the configuration) and initial JWKS.
    pub async fn discover(&self) -> anyhow::Result<()> {
        if self.provider.get().is_some() {
            return Ok(());
        }
        let url = format!("{}/.well-known/openid-configuration", self.issuer);
        let doc = self
            .http
            .get_json(&url, None)
            .await
            .and_then(super::http::JsonResponse::success)
            .with_context(|| format!("GET {url}"))?;
        let meta: Metadata = serde_json::from_value(doc).context("parse discovery document")?;
        if meta.issuer.trim_end_matches('/') != self.issuer {
            bail!(
                "discovery issuer {:?} does not match configured oidc.issuer {:?}",
                meta.issuer,
                self.issuer
            );
        }
        check_endpoints(&meta, self.insecure_http, self.allow_cross_origin_endpoints)?;
        let jwks = Jwks::new(meta.jwks_uri, self.jwks_min_refresh);
        jwks.load(&self.http).await?;
        let _ = self.provider.set(Provider {
            issuer: meta.issuer,
            authorization_endpoint: meta.authorization_endpoint,
            token_endpoint: meta.token_endpoint,
            userinfo_endpoint: meta.userinfo_endpoint,
            jwks,
        });
        Ok(())
    }

    /// Retries [`Oidc::discover`] with exponential backoff (0.25 s … 30 s) until it succeeds or shutdown starts.
    pub async fn discover_with_retry(&self, mut shutdown: watch::Receiver<bool>) {
        let mut delay = Duration::from_millis(250);
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            match self.discover().await {
                Ok(()) => {
                    tracing::info!(issuer = %self.issuer, attempt, "OIDC provider discovered");
                    return;
                }
                Err(e) => tracing::warn!(
                    error = format!("{e:#}"),
                    attempt,
                    retry_in = ?delay,
                    "OIDC discovery failed"
                ),
            }
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
            delay = (delay * 2).min(Duration::from_secs(30));
        }
    }

    fn authorize_url(
        &self,
        p: &Provider,
        state: &str,
        nonce: &str,
        challenge: &str,
        login_hint: Option<&str>,
    ) -> Url {
        let mut url = p.authorization_endpoint.clone();
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", &self.client_id)
                .append_pair("redirect_uri", &self.redirect_uri)
                .append_pair("scope", &self.scopes)
                .append_pair("state", state)
                .append_pair("nonce", nonce)
                .append_pair("code_challenge", challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("response_mode", "query");
            if let Some(h) = login_hint {
                q.append_pair("login_hint", h);
            }
        }
        url
    }

    /// Exchanges the code (client_secret_basic). Returns `(id_token, access_token)`.
    async fn exchange(
        &self,
        p: &Provider,
        code: &str,
        verifier: &str,
    ) -> ApiResult<(String, Option<String>)> {
        #[derive(Deserialize)]
        struct TokenResponse {
            id_token: Option<String>,
            access_token: Option<String>,
        }
        let resp = self
            .http
            .post_form(
                &p.token_endpoint,
                Some(&basic_auth(&self.client_id, self.client_secret.expose())),
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect_uri),
                    ("code_verifier", verifier),
                ],
            )
            .await
            .map_err(|e| {
                tracing::warn!(error = format!("{e:#}"), "token endpoint unreachable");
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "idp_error",
                    "identity provider unavailable",
                )
            })?;
        if !resp.status.is_success() {
            tracing::warn!(status = %resp.status, error = %resp.body["error"], "token exchange rejected");
            return Err(ApiError::unauthorized(
                "token_exchange_failed",
                "the identity provider rejected the authorization code",
            ));
        }
        let t: TokenResponse = serde_json::from_value(resp.body).map_err(|e| {
            tracing::warn!(error = %e, "invalid token response");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "idp_error",
                "invalid token response",
            )
        })?;
        let id_token = t.id_token.ok_or_else(|| {
            ApiError::unauthorized("invalid_id_token", "token response lacks an id_token")
        })?;
        Ok((id_token, t.access_token))
    }

    /// Validates signature and claims of `token`; returns the claims.
    pub async fn validate_id_token(
        &self,
        p: &Provider,
        token: &str,
        expected_nonce: &str,
        now_secs: i64,
    ) -> ApiResult<Map<String, Value>> {
        let invalid = |why: &str| {
            tracing::info!(reason = why, "id_token rejected");
            ApiError::unauthorized("invalid_id_token", "id_token validation failed")
        };
        // `alg: none` (and any unknown alg) fails to parse here.
        let hdr = jsonwebtoken::decode_header(token).map_err(|_| invalid("header"))?;
        if !ALLOWED_ALGS.contains(&hdr.alg) {
            return Err(invalid("alg not allowed"));
        }
        let keys = p
            .jwks
            .keys_for(&self.http, hdr.kid.as_deref(), hdr.alg)
            .await;
        if keys.is_empty() {
            return Err(invalid("unknown signing key"));
        }
        let mut v = Validation::new(hdr.alg);
        v.set_issuer(&[&p.issuer]);
        v.set_audience(&[&self.client_id]);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        v.validate_nbf = true;
        v.leeway = CLOCK_SKEW_SECS.unsigned_abs();
        let mut claims = None;
        for key in &keys {
            match jsonwebtoken::decode::<Map<String, Value>>(token, key, &v) {
                Ok(data) => {
                    claims = Some(data.claims);
                    break;
                }
                Err(e) if matches!(e.kind(), ErrorKind::InvalidSignature) => continue,
                Err(e) => {
                    tracing::info!(error = %e, "id_token claim validation failed");
                    return Err(invalid("claims"));
                }
            }
        }
        let claims = claims.ok_or_else(|| invalid("signature"))?;
        match claims.get("iat").and_then(Value::as_i64) {
            Some(iat) if iat <= now_secs + CLOCK_SKEW_SECS => {}
            _ => return Err(invalid("iat")),
        }
        let multi_aud = claims
            .get("aud")
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() > 1);
        match claims.get("azp") {
            Some(Value::String(azp)) if *azp == self.client_id => {}
            None if !multi_aud => {}
            _ => return Err(invalid("azp")),
        }
        match claims.get("nonce").and_then(Value::as_str) {
            Some(n) if ct_eq(n.as_bytes(), expected_nonce.as_bytes()) => {}
            _ => return Err(invalid("nonce")),
        }
        match claims.get("sub").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => {}
            _ => return Err(invalid("sub")),
        }
        Ok(claims)
    }

    /// Fetches userinfo and merges it into `claims` (non-protocol claims only) after checking `sub` equality.
    async fn merge_userinfo(
        &self,
        p: &Provider,
        access_token: &str,
        claims: &mut Map<String, Value>,
    ) -> ApiResult<()> {
        let Some(endpoint) = &p.userinfo_endpoint else {
            return Ok(());
        };
        let idp_error = |e: &dyn std::fmt::Display| {
            tracing::warn!(error = %e, "userinfo request failed");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "idp_error",
                "userinfo request failed",
            )
        };
        let info = self
            .http
            .get_json(endpoint, Some(&format!("Bearer {access_token}")))
            .await
            .and_then(super::http::JsonResponse::success)
            .map_err(|e| idp_error(&format!("{e:#}")))?;
        let Value::Object(info) = info else {
            return Err(idp_error(&"userinfo response is not a JSON object"));
        };
        if info.get("sub") != claims.get("sub") {
            tracing::warn!("userinfo sub does not match id_token sub");
            return Err(ApiError::unauthorized(
                "userinfo_sub_mismatch",
                "userinfo subject does not match the id_token",
            ));
        }
        for (k, v) in info {
            if !PROTOCOL_CLAIMS.contains(&k.as_str()) {
                claims.insert(k, v);
            }
        }
        Ok(())
    }

    /// `admin_claim` is a string equal to `admin_value`, or an array containing it.
    pub fn is_admin(&self, claims: &Map<String, Value>) -> bool {
        match claims.get(&self.admin_claim) {
            Some(Value::String(s)) => *s == self.admin_value,
            Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(&self.admin_value)),
            _ => false,
        }
    }
}

/// Discovered endpoints: https:// only (unless `insecure_http`, which also allows http://); token, userinfo and
/// JWKS endpoints on the issuer's host unless `allow_cross_origin`.
fn check_endpoints(
    meta: &Metadata,
    insecure_http: bool,
    allow_cross_origin: bool,
) -> anyhow::Result<()> {
    let issuer = Url::parse(&meta.issuer).context("discovery issuer is not a URL")?;
    let check = |name: &str, url: &Url, same_host: bool| -> anyhow::Result<()> {
        match url.scheme() {
            "https" => {}
            "http" if insecure_http => {}
            s => bail!("discovery {name} {url} uses scheme {s:?}; https:// is required"),
        }
        if same_host && !allow_cross_origin && url.host_str() != issuer.host_str() {
            bail!(
                "discovery {name} {url} is not on the issuer host {:?} (set oidc.allow_cross_origin_endpoints to allow)",
                issuer.host_str().unwrap_or_default()
            );
        }
        Ok(())
    };
    let parse = |name: &str, s: &str| {
        Url::parse(s).with_context(|| format!("discovery {name} {s:?} is not a URL"))
    };
    check(
        "authorization_endpoint",
        &meta.authorization_endpoint,
        false,
    )?;
    check(
        "token_endpoint",
        &parse("token_endpoint", &meta.token_endpoint)?,
        true,
    )?;
    check("jwks_uri", &parse("jwks_uri", &meta.jwks_uri)?, true)?;
    if let Some(u) = &meta.userinfo_endpoint {
        check("userinfo_endpoint", &parse("userinfo_endpoint", u)?, true)?;
    }
    Ok(())
}

/// `return_to` must be a relative path: starts with `/`, not `//`, no `\`, visible ASCII only (0x21..=0x7e, so no
/// spaces, control or non-ASCII characters); else `/`.
pub fn sanitize_return_to(rt: Option<&str>) -> String {
    match rt {
        Some(p)
            if p.starts_with('/')
                && !p.starts_with("//")
                && !p.contains('\\')
                && p.len() <= 2048
                && p.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            p.to_owned()
        }
        _ => "/".to_owned(),
    }
}

pub fn router() -> Router<AppState> {
    let slots = Arc::new(Semaphore::new(AUTH_CONCURRENCY));
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let slots = Arc::clone(&slots);
            async move {
                match tokio::time::timeout(AUTH_QUEUE_TIMEOUT, slots.acquire_owned()).await {
                    Ok(Ok(_permit)) => next.run(req).await,
                    _ => no_store(
                        ApiError::service_unavailable(
                            "auth_busy",
                            "too many login requests; try again",
                        )
                        .into_response(),
                    ),
                }
            }
        }))
}

/// `state` as generated by `/auth/login`: 43 base64url characters.
fn valid_state_format(s: &str) -> bool {
    s.len() == STATE_LEN
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp
}

fn see_other(location: &str) -> ApiResult<Response> {
    let mut resp = StatusCode::SEE_OTHER.into_response();
    resp.headers_mut().insert(
        header::LOCATION,
        header::HeaderValue::from_str(location).map_err(ApiError::internal)?,
    );
    Ok(no_store(resp))
}

#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
    login_hint: Option<String>,
}

async fn login(State(state): State<AppState>, Query(q): Query<LoginQuery>) -> ApiResult<Response> {
    let oidc = state.oidc();
    let p = oidc.provider().ok_or_else(|| {
        ApiError::service_unavailable("idp_unavailable", "identity provider not available yet")
    })?;
    let now = state.clock().now_ms();
    let return_to = sanitize_return_to(q.return_to.as_deref());
    let login_state = random_b64(32);
    let nonce = random_b64(32);
    let verifier = random_b64(32);
    let binding = random_b64(32);
    let challenge = URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()));
    let row = logins::OidcLogin {
        state: login_state.clone(),
        binding_hash: sha256(binding.as_bytes()),
        pkce_verifier: verifier,
        nonce: nonce.clone(),
        return_to,
        expires_at: now + LOGIN_TTL_SECS * 1000,
    };
    let max_pending = i64::try_from(state.config().auth.max_pending_logins).unwrap_or(i64::MAX);
    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    let pending = logins::count_pending(&mut tx, now)
        .await
        .map_err(ApiError::internal)?;
    if pending >= max_pending {
        drop(tx);
        tracing::warn!(pending, "pending login limit reached");
        return Err(ApiError::service_unavailable(
            "login_busy",
            "too many logins in progress; try again later",
        ));
    }
    logins::insert(&mut tx, &row)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;

    let hint = q
        .login_hint
        .as_deref()
        .filter(|h| !h.is_empty() && h.len() <= 256);
    let url = oidc.authorize_url(p, &login_state, &nonce, &challenge, hint);
    let cookies = Cookies::for_config(state.config());
    let mut resp = see_other(url.as_str())?;
    resp.headers_mut().append(
        header::SET_COOKIE,
        cookies.set(cookies.login, &binding, LOGIN_TTL_SECS),
    );
    Ok(resp)
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let oidc = state.oidc();
    let p = oidc.provider().ok_or_else(|| {
        ApiError::service_unavailable("idp_unavailable", "identity provider not available yet")
    })?;
    let config = state.config();
    let cookies = Cookies::for_config(config);
    let now = state.clock().now_ms();
    let invalid_state =
        || ApiError::bad_request("invalid_state", "unknown or already used login state");

    // 1. Single-use pending login; malformed values never reach the database.
    let st = q
        .state
        .as_deref()
        .filter(|s| valid_state_format(s))
        .ok_or_else(invalid_state)?;
    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    let pending = logins::take(&mut tx, st)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    let pending = pending.ok_or_else(invalid_state)?;
    if pending.expires_at <= now {
        return Err(ApiError::bad_request(
            "login_expired",
            "login took too long; try again",
        ));
    }
    // 2. Browser binding (login CSRF protection).
    let binding = get_cookie(&headers, cookies.login)
        .ok_or_else(|| ApiError::bad_request("binding_missing", "login binding cookie missing"))?;
    if !ct_eq(&sha256(binding.as_bytes()), &pending.binding_hash) {
        return Err(ApiError::bad_request(
            "binding_mismatch",
            "login binding cookie mismatch",
        ));
    }
    // From here on the binding cookie belongs to the consumed login and is useless: clear it on errors too. (Not
    // earlier: an unknown state or a mismatched cookie may come from a forged link while this browser's own
    // pending login is still valid.)
    match finish_login(&state, &headers, &q, p, &pending, now).await {
        Ok(resp) => Ok(resp),
        Err(e) => {
            let mut resp = no_store(e.into_response());
            resp.headers_mut()
                .append(header::SET_COOKIE, cookies.clear(cookies.login));
            Ok(resp)
        }
    }
}

/// Callback after the pending login was consumed and its binding verified.
async fn finish_login(
    state: &AppState,
    headers: &HeaderMap,
    q: &CallbackQuery,
    p: &Provider,
    pending: &logins::OidcLogin,
    now: i64,
) -> ApiResult<Response> {
    let oidc = state.oidc();
    let config = state.config();
    let cookies = Cookies::for_config(config);
    if q.error.is_some() {
        return Err(ApiError::unauthorized(
            "login_denied",
            "the identity provider denied the login",
        ));
    }
    if q.iss.as_deref().is_some_and(|iss| iss != p.issuer) {
        return Err(ApiError::unauthorized(
            "invalid_issuer",
            "authorization response issuer mismatch",
        ));
    }
    let code =
        q.code.as_deref().filter(|c| !c.is_empty()).ok_or_else(|| {
            ApiError::bad_request("invalid_request", "missing authorization code")
        })?;

    // 3. Code exchange and id_token validation.
    let (id_token, access_token) = oidc.exchange(p, code, &pending.pkce_verifier).await?;
    let mut claims = oidc
        .validate_id_token(p, &id_token, &pending.nonce, now.div_euclid(1000))
        .await?;
    if oidc.use_userinfo {
        if let Some(at) = &access_token {
            oidc.merge_userinfo(p, at, &mut claims).await?;
        }
    }

    // 4. JIT user, admin role, session rotation.
    let str_claim = |k: &str| {
        claims
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let subject = str_claim("sub").unwrap_or_default().to_owned();
    let email = str_claim("email").map(str::to_owned);
    let display_name = str_claim("name")
        .or_else(|| str_claim("preferred_username"))
        .map(str::to_owned);
    let is_admin = oidc.is_admin(&claims);
    let new_id = tagdrive_core::UserId::new().to_string();
    let quota = i64::try_from(config.quota.default_bytes).unwrap_or(i64::MAX);

    let mut tx = state.db().begin_write().await.map_err(ApiError::internal)?;
    let user = users::upsert_oidc(
        &mut tx,
        &users::UpsertUser {
            id: &new_id,
            issuer: &p.issuer,
            subject: &subject,
            email: email.as_deref(),
            display_name: display_name.as_deref(),
            is_admin,
            quota_bytes: quota,
            now,
        },
    )
    .await
    .map_err(ApiError::internal)?;
    if let Some(old) = get_cookie(headers, cookies.session) {
        sessions::delete(&mut tx, &sha256(old.as_bytes()))
            .await
            .map_err(ApiError::internal)?;
    }
    if user.disabled {
        tx.commit().await.map_err(ApiError::internal)?;
        return Err(ApiError::forbidden(
            "account_disabled",
            "this account has been disabled",
        ));
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (secret, s) = session::create(&mut tx, &config.auth, &user.id, user.is_admin, ua, now)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    tracing::info!(user_id = %user.id, is_admin = user.is_admin, "login");

    let mut resp = see_other(&pending.return_to)?;
    let h = resp.headers_mut();
    h.append(
        header::SET_COOKIE,
        cookies.set(cookies.session, &secret, (s.abs_expires_at - now) / 1000),
    );
    h.append(header::SET_COOKIE, cookies.clear(cookies.login));
    Ok(resp)
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    csrf::check(&headers, state.config())?;
    let cookies = Cookies::for_config(state.config());
    if let Some(secret) = get_cookie(&headers, cookies.session) {
        let mut conn = state
            .db()
            .writer
            .acquire()
            .await
            .map_err(ApiError::internal)?;
        sessions::delete(&mut conn, &sha256(secret.as_bytes()))
            .await
            .map_err(ApiError::internal)?;
    }
    let mut resp = no_store(StatusCode::NO_CONTENT.into_response());
    resp.headers_mut()
        .append(header::SET_COOKIE, cookies.clear(cookies.session));
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn return_to_is_relative_only() {
        assert_eq!(sanitize_return_to(Some("/files/x?y=1")), "/files/x?y=1");
        for bad in [
            "https://evil.example/",
            "//evil.example",
            "/\\evil.example",
            "evil",
            "",
            "javascript:alert(1)",
            "/a\nb",
            "/a b",
            "/caf\u{e9}",
            "/\u{202e}gpj.exe",
            "/a\u{7f}",
        ] {
            assert_eq!(sanitize_return_to(Some(bad)), "/", "{bad:?}");
        }
        assert_eq!(sanitize_return_to(None), "/");
    }

    #[test]
    fn state_format() {
        assert!(valid_state_format(&super::super::random_b64(32)));
        assert!(valid_state_format(&"a-_Z9".repeat(9)[..43]));
        for bad in [
            "",
            "x",
            &"a".repeat(42),
            &"a".repeat(44),
            &format!("{}=", "a".repeat(42)),
        ] {
            assert!(!valid_state_format(bad), "{bad:?}");
        }
        assert!(!valid_state_format(&format!("{}+", "a".repeat(42))));
        assert!(!valid_state_format(&format!("{}\u{e9}", "a".repeat(41))));
    }

    fn meta(issuer: &str, auth: &str, token: &str, jwks: &str, userinfo: Option<&str>) -> Metadata {
        Metadata {
            issuer: issuer.into(),
            authorization_endpoint: auth.parse().unwrap(),
            token_endpoint: token.into(),
            userinfo_endpoint: userinfo.map(str::to_owned),
            jwks_uri: jwks.into(),
        }
    }

    #[test]
    fn discovery_endpoints_must_be_https() {
        let ok = meta(
            "https://idp.example",
            "https://login.example/authorize",
            "https://idp.example/token",
            "https://idp.example:8443/jwks",
            Some("https://idp.example/userinfo"),
        );
        check_endpoints(&ok, false, false).unwrap();
        let cases = [
            (
                "http://idp.example/authorize",
                "https://idp.example/token",
                "https://idp.example/jwks",
                None,
            ),
            (
                "https://idp.example/authorize",
                "http://idp.example/token",
                "https://idp.example/jwks",
                None,
            ),
            (
                "https://idp.example/authorize",
                "https://idp.example/token",
                "http://idp.example/jwks",
                None,
            ),
            (
                "https://idp.example/authorize",
                "https://idp.example/token",
                "https://idp.example/jwks",
                Some("http://idp.example/userinfo"),
            ),
            (
                "https://idp.example/authorize",
                "ftp://idp.example/token",
                "https://idp.example/jwks",
                None,
            ),
        ];
        for (a, t, j, u) in cases {
            let m = meta("https://idp.example", a, t, j, u);
            let err = check_endpoints(&m, false, false).unwrap_err().to_string();
            assert!(err.contains("https:// is required"), "{err}");
        }
        // Development mode allows http:// (but never other schemes).
        let (a, t, j, u) = cases[3];
        check_endpoints(&meta("https://idp.example", a, t, j, u), true, false).unwrap();
        let (a, t, j, u) = cases[4];
        assert!(check_endpoints(&meta("https://idp.example", a, t, j, u), true, false).is_err());
    }

    #[test]
    fn discovery_endpoints_must_share_issuer_host() {
        let base = |t: &str, j: &str, u: Option<&str>| {
            meta(
                "https://idp.example/realms/x",
                "https://idp.example/auth",
                t,
                j,
                u,
            )
        };
        for m in [
            base(
                "https://evil.example/token",
                "https://idp.example/jwks",
                None,
            ),
            base(
                "https://idp.example/token",
                "https://evil.example/jwks",
                None,
            ),
            base(
                "https://idp.example/token",
                "https://idp.example/jwks",
                Some("https://evil.example/userinfo"),
            ),
            base(
                "https://sub.idp.example/token",
                "https://idp.example/jwks",
                None,
            ),
        ] {
            let err = check_endpoints(&m, false, false).unwrap_err().to_string();
            assert!(err.contains("allow_cross_origin_endpoints"), "{err}");
            check_endpoints(&m, false, true).unwrap();
        }
    }

    #[test]
    fn admin_claim_string_or_array() {
        let mut c = Config::default();
        c.oidc.admin_claim = "groups".into();
        c.oidc.admin_value = "admins".into();
        let o = Oidc::new(&c).unwrap();
        let m = |v: Value| v.as_object().unwrap().clone();
        assert!(o.is_admin(&m(json!({"groups": ["x", "admins"]}))));
        assert!(o.is_admin(&m(json!({"groups": "admins"}))));
        assert!(!o.is_admin(&m(json!({"groups": ["/admins"]}))));
        assert!(!o.is_admin(&m(json!({"groups": 1}))));
        assert!(!o.is_admin(&m(json!({}))));
    }

    #[test]
    fn redirect_uri_from_public_url() {
        let mut c = Config::default();
        c.server.public_url = Some("https://d.example".parse().unwrap());
        assert_eq!(
            Oidc::new(&c).unwrap().redirect_uri(),
            "https://d.example/auth/callback"
        );
        c.server.public_url = Some("https://d.example/drive".parse().unwrap());
        assert_eq!(
            Oidc::new(&c).unwrap().redirect_uri(),
            "https://d.example/drive/auth/callback"
        );
    }
}
