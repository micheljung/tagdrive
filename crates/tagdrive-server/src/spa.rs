//! Embedded web UI (plan D3, AC22) and baseline security headers.
//!
//! `build.rs` copies `web/dist` into `$OUT_DIR/web` (or writes a stub `index.html`); rust-embed compiles it into the
//! binary. [`fallback`] serves it for every path no other route matched:
//!
//! - `/api/…` and `/auth/…` → JSON `404 not_found` (never HTML for API clients);
//! - an embedded file → that file; Vite's content-hashed `assets/*` are `immutable` for a year, everything else
//!   (`index.html`, `favicon.svg`) is `no-cache` with a strong `ETag` (304 on `If-None-Match`);
//! - a missing `assets/*` file → plain 404 (a stale tab must not receive HTML as JavaScript);
//! - anything else (client-side routes such as `/labels`, `/trash`, `/folders/<id>`) → `index.html`.
//!
//! [`security_headers`] adds `nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and the SPA CSP to
//! every response that does not set its own (file content responses keep their `sandbox` CSP).

use std::borrow::Cow;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

use crate::error::ApiError;

#[derive(Embed)]
#[folder = "$OUT_DIR/web"]
struct Assets;

/// True when the binary embeds the placeholder page because `web/dist` was missing at build time.
pub const IS_STUB: bool = matches!(env!("TAGDRIVE_WEB_STUB").as_bytes(), b"1");

/// Content-Security-Policy of the SPA (and default for every other response). The UI uses no inline scripts or
/// styles (Svelte styles are extracted to a file; dynamic values go through CSSOM, which CSP does not restrict).
pub const CSP: &str =
    "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; \
                       font-src 'self'; connect-src 'self'; object-src blob:; base-uri 'none'; \
                       frame-src blob:; frame-ancestors 'none'; form-action 'self'";

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";
const INDEX: &str = "index.html";
/// Vite's output directory for content-hashed files (`build.assetsDir`).
const HASHED_DIR: &str = "assets/";

fn is_backend_path(path: &str) -> bool {
    ["/api", "/auth"]
        .iter()
        .any(|p| path == *p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/')))
}

/// Router fallback: embedded SPA files, `index.html` for client routes, JSON 404 under `/api` and `/auth`.
pub async fn fallback(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    if is_backend_path(path) {
        return ApiError::not_found().into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        let mut r = ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "method not allowed",
        )
        .into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return r;
    }
    let rel = path.trim_start_matches('/');
    let head = method == Method::HEAD;
    if !rel.is_empty() && rel != INDEX {
        if let Some(file) = Assets::get(rel) {
            let cache = if rel.starts_with(HASHED_DIR) {
                IMMUTABLE
            } else {
                NO_CACHE
            };
            return serve(rel, file, cache, &headers, head);
        }
        if rel.starts_with(HASHED_DIR) {
            return (
                StatusCode::NOT_FOUND,
                [(header::CACHE_CONTROL, NO_CACHE)],
                "not found",
            )
                .into_response();
        }
    }
    match Assets::get(INDEX) {
        Some(file) => serve(INDEX, file, NO_CACHE, &headers, head),
        None => ApiError::not_found().into_response(),
    }
}

fn serve(
    name: &str,
    file: rust_embed::EmbeddedFile,
    cache: &'static str,
    req: &HeaderMap,
    head: bool,
) -> Response {
    let hash = file.metadata.sha256_hash();
    let etag = format!("\"{}\"", hex(&hash[..16]));
    let mut res = if if_none_match(req, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let len = file.data.len();
        let body = if head {
            Body::empty()
        } else {
            match file.data {
                Cow::Borrowed(b) => Body::from(b),
                Cow::Owned(v) => Body::from(v),
            }
        };
        let mut r = Response::new(body);
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(content_type(name)),
        );
        r.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        r
    };
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    res
}

fn if_none_match(req: &HeaderMap, etag: &str) -> bool {
    req.get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == etag || t == "*")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Content types of the files Vite emits (no sniffing: `nosniff` is always set).
fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// Adds baseline security headers to every response that does not set them itself.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let defaults: [(HeaderName, &'static str); 4] = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, CSP),
    ];
    for (name, value) in defaults {
        h.entry(name)
            .or_insert_with(|| HeaderValue::from_static(value));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_paths() {
        for p in ["/api", "/api/", "/api/v2/x", "/auth", "/auth/nope"] {
            assert!(is_backend_path(p), "{p}");
        }
        for p in ["/", "/apix", "/authors", "/labels", "/folders/api"] {
            assert!(!is_backend_path(p), "{p}");
        }
    }

    #[test]
    fn content_types() {
        assert_eq!(
            content_type("assets/a-1.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("assets/a.CSS"), "text/css; charset=utf-8");
        assert_eq!(content_type("favicon.svg"), "image/svg+xml");
        assert_eq!(content_type("x.woff2"), "font/woff2");
        assert_eq!(content_type("README"), "application/octet-stream");
    }

    #[test]
    fn etag_matching() {
        let mut h = HeaderMap::new();
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"a\", W/\"b\""),
        );
        assert!(if_none_match(&h, "\"b\""));
        assert!(!if_none_match(&h, "\"c\""));
    }

    #[test]
    fn index_is_embedded() {
        assert!(Assets::get(INDEX).is_some());
    }
}
