//! In-process mock OpenID Connect provider for tests (and, via the `tagdrive-mock-idp` binary, for E2E/Docker).
//!
//! Implements discovery, JWKS (RS256), `/authorize` (auto-approves the configured user, honours PKCE S256, `nonce`,
//! `response_mode=query`), `/token` (authorization code + refresh token grants with client authentication) and
//! `/userinfo`. Test knobs are plain Rust methods on [`MockIdp`]: [`MockIdp::set_user`], [`MockIdp::rotate_key`],
//! [`MockIdp::tamper_next_id_token`], [`MockIdp::set_userinfo_sub_override`], [`MockIdp::jwks_fetch_count`], ...
//!
//! RSA keys come from a process-wide pool so that only the first IdP started in a test process pays for key
//! generation (about one second in debug builds).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Form, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use parking_lot::Mutex;
use rsa::sha2::{Digest, Sha256};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, PrivateKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Lifetime of an authorization code.
const CODE_TTL: Duration = Duration::from_secs(60);
/// RSA modulus size of generated keys.
const RSA_BITS: usize = 2048;

/// The identity the mock IdP authenticates as.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MockUser {
    pub sub: String,
    pub email: String,
    pub name: String,
    /// Emitted under [`MockIdpConfig::groups_claim`].
    pub groups: Vec<String>,
    /// Additional claims merged into both the id_token and the userinfo response.
    pub extra_claims: Map<String, Value>,
}

impl Default for MockUser {
    fn default() -> Self {
        Self::new("user-1")
    }
}

impl MockUser {
    /// A user with `email = <sub>@example.test`, `name = <sub>` and no groups.
    pub fn new(sub: impl Into<String>) -> Self {
        let sub = sub.into();
        Self {
            email: format!("{sub}@example.test"),
            name: sub.clone(),
            sub,
            groups: Vec::new(),
            extra_claims: Map::new(),
        }
    }

