//! OpenAPI 3.1 document of the HTTP API, generated from the `#[utoipa::path]` annotations of the handlers.
//!
//! Served at `GET /api/v1/openapi.json` (public) and committed as `docs/openapi.json` (`cargo xtask openapi`;
//! `tests/ac_openapi.rs` fails when the two drift apart). Routes implemented outside `src/api` (`/auth/*`) are
//! documented by the stubs at the bottom of this file.
//!
//! [`Common`] adds what every operation shares instead of repeating it on each handler: the security schemes,
//! `401` on operations accepting a token or session, `403 csrf` on operations requiring the CSRF header and `500`.
//!
//! Security requirements used by the handlers: reads `[bearer] | [session]`; writes `[bearer] | [session + csrf]`;
//! session-only routes (tokens, admin) `[session]` / `[session + csrf]`.

use std::sync::OnceLock;

use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use utoipa::openapi::path::Operation;
use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::openapi::{ContentBuilder, Ref, RefOr, ResponseBuilder, Schema};
use utoipa::{Modify, OpenApi, PartialSchema, ToSchema};

use crate::api;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "TagDrive",
        version = env!("CARGO_PKG_VERSION"),
        description = "Self-hosted file storage with labels. All `/api/v1` endpoints except this document require \
            a personal access token (`Authorization: Bearer tdp_…`) or a web session cookie; cookie requests that \
            are not GET/HEAD additionally need `X-TagDrive-Request: 1` and a same-origin `Origin`. Errors are \
            `{\"error\": <code>, \"message\": <text>, \"details\": <json|null>}`. Ids are UUID strings, timestamps \
            unix milliseconds, sizes bytes.",
        license(
            name = "PolyForm-Noncommercial-1.0.0",
            url = "https://polyformproject.org/licenses/noncommercial/1.0.0/"
        ),
    ),
    paths(
        login,
        callback,
        logout,
        api::health::healthz,
        api::health::readyz,
        serve,
        api::me::get_me,
        api::tokens::list,
        api::tokens::create,
        api::tokens::revoke,
        api::admin::overview,
        api::admin::list_users,
        api::admin::update_user,
        api::nodes::root,
        api::nodes::get_node,
        api::nodes::update_node,
        api::nodes::delete_node,
        api::nodes::children,
        api::nodes::path,
        api::nodes::archive,
        api::nodes::tree,
        api::nodes::create_folder,
        api::search::search,
        api::labels::list,
        api::labels::create,
        api::labels::view,
        api::labels::update,
        api::labels::delete,
        api::labels::set_node_labels,
        api::labels::assign,
        api::labels::unassign,
        api::trash::list,
        api::trash::empty,
        api::trash::purge,
        api::trash::restore,
        api::changes::cursor,
        api::changes::list,
        api::blocks::check,
        api::blocks::put_block,
        api::blocks::get_block,
        api::files::create_file,
        api::files::create_revision,
        api::files::manifest,
        api::files::content,
        api::uploads::create,
        api::uploads::status,
        api::uploads::head,
        api::uploads::append,
        api::uploads::complete,
        api::uploads::delete,
    ),
    components(schemas(ErrorBody)),
    modifiers(&Common),
    tags(
        (name = "auth", description = "Web login (OIDC authorization code + PKCE, BFF session cookie)."),
        (name = "health", description = "Liveness and readiness probes."),
        (name = "meta", description = "This document."),
        (name = "me", description = "The authenticated user."),
        (name = "tokens", description = "Personal access tokens (web session only)."),
        (name = "admin", description = "User administration (web session only, admin role)."),
        (name = "nodes", description = "Folders and files. Single-node responses carry `ETag: \"<version>\"`."),
        (name = "labels", description = "Labels and label views."),
        (name = "trash", description = "Trashed nodes."),
        (name = "changes", description = "Per-user change feed with long-poll."),
        (name = "blocks", description = "Content-addressed blocks (BLAKE3, ≤ 4 MiB)."),
        (name = "files", description = "File revisions (manifest commits) and downloads."),
        (name = "uploads", description = "Resumable upload sessions (server-side chunking)."),
    )
)]
struct ApiDoc;

