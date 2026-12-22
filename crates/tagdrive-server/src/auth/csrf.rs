//! CSRF protection for cookie-authenticated requests (§3.12).
//!
//! Every non-GET/HEAD/OPTIONS request that carries the session cookie and no `Authorization` header must send
//! `X-TagDrive-Request: 1` and an `Origin` equal to the origin of `server.public_url`; otherwise 403 `csrf`.
//! Bearer requests are exempt (browsers cannot attach `Authorization` cross-origin without CORS, which is not
//! offered). `POST /auth/logout` checks unconditionally via [`check`].

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::{get_cookie, Cookies};
use crate::config::Config;
use crate::error::ApiError;
use crate::state::AppState;

pub const CSRF_HEADER: &str = "x-tagdrive-request";

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Validates the CSRF header and `Origin`.
pub fn check(headers: &HeaderMap, config: &Config) -> Result<(), ApiError> {
    let forbidden = || ApiError::forbidden("csrf", "missing or invalid CSRF protection headers");
    if headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(forbidden());
    }
    let expected = config
        .server
        .public_url
        .as_ref()
        .map(|u| u.origin().ascii_serialization())
        .ok_or_else(forbidden)?;
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(o) if o == expected => Ok(()),
        _ => Err(forbidden()),
    }
}

/// Middleware applied to the whole router.
pub async fn middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !is_safe(req.method())
        && !headers.contains_key(header::AUTHORIZATION)
        && get_cookie(headers, Cookies::for_config(state.config()).session).is_some()
    {
        if let Err(e) = check(headers, state.config()) {
            return e.into_response();
        }
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let mut c = Config::default();
        c.server.public_url = Some("https://drive.example/".parse().unwrap());
        c
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn requires_header_and_matching_origin() {
        let c = config();
        assert!(check(&headers(&[]), &c).is_err());
        assert!(check(&headers(&[(CSRF_HEADER, "1")]), &c).is_err());
        assert!(check(
            &headers(&[(CSRF_HEADER, "1"), ("origin", "https://evil.example")]),
            &c
        )
        .is_err());
        assert!(check(
            &headers(&[(CSRF_HEADER, "0"), ("origin", "https://drive.example")]),
            &c
        )
        .is_err());
        assert!(check(
            &headers(&[(CSRF_HEADER, "1"), ("origin", "https://drive.example")]),
            &c
        )
        .is_ok());
    }
}