    pub fn with_email(mut self, email: impl Into<String>) -> Self {
        self.email = email.into();
        self
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_groups<I, S>(mut self, groups: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.groups = groups.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_claim(mut self, name: impl Into<String>, value: Value) -> Self {
        self.extra_claims.insert(name.into(), value);
        self
    }
}

/// Static configuration of a [`MockIdp`].
#[derive(Clone, Debug)]
pub struct MockIdpConfig {
    pub client_id: String,
    pub client_secret: String,
    /// Claim name carrying [`MockUser::groups`].
    pub groups_claim: String,
    /// Include a `refresh_token` in token responses and accept the `refresh_token` grant.
    pub issue_refresh_tokens: bool,
    pub id_token_ttl: Duration,
    pub access_token_ttl: Duration,
    /// Reject `/authorize` requests without a `code_challenge`.
    pub require_pkce: bool,
    /// Allowed `redirect_uri` values; `None` accepts any absolute URI.
    pub allowed_redirect_uris: Option<Vec<String>>,
    /// Public issuer URL. `None` uses `http://<bound address>`.
    pub issuer: Option<String>,
    /// Expose `PUT /_mock/user` (JSON [`MockUser`], or `{"sub": ..}` selecting a persona). Off by default; only the
    /// standalone binary turns it on so E2E tests can switch users.
    pub control_api: bool,
}

impl Default for MockIdpConfig {
    fn default() -> Self {
        Self {
            client_id: "tagdrive".into(),
            client_secret: "tagdrive-secret".into(),
            groups_claim: "groups".into(),
            issue_refresh_tokens: false,
            id_token_ttl: Duration::from_secs(300),
            access_token_ttl: Duration::from_secs(300),
            require_pkce: true,
            allowed_redirect_uris: None,
            issuer: None,
            control_api: false,
        }
    }
}

/// One-shot manipulation applied to the next issued id_token (negative tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tamper {
    /// Valid claims, signature bytes corrupted.
    BadSignature,
    /// `aud` is a different client.
    WrongAudience,
    /// `iss` differs from the discovery issuer.
    WrongIssuer,
    /// Header `alg: none`, empty signature.
    AlgNone,
    /// `exp` and `iat` in the past.
    Expired,
    /// `iat` one hour in the future.
    IssuedInFuture,
    /// `nonce` does not match the authorization request.
    WrongNonce,
    /// `nonce` claim omitted.
    MissingNonce,
    /// Signed with a key whose `kid` is not (yet) in the JWKS.
    UnpublishedKey,
}

struct KeyEntry {
    kid: String,
    key: PrivateKey,
    jwk: Value,
}

impl KeyEntry {
    fn generate() -> Self {
        let key = PrivateKey::new(&mut getrandom::SysRng, RSA_BITS).expect("generate RSA key");
        let n = URL_SAFE_NO_PAD.encode(key.n().to_be_bytes_trimmed_vartime());
        let e = URL_SAFE_NO_PAD.encode(key.e().to_be_bytes_trimmed_vartime());
        // RFC 7638 JWK thumbprint as kid.
        let thumb_input = format!(r#"{{"e":"{e}","kty":"RSA","n":"{n}"}}"#);
        let kid = URL_SAFE_NO_PAD.encode(Sha256::digest(thumb_input.as_bytes()));
        let jwk = json!({"kty": "RSA", "use": "sig", "alg": "RS256", "kid": kid, "n": n, "e": e});
        Self { kid, key, jwk }
    }
}

/// Process-wide key pool: index `i` is generated once and shared by every IdP instance in the process.
fn pooled_key(index: usize) -> Arc<KeyEntry> {
    static POOL: Mutex<Vec<Arc<KeyEntry>>> = Mutex::new(Vec::new());
    let mut pool = POOL.lock();
    while pool.len() <= index {
        pool.push(Arc::new(KeyEntry::generate()));
    }
    Arc::clone(&pool[index])
}

struct CodeGrant {
    client_id: String,
    redirect_uri: String,
    code_challenge: Option<String>,
    nonce: Option<String>,
    scope: String,
    user: MockUser,
    auth_time: u64,
    created: Instant,
}

struct TokenGrant {
    user: MockUser,
    scope: String,
    auth_time: u64,
    expires: Instant,
}

struct State_ {
    published: Vec<Arc<KeyEntry>>,
    signing: Arc<KeyEntry>,
    next_key_index: usize,
    user: MockUser,
    personas: HashMap<String, MockUser>,
    deny: bool,
    codes: HashMap<String, CodeGrant>,
    access_tokens: HashMap<String, TokenGrant>,
    refresh_tokens: HashMap<String, TokenGrant>,
    tamper: Option<Tamper>,
    userinfo_sub_override: Option<String>,
    groups_in_id_token: bool,
    groups_in_userinfo: bool,
    last_authorize: Option<HashMap<String, String>>,
}

struct Shared {
    config: MockIdpConfig,
    issuer: String,
    state: Mutex<State_>,
    jwks_fetches: AtomicUsize,
    token_requests: AtomicUsize,
}

/// A running mock IdP. Dropping it stops the server.
pub struct MockIdp {
    shared: Arc<Shared>,
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl MockIdp {
    /// Starts an IdP with [`MockIdpConfig::default`] on `127.0.0.1:0`.
    pub async fn start() -> std::io::Result<Self> {
        Self::start_with(MockIdpConfig::default()).await
    }

    /// Starts an IdP with `config` on `127.0.0.1:0`.
    pub async fn start_with(config: MockIdpConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        Self::serve(listener, config)
    }

    /// Serves on an already bound listener (used by the standalone binary).
    pub fn serve(listener: TcpListener, config: MockIdpConfig) -> std::io::Result<Self> {
        let addr = listener.local_addr()?;
        let issuer = config
            .issuer
            .clone()
            .unwrap_or_else(|| format!("http://{addr}"))
            .trim_end_matches('/')
            .to_owned();
        let first = pooled_key(0);
        let shared = Arc::new(Shared {
            config,
            issuer,
            state: Mutex::new(State_ {
                published: vec![Arc::clone(&first)],
                signing: first,
                next_key_index: 1,
                user: MockUser::default(),
                personas: HashMap::new(),
                deny: false,
                codes: HashMap::new(),
                access_tokens: HashMap::new(),
                refresh_tokens: HashMap::new(),
                tamper: None,
                userinfo_sub_override: None,
                groups_in_id_token: true,
                groups_in_userinfo: true,
                last_authorize: None,
            }),
            jwks_fetches: AtomicUsize::new(0),
            token_requests: AtomicUsize::new(0),
        });
        let router = router(Arc::clone(&shared));
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            shared,
            addr,
            shutdown: Some(tx),
            task: Some(task),
        })
    }

    /// Issuer URL (no trailing slash); also the base URL of all endpoints.
    pub fn issuer(&self) -> &str {
        &self.shared.issuer
    }

    /// Bound socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn client_id(&self) -> &str {
        &self.shared.config.client_id
    }