/// The OpenAPI document.
pub fn spec() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

/// The OpenAPI document as pretty JSON with a trailing newline (the exact content of `docs/openapi.json`). Object
/// keys are sorted (utoipa and serde_json maps are `BTreeMap`s), so the output is stable.
pub fn spec_json() -> String {
    let mut s = serde_json::to_string_pretty(&spec()).expect("the OpenAPI document serializes");
    s.push('\n');
    s
}

/// `GET /api/v1/openapi.json`.
#[utoipa::path(
    get,
    path = "/api/v1/openapi.json",
    operation_id = "openapi",
    tag = "meta",
    responses((status = 200, description = "This OpenAPI document.", content_type = "application/json")),
)]
pub async fn serve() -> Response {
    static SPEC: OnceLock<String> = OnceLock::new();
    let body = SPEC.get_or_init(spec_json).as_str();
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response()
}

/// Error body of every non-2xx JSON response.
#[derive(ToSchema)]
#[schema(as = Error)]
#[allow(dead_code)] // Documentation only; the body is written by `crate::error::ApiError`.
pub(crate) struct ErrorBody {
    /// Stable machine-readable code (`snake_case`), e.g. `not_found`, `revision_conflict`.
    error: String,
    /// Human-readable description.
    message: String,
    /// Code-specific data (e.g. `current_revision_id`, missing `hashes`), otherwise `null`.
    #[schema(value_type = Option<Object>, required = true)]
    details: Option<serde_json::Value>,
}

/// Raw bytes (`application/octet-stream` bodies).
pub(crate) struct Binary;

impl PartialSchema for Binary {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .into()
    }
}

impl ToSchema for Binary {}

/// `/healthz` body.
#[derive(ToSchema)]
#[allow(dead_code)] // Documentation only; written with `serde_json::json!`.
pub(crate) struct Health {
    /// `ok`.
    status: String,
}

/// `/readyz` body.
#[derive(ToSchema)]
#[allow(dead_code)] // Documentation only; written with `serde_json::json!`.
pub(crate) struct Ready {
    /// `ready`.
    status: String,
    /// Non-fatal conditions, e.g. `low_free_space`.
    warnings: Vec<String>,
}

/// Security schemes and the responses shared by all operations.
struct Common;

impl Modify for Common {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("tdp_…")
                    .description(Some(
                        "Personal access token (`POST /api/v1/tokens`). Not accepted on session-only routes \
                         (tokens, admin).",
                    ))
                    .build(),
            ),
        );
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                "__Host-td_session",
                "Web session cookie set by `/auth/callback` (`td_session` when the server runs with \
                 `allow_insecure_http`).",
            ))),
        );
        components.add_security_scheme(
            "csrf",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "X-TagDrive-Request",
                "Must be `1` on cookie-authenticated requests other than GET/HEAD/OPTIONS, together with an \
                 `Origin` equal to the server's public origin; otherwise 403 `csrf`.",
            ))),
        );
        for (name, description) in [
            (
                "Unauthorized",
                "`unauthenticated`: no credentials; `invalid_token`: invalid, expired or revoked token or \
                 session; `reauth_required`: the identity provider must be consulted again (log in).",
            ),
            ("Forbidden", "`account_disabled`: the account has been disabled."),
            (
                "ForbiddenCsrf",
                "`csrf`: cookie request without `X-TagDrive-Request: 1` or with a foreign `Origin`; \
                 `account_disabled`: the account has been disabled.",
            ),
            ("Internal", "`internal`: unexpected server error."),
        ] {
            components.responses.insert(
                name.to_owned(),
                RefOr::T(error_response(description)),
            );
        }

        for item in openapi.paths.paths.values_mut() {
            let ops = [
                &mut item.get,
                &mut item.head,
                &mut item.post,
                &mut item.put,
                &mut item.patch,
                &mut item.delete,
            ];
            for op in ops.into_iter().flatten() {
                add_common_responses(op);
            }
        }
    }
}