    pub fn client_secret(&self) -> &str {
        &self.shared.config.client_secret
    }

    pub fn config(&self) -> &MockIdpConfig {
        &self.shared.config
    }

    /// Sets the user that subsequent `/authorize` requests auto-approve.
    pub fn set_user(&self, user: MockUser) {
        self.shared.state.lock().user = user;
    }

    pub fn current_user(&self) -> MockUser {
        self.shared.state.lock().user.clone()
    }

    /// Registers a persona selectable via `login_hint=<sub or email>` on `/authorize`.
    pub fn add_persona(&self, user: MockUser) {
        self.shared
            .state
            .lock()
            .personas
            .insert(user.sub.clone(), user);
    }

    /// When true, `/authorize` redirects back with `error=access_denied`.
    pub fn set_deny_authorization(&self, deny: bool) {
        self.shared.state.lock().deny = deny;
    }

    /// Adds a new signing key to the JWKS and signs subsequent tokens with it. Old keys stay published until
    /// [`MockIdp::retire_key`]. Returns the new `kid`.
    pub fn rotate_key(&self) -> String {
        let mut st = self.shared.state.lock();
        let key = pooled_key(st.next_key_index);
        st.next_key_index += 1;
        st.published.push(Arc::clone(&key));
        st.signing = Arc::clone(&key);
        key.kid.clone()
    }

    /// Removes a key from the JWKS (it is still used for signing if it is the current key).
    pub fn retire_key(&self, kid: &str) {
        self.shared.state.lock().published.retain(|k| k.kid != kid);
    }

    /// `kid` of the current signing key.
    pub fn current_kid(&self) -> String {
        self.shared.state.lock().signing.kid.clone()
    }

    /// `kid`s currently published in the JWKS.
    pub fn published_kids(&self) -> Vec<String> {
        self.shared
            .state
            .lock()
            .published
            .iter()
            .map(|k| k.kid.clone())
            .collect()
    }

    /// The JWKS document as served.
    pub fn jwks(&self) -> Value {
        jwks_document(&self.shared.state.lock())
    }

    /// Applies `tamper` to the next issued id_token only.
    pub fn tamper_next_id_token(&self, tamper: Tamper) {
        self.shared.state.lock().tamper = Some(tamper);
    }

    /// Makes `/userinfo` return this `sub` instead of the token's subject (`None` restores normal behaviour).
    pub fn set_userinfo_sub_override(&self, sub: Option<String>) {
        self.shared.state.lock().userinfo_sub_override = sub;
    }

    /// Whether the groups claim is included in id_tokens (default true).
    pub fn set_groups_in_id_token(&self, include: bool) {
        self.shared.state.lock().groups_in_id_token = include;
    }

    /// Whether the groups claim is included in userinfo responses (default true).
    pub fn set_groups_in_userinfo(&self, include: bool) {
        self.shared.state.lock().groups_in_userinfo = include;
    }

    /// Number of JWKS document fetches so far.
    pub fn jwks_fetch_count(&self) -> usize {
        self.shared.jwks_fetches.load(Ordering::SeqCst)
    }

    /// Number of `/token` requests so far (successful or not).
    pub fn token_request_count(&self) -> usize {
        self.shared.token_requests.load(Ordering::SeqCst)
    }

    /// Query parameters of the most recent `/authorize` request.
    pub fn last_authorize_params(&self) -> Option<HashMap<String, String>> {
        self.shared.state.lock().last_authorize.clone()
    }

    /// Stops the server and waits for it to exit.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for MockIdp {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// `BASE64URL(SHA-256(verifier))` — the PKCE S256 code challenge.
pub fn pkce_s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token(prefix: &str) -> String {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).expect("system RNG");
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(buf))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn jwks_document(st: &State_) -> Value {
    json!({"keys": st.published.iter().map(|k| k.jwk.clone()).collect::<Vec<_>>()})
}

fn router(shared: Arc<Shared>) -> Router {
    let mut r = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/authorize", get(authorize))
        .route("/token", axum::routing::post(token))
        .route("/userinfo", get(userinfo).post(userinfo));
    if shared.config.control_api {
        r = r.route("/_mock/user", put(control_set_user));
    }
    r.with_state(shared)
}

async fn discovery(State(s): State<Arc<Shared>>) -> Json<Value> {
    let iss = &s.issuer;
    Json(json!({
        "issuer": iss,
        "authorization_endpoint": format!("{iss}/authorize"),
        "token_endpoint": format!("{iss}/token"),
        "userinfo_endpoint": format!("{iss}/userinfo"),
        "jwks_uri": format!("{iss}/jwks"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "scopes_supported": ["openid", "email", "profile", "offline_access"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
        "code_challenge_methods_supported": ["S256"],
        "claims_supported": ["iss", "sub", "aud", "azp", "exp", "iat", "auth_time", "nonce", "email",
                             "email_verified", "name", "preferred_username", s.config.groups_claim],
        "authorization_response_iss_parameter_supported": true,
    }))
}

async fn jwks(State(s): State<Arc<Shared>>) -> Json<Value> {
    s.jwks_fetches.fetch_add(1, Ordering::SeqCst);
    Json(jwks_document(&s.state.lock()))
}

fn redirect_with(redirect_uri: &str, params: &[(&str, &str)]) -> Response {
    // redirect_uri was validated as an absolute URL before calling this.
    let mut url = url::Url::parse(redirect_uri).expect("validated redirect_uri");
    {
        let mut q = url.query_pairs_mut();
        for (k, v) in params {
            q.append_pair(k, v);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

async fn authorize(
    State(s): State<Arc<Shared>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let mut st = s.state.lock();
    st.last_authorize = Some(params.clone());
    let p = |k: &str| params.get(k).map(String::as_str);

    if p("client_id") != Some(s.config.client_id.as_str()) {
        return (StatusCode::BAD_REQUEST, "unknown client_id").into_response();
    }
    let Some(redirect_uri) = p("redirect_uri") else {
        return (StatusCode::BAD_REQUEST, "missing redirect_uri").into_response();
    };
    if url::Url::parse(redirect_uri).is_err()
        || s.config
            .allowed_redirect_uris
            .as_ref()
            .is_some_and(|allowed| !allowed.iter().any(|a| a == redirect_uri))
    {
        return (StatusCode::BAD_REQUEST, "redirect_uri not allowed").into_response();
    }
    let state = p("state");
    let fail = |error: &str, desc: &str| {
        let mut out = vec![("error", error), ("error_description", desc)];
        if let Some(state) = state {
            out.push(("state", state));
        }
        out.push(("iss", s.issuer.as_str()));
        redirect_with(redirect_uri, &out)
    };

    if p("response_type") != Some("code") {
        return fail("unsupported_response_type", "only response_type=code");
    }
    if p("response_mode").is_some_and(|m| m != "query") {
        return fail("invalid_request", "only response_mode=query");
    }
    if !p("scope").is_some_and(|sc| sc.split(' ').any(|x| x == "openid")) {
        return fail("invalid_scope", "scope must include openid");
    }
    let challenge = p("code_challenge").map(str::to_owned);
    match (&challenge, p("code_challenge_method")) {
        (Some(_), Some("S256")) => {}
        (Some(_), _) => return fail("invalid_request", "code_challenge_method must be S256"),
        (None, _) if s.config.require_pkce => {
            return fail("invalid_request", "PKCE code_challenge required")
        }
        (None, _) => {}
    }
    if st.deny {
        return fail("access_denied", "user denied the request");
    }

    let user = p("login_hint")
        .and_then(|hint| {
            st.personas
                .values()
                .find(|u| u.sub == hint || u.email == hint)
                .cloned()
        })
        .unwrap_or_else(|| st.user.clone());
    let code = random_token("mock-code-");
    st.codes.insert(
        code.clone(),
        CodeGrant {
            client_id: s.config.client_id.clone(),
            redirect_uri: redirect_uri.to_owned(),
            code_challenge: challenge,
            nonce: p("nonce").map(str::to_owned),
            scope: p("scope").unwrap_or_default().to_owned(),
            user,
            auth_time: now_secs(),
            created: Instant::now(),
        },
    );
    drop(st);

    let mut out = vec![("code", code.as_str())];
    if let Some(state) = state {
        out.push(("state", state));
    }
    out.push(("iss", s.issuer.as_str()));
    redirect_with(redirect_uri, &out)
}

fn token_error(status: StatusCode, error: &str, desc: &str) -> Response {
    let body = Json(json!({"error": error, "error_description": desc}));
    if status == StatusCode::UNAUTHORIZED {
        (
            status,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"mock-idp\"")],
            body,
        )
            .into_response()
    } else {
        (status, body).into_response()
    }
}

fn form_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("v={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// Returns the authenticated client_id (client_secret_basic or client_secret_post).
fn authenticate_client(
    s: &Shared,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> Option<String> {
    let (id, secret) = if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let b64 = auth.strip_prefix("Basic ")?;
        let decoded = String::from_utf8(STANDARD.decode(b64.trim()).ok()?).ok()?;
        let (id, secret) = decoded.split_once(':')?;
        (form_decode(id), form_decode(secret))
    } else {
        (
            form.get("client_id")?.clone(),
            form.get("client_secret")?.clone(),
        )
    };
    (id == s.config.client_id && secret == s.config.client_secret).then_some(id)
}

async fn token(
    State(s): State<Arc<Shared>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    s.token_requests.fetch_add(1, Ordering::SeqCst);
    let Some(client_id) = authenticate_client(&s, &headers, &form) else {
        return token_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "client authentication failed",
        );
    };
    let f = |k: &str| form.get(k).map(String::as_str);
    let mut st = s.state.lock();

    let (user, scope, auth_time, nonce) = match f("grant_type") {
        Some("authorization_code") => {
            let Some(grant) = f("code").and_then(|c| st.codes.remove(c)) else {
                return token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "unknown or used code",
                );
            };
            if grant.created.elapsed() > CODE_TTL {
                return token_error(StatusCode::BAD_REQUEST, "invalid_grant", "code expired");
            }
            if grant.client_id != client_id {
                return token_error(StatusCode::BAD_REQUEST, "invalid_grant", "client mismatch");
            }
            if f("redirect_uri") != Some(grant.redirect_uri.as_str()) {
                return token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri mismatch",
                );
            }
            match (&grant.code_challenge, f("code_verifier")) {
                (Some(challenge), Some(verifier)) => {
                    let ok_syntax = (43..=128).contains(&verifier.len())
                        && verifier
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b));
                    if !ok_syntax || pkce_s256(verifier) != *challenge {
                        return token_error(
                            StatusCode::BAD_REQUEST,
                            "invalid_grant",
                            "PKCE verification failed",
                        );
                    }
                }
                (Some(_), None) => {
                    return token_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "code_verifier required",
                    )
                }
                (None, Some(_)) => {
                    return token_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "unexpected code_verifier",
                    )
                }
                (None, None) => {}
            }
            (grant.user, grant.scope, grant.auth_time, grant.nonce)
        }
        Some("refresh_token") if s.config.issue_refresh_tokens => {
            let Some(grant) = f("refresh_token")
                .and_then(|t| st.refresh_tokens.remove(t))
                .filter(|g| g.expires > Instant::now())
            else {
                return token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "unknown refresh_token",
                );
            };
            (grant.user, grant.scope, grant.auth_time, None)
        }
        _ => {
            return token_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "unsupported grant_type",
            )
        }
    };

    let id_token = issue_id_token(&s, &mut st, &user, nonce.as_deref(), auth_time);
    let access_token = random_token("mock-at-");
    st.access_tokens.insert(
        access_token.clone(),
        TokenGrant {
            user: user.clone(),
            scope: scope.clone(),
            auth_time,
            expires: Instant::now() + s.config.access_token_ttl,
        },
    );
    let mut body = json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": s.config.access_token_ttl.as_secs(),
        "id_token": id_token,
        "scope": scope,
    });
    if s.config.issue_refresh_tokens {
        let refresh = random_token("mock-rt-");
        st.refresh_tokens.insert(
            refresh.clone(),
            TokenGrant {
                user,
                scope,
                auth_time,
                expires: Instant::now() + Duration::from_secs(86_400),
            },
        );
        body["refresh_token"] = Value::String(refresh);
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

fn user_claims(s: &Shared, user: &MockUser, include_groups: bool) -> Map<String, Value> {
    let mut c = Map::new();
    c.insert("sub".into(), json!(user.sub));
    c.insert("email".into(), json!(user.email));
    c.insert("email_verified".into(), json!(true));
    c.insert("name".into(), json!(user.name));
    c.insert("preferred_username".into(), json!(user.sub));
    if include_groups {
        c.insert(s.config.groups_claim.clone(), json!(user.groups));
    }
    for (k, v) in &user.extra_claims {
        c.insert(k.clone(), v.clone());
    }
    c
}

fn issue_id_token(
    s: &Shared,
    st: &mut State_,
    user: &MockUser,
    nonce: Option<&str>,
    auth_time: u64,
) -> String {
    let tamper = st.tamper.take();
    let now = now_secs();
    let mut c = user_claims(s, user, st.groups_in_id_token);
    c.insert("iss".into(), json!(s.issuer));
    c.insert("aud".into(), json!(s.config.client_id));
    c.insert("azp".into(), json!(s.config.client_id));
    c.insert("iat".into(), json!(now));
    c.insert("exp".into(), json!(now + s.config.id_token_ttl.as_secs()));
    c.insert("auth_time".into(), json!(auth_time));
    if let Some(n) = nonce {
        c.insert("nonce".into(), json!(n));
    }
    let mut key = Arc::clone(&st.signing);
    match tamper {
        Some(Tamper::WrongAudience) => {
            c.insert("aud".into(), json!("some-other-client"));
        }
        Some(Tamper::WrongIssuer) => {
            c.insert("iss".into(), json!(format!("{}/evil", s.issuer)));
        }
        Some(Tamper::Expired) => {
            c.insert("iat".into(), json!(now - 1200));
            c.insert("exp".into(), json!(now - 600));
        }
        Some(Tamper::IssuedInFuture) => {
            c.insert("iat".into(), json!(now + 3600));
            c.insert("exp".into(), json!(now + 7200));
        }
        Some(Tamper::WrongNonce) => {
            c.insert("nonce".into(), json!("wrong-nonce"));
        }
        Some(Tamper::MissingNonce) => {
            c.remove("nonce");
        }
        Some(Tamper::UnpublishedKey) => key = pooled_key(st.next_key_index),
        Some(Tamper::BadSignature | Tamper::AlgNone) | None => {}
    }
    let claims = Value::Object(c);
    if tamper == Some(Tamper::AlgNone) {
        let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let p = URL_SAFE_NO_PAD.encode(claims.to_string());
        return format!("{h}.{p}.");
    }
    let header = json!({"alg": "RS256", "typ": "JWT", "kid": key.kid});
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let digest = Sha256::digest(input.as_bytes());
    let mut sig = key
        .key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &digest)
        .expect("RSA sign");
    if tamper == Some(Tamper::BadSignature) {
        sig[10] ^= 0x55;
    }
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

async fn userinfo(State(s): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let unauthorized = || {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer error=\"invalid_token\"")],
        )
            .into_response()
    };
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return unauthorized();
    };
    let st = s.state.lock();
    let Some(grant) = st.access_tokens.get(token.trim()) else {
        return unauthorized();
    };
    if grant.expires < Instant::now() {
        return unauthorized();
    }
    let mut c = user_claims(&s, &grant.user, st.groups_in_userinfo);
    if let Some(sub) = &st.userinfo_sub_override {
        c.insert("sub".into(), json!(sub));
    }
    Json(Value::Object(c)).into_response()
}