/// `401` + `403` if the operation accepts a token or session (`403` also naming `csrf` if it requires the CSRF
/// header), `500` always; each only unless the operation documents that status itself.
fn add_common_responses(op: &mut Operation) {
    let schemes = security_schemes(op);
    let csrf = schemes.iter().any(|s| s == "csrf");
    let responses = &mut op.responses.responses;
    if schemes.iter().any(|s| s == "bearer" || s == "session") {
        responses
            .entry("401".to_owned())
            .or_insert_with(|| RefOr::Ref(Ref::from_response_name("Unauthorized")));
    }
    if !schemes.is_empty() {
        let forbidden = if csrf { "ForbiddenCsrf" } else { "Forbidden" };
        responses
            .entry("403".to_owned())
            .or_insert_with(|| RefOr::Ref(Ref::from_response_name(forbidden)));
    }
    responses
        .entry("500".to_owned())
        .or_insert_with(|| RefOr::Ref(Ref::from_response_name("Internal")));
}

/// Names of the security schemes referenced by `op` (the requirement type has no accessors).
fn security_schemes(op: &Operation) -> Vec<String> {
    let Ok(serde_json::Value::Array(reqs)) = serde_json::to_value(&op.security) else {
        return Vec::new();
    };
    reqs.iter()
        .filter_map(serde_json::Value::as_object)
        .flat_map(|r| r.keys().cloned())
        .collect()
}

fn error_response(description: &str) -> utoipa::openapi::Response {
    ResponseBuilder::new()
        .description(description)
        .content(
            "application/json",
            ContentBuilder::new()
                .schema(Some(Ref::from_schema_name("Error")))
                .build(),
        )
        .build()
}

// --- Routes implemented in `crate::auth::oidc` (documentation stubs) ---------------------------------------------

/// Starts a web login: redirects to the identity provider (authorization code + PKCE, `response_mode=query`).
#[utoipa::path(
    get,
    path = "/auth/login",
    tag = "auth",
    params(
        ("return_to" = Option<String>, Query,
            description = "Relative path to return to after login (anything else falls back to `/`)."),
    ),
    responses(
        (status = 303, description = "Redirect to the identity provider; sets the login binding cookie.",
            headers(("Location" = String, description = "Authorization endpoint URL."))),
        (status = 503, description = "`idp_unavailable`: identity provider not discovered yet.", body = ErrorBody),
    ),
)]
#[allow(dead_code)]
fn login() {}

/// Login callback from the identity provider: creates the user on first login and a new web session.
#[utoipa::path(
    get,
    path = "/auth/callback",
    tag = "auth",
    params(
        ("code" = Option<String>, Query, description = "Authorization code."),
        ("state" = Option<String>, Query, description = "Login state issued by `/auth/login`."),
        ("error" = Option<String>, Query, description = "Error reported by the identity provider."),
        ("iss" = Option<String>, Query, description = "Issuer (RFC 9207); must match when present."),
    ),
    responses(
        (status = 303, description = "Login succeeded: redirect to `return_to`; sets the session cookie.",
            headers(("Location" = String, description = "The login's `return_to`."))),
        (status = 400, description = "`invalid_state`: unknown or already used state; `login_expired`; \
            `binding_missing` / `binding_mismatch`: login binding cookie missing or foreign; `invalid_request`: \
            missing authorization code.", body = ErrorBody),
        (status = 401, description = "`login_denied`: the identity provider returned an error; `invalid_issuer`; \
            `token_exchange_failed`; `invalid_id_token`: id token missing or invalid.", body = ErrorBody),
        (status = 403, description = "`account_disabled`.", body = ErrorBody),
        (status = 502, description = "`idp_error`: the identity provider failed.", body = ErrorBody),
        (status = 503, description = "`idp_unavailable`: identity provider not discovered yet.", body = ErrorBody),
    ),
)]
#[allow(dead_code)]
fn callback() {}

/// Ends the web session (cookie cleared).
#[utoipa::path(
    post,
    path = "/auth/logout",
    tag = "auth",
    security(("csrf" = [])),
    responses(
        (status = 204, description = "Logged out: the session (if the cookie is sent) is deleted and the cookie \
            cleared."),
        (status = 403, description = "`csrf`: missing `X-TagDrive-Request: 1` or foreign `Origin`.",
            body = ErrorBody),
    ),
)]
#[allow(dead_code)]
fn logout() {}