async fn control_set_user(State(s): State<Arc<Shared>>, Json(body): Json<Value>) -> Response {
    let mut st = s.state.lock();
    // `{"sub": "x"}` alone selects a registered persona; anything else is a full user definition.
    if let Some(sub) = body.get("sub").and_then(Value::as_str) {
        if body.as_object().is_some_and(|o| o.len() == 1) {
            if let Some(p) = st.personas.get(sub).cloned() {
                st.user = p;
                return StatusCode::NO_CONTENT.into_response();
            }
        }
    }
    match serde_json::from_value::<MockUser>(body) {
        Ok(u) => {
            st.user = u;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};

    const REDIRECT: &str = "http://127.0.0.1:1/auth/callback";
    const VERIFIER: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ";

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    async fn discover(idp: &MockIdp) -> Value {
        client()
            .get(format!("{}/.well-known/openid-configuration", idp.issuer()))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Runs /authorize and returns the redirect `Location` query parameters.
    async fn authorize(idp: &MockIdp, extra: &[(&str, &str)]) -> HashMap<String, String> {
        let disc = discover(idp).await;
        let challenge = pkce_s256(VERIFIER);
        let mut q: Vec<(&str, &str)> = vec![
            ("response_type", "code"),
            ("client_id", idp.client_id()),
            ("redirect_uri", REDIRECT),
            ("scope", "openid email profile"),
            ("state", "st-123"),
            ("nonce", "n-456"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("response_mode", "query"),
        ];
        for (k, v) in extra {
            q.retain(|(qk, _)| qk != k);
            q.push((k, v));
        }
        let resp = client()
            .get(disc["authorization_endpoint"].as_str().unwrap())
            .query(&q)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let loc = resp.headers()[header::LOCATION].to_str().unwrap();
        assert!(loc.starts_with(REDIRECT), "{loc}");
        url::Url::parse(loc)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    async fn exchange(idp: &MockIdp, code: &str, verifier: &str) -> reqwest::Response {
        client()
            .post(format!("{}/token", idp.issuer()))
            .basic_auth(idp.client_id(), Some(idp.client_secret()))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", verifier),
            ])
            .send()
            .await
            .unwrap()
    }

    async fn login(idp: &MockIdp) -> Value {
        let params = authorize(idp, &[]).await;
        let resp = exchange(idp, &params["code"], VERIFIER).await;
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json().await.unwrap()
    }

    #[derive(Debug, Deserialize)]
    struct Claims {
        iss: String,
        sub: String,
        azp: String,
        nonce: Option<String>,
        email: String,
        groups: Option<Vec<String>>,
    }

    async fn verify(idp: &MockIdp, id_token: &str) -> jsonwebtoken::errors::Result<Claims> {
        let header = jsonwebtoken::decode_header(id_token)?;
        let jwks: jsonwebtoken::jwk::JwkSet = client()
            .get(discover(idp).await["jwks_uri"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let jwk = jwks
            .find(header.kid.as_deref().unwrap_or_default())
            .ok_or(jsonwebtoken::errors::ErrorKind::InvalidKeyFormat)?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_audience(&[idp.client_id()]);
        v.set_issuer(&[idp.issuer()]);
        v.leeway = 0;
        Ok(jsonwebtoken::decode::<Claims>(id_token, &DecodingKey::from_jwk(jwk)?, &v)?.claims)
    }

    #[tokio::test]
    async fn full_flow_discovery_authorize_token_verify_userinfo() {
        let idp = MockIdp::start().await.unwrap();
        idp.set_user(
            MockUser::new("alice")
                .with_email("alice@example.org")
                .with_groups(["tagdrive-admins"]),
        );
        let disc = discover(&idp).await;
        assert_eq!(disc["issuer"], idp.issuer());
        assert_eq!(disc["code_challenge_methods_supported"], json!(["S256"]));

        let params = authorize(&idp, &[]).await;
        assert_eq!(params["state"], "st-123");
        assert_eq!(params["iss"], idp.issuer());
        assert_eq!(
            idp.last_authorize_params().unwrap()["nonce"],
            "n-456".to_owned()
        );

        let resp = exchange(&idp, &params["code"], VERIFIER).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let tok: Value = resp.json().await.unwrap();
        assert_eq!(tok["token_type"], "Bearer");
        assert!(tok.get("refresh_token").is_none());

        let claims = verify(&idp, tok["id_token"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(claims.iss, idp.issuer());
        assert_eq!(claims.sub, "alice");
        assert_eq!(claims.azp, idp.client_id());
        assert_eq!(claims.nonce.as_deref(), Some("n-456"));
        assert_eq!(claims.email, "alice@example.org");
        assert_eq!(claims.groups, Some(vec!["tagdrive-admins".to_owned()]));
        assert_eq!(idp.jwks_fetch_count(), 1);

        let ui: Value = client()
            .get(disc["userinfo_endpoint"].as_str().unwrap())
            .bearer_auth(tok["access_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ui["sub"], "alice");
        assert_eq!(ui["groups"], json!(["tagdrive-admins"]));

        // Code is single use.
        let again = exchange(&idp, &params["code"], VERIFIER).await;
        assert_eq!(again.status(), StatusCode::BAD_REQUEST);
        idp.shutdown().await;
    }

    #[tokio::test]
    async fn pkce_and_client_auth_enforced() {
        let idp = MockIdp::start().await.unwrap();
        let params = authorize(&idp, &[]).await;
        let wrong = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
        assert_eq!(
            exchange(&idp, &params["code"], wrong).await.status(),
            StatusCode::BAD_REQUEST
        );

        let params = authorize(&idp, &[]).await;
        let resp = client()
            .post(format!("{}/token", idp.issuer()))
            .basic_auth(idp.client_id(), Some("wrong-secret"))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", params["code"].as_str()),
                ("redirect_uri", REDIRECT),
                ("code_verifier", VERIFIER),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Wrong redirect_uri (client_secret_post auth).
        let params = authorize(&idp, &[]).await;
        let resp = client()
            .post(format!("{}/token", idp.issuer()))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", params["code"].as_str()),
                ("redirect_uri", "http://127.0.0.1:1/other"),
                ("code_verifier", VERIFIER),
                ("client_id", idp.client_id()),
                ("client_secret", idp.client_secret()),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Non-query response_mode and plain PKCE rejected via error redirect.
        let p = authorize(&idp, &[("response_mode", "fragment")]).await;
        assert_eq!(p["error"], "invalid_request");
        assert_eq!(p["state"], "st-123");
        let p = authorize(&idp, &[("code_challenge_method", "plain")]).await;
        assert_eq!(p["error"], "invalid_request");
        assert_eq!(idp.token_request_count(), 3);
    }

    #[tokio::test]
    async fn tampered_tokens_fail_verification() {
        let idp = MockIdp::start().await.unwrap();
        assert!(
            verify(&idp, login(&idp).await["id_token"].as_str().unwrap())
                .await
                .is_ok()
        );
        for t in [
            Tamper::BadSignature,
            Tamper::WrongAudience,
            Tamper::WrongIssuer,
            Tamper::AlgNone,
            Tamper::Expired,
            Tamper::UnpublishedKey,
        ] {
            idp.tamper_next_id_token(t);
            let tok = login(&idp).await;
            let res = verify(&idp, tok["id_token"].as_str().unwrap()).await;
            assert!(res.is_err(), "{t:?} verified: {res:?}");
        }
        idp.tamper_next_id_token(Tamper::WrongNonce);
        let c = verify(&idp, login(&idp).await["id_token"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(c.nonce.as_deref(), Some("wrong-nonce"));
        idp.tamper_next_id_token(Tamper::MissingNonce);
        let c = verify(&idp, login(&idp).await["id_token"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(c.nonce, None);
        // One-shot: the next token is fine again.
        assert!(
            verify(&idp, login(&idp).await["id_token"].as_str().unwrap())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn key_rotation_publishes_new_kid() {
        let idp = MockIdp::start().await.unwrap();
        let old = idp.current_kid();
        let new = idp.rotate_key();
        assert_ne!(old, new);
        assert_eq!(idp.published_kids(), vec![old.clone(), new.clone()]);
        let tok = login(&idp).await;
        let header = jsonwebtoken::decode_header(tok["id_token"].as_str().unwrap()).unwrap();
        assert_eq!(header.kid.as_deref(), Some(new.as_str()));
        assert!(verify(&idp, tok["id_token"].as_str().unwrap())
            .await
            .is_ok());
        idp.retire_key(&old);
        assert_eq!(idp.published_kids(), vec![new]);
    }

    #[tokio::test]
    async fn userinfo_sub_override_groups_placement_and_refresh() {
        let idp = MockIdp::start_with(MockIdpConfig {
            issue_refresh_tokens: true,
            ..Default::default()
        })
        .await
        .unwrap();
        idp.set_user(MockUser::new("bob").with_groups(["g1"]));
        idp.set_groups_in_id_token(false);
        idp.set_userinfo_sub_override(Some("mallory".into()));
        let tok = login(&idp).await;
        let claims = verify(&idp, tok["id_token"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(claims.groups, None);
        let ui: Value = client()
            .get(format!("{}/userinfo", idp.issuer()))
            .bearer_auth(tok["access_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ui["sub"], "mallory");
        assert_eq!(ui["groups"], json!(["g1"]));

        let bad = client()
            .get(format!("{}/userinfo", idp.issuer()))
            .bearer_auth("nope")
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

        let refreshed: Value = client()
            .post(format!("{}/token", idp.issuer()))
            .basic_auth(idp.client_id(), Some(idp.client_secret()))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", tok["refresh_token"].as_str().unwrap()),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let claims = verify(&idp, refreshed["id_token"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(claims.sub, "bob");
        assert_eq!(claims.nonce, None);
    }

    #[tokio::test]
    async fn personas_deny_and_control_api() {
        let idp = MockIdp::start_with(MockIdpConfig {
            control_api: true,
            ..Default::default()
        })
        .await
        .unwrap();
        idp.add_persona(MockUser::new("admin").with_groups(["tagdrive-admins"]));
        let p = authorize(&idp, &[("login_hint", "admin@example.test")]).await;
        let tok: Value = exchange(&idp, &p["code"], VERIFIER)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            verify(&idp, tok["id_token"].as_str().unwrap())
                .await
                .unwrap()
                .sub,
            "admin"
        );

        let resp = client()
            .put(format!("{}/_mock/user", idp.issuer()))
            .json(&json!({"sub": "admin"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(idp.current_user().sub, "admin");

        idp.set_deny_authorization(true);
        assert_eq!(authorize(&idp, &[]).await["error"], "access_denied");
    }
}
