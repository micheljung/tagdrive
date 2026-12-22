//! Authentication (§3.12): OIDC login for the web UI (BFF session cookies) and personal access tokens for bearer
//! clients.
//!
//! - [`oidc`]: discovery, `/auth/login`, `/auth/callback`, `/auth/logout`, id_token validation.
//! - [`jwks`]: signing-key cache with rate-limited refresh on unknown `kid`.
//! - [`session`]: session creation, lookup and sliding idle expiry.
//! - [`tokens`]: PAT generation and verification.
//! - [`extract`]: axum extractors [`AuthUser`], [`SessionUser`], [`AdminUser`].
//! - [`csrf`]: CSRF middleware for cookie-authenticated requests.

pub mod csrf;
pub mod extract;
pub mod http;
pub mod jwks;
pub mod oidc;
pub mod session;
pub mod tokens;

use axum::http::{header, HeaderMap, HeaderValue};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::state::AppState;

pub use extract::{AdminUser, AuthUser, AuthVia, SessionUser};

/// Lifetime of a pending login (`oidc_logins` row and binding cookie).
pub const LOGIN_TTL_SECS: i64 = 600;

/// Message of the `reauth_required` error (printed verbatim by the CLI).
pub const REAUTH_MESSAGE: &str = "log in to the web UI once to reactivate your tokens";

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

/// `hours` as milliseconds (saturating).
pub(crate) fn hours_ms(hours: u64) -> i64 {
    i64::try_from(hours)
        .unwrap_or(i64::MAX)
        .saturating_mul(MS_PER_HOUR)
}

/// `days` as milliseconds (saturating).
pub(crate) fn days_ms(days: u64) -> i64 {
    i64::try_from(days)
        .unwrap_or(i64::MAX)
        .saturating_mul(MS_PER_DAY)
}

/// `n` bytes from the OS RNG, base64url without padding.
pub(crate) fn random_b64(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("system RNG unavailable");
    URL_SAFE_NO_PAD.encode(buf)
}

pub(crate) fn sha256(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

/// Constant-time byte comparison (lengths are not secret).
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Cookie names: `__Host-` prefixed with `Secure` for an https public URL; `td_` names without `Secure` in the
/// `allow_insecure_http` development mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cookies {
    pub secure: bool,
    pub session: &'static str,
    pub login: &'static str,
}

impl Cookies {
    pub fn for_config(config: &Config) -> Self {
        if config.secure_cookies() {
            Self {
                secure: true,
                session: "__Host-td_session",
                login: "__Host-td_login",
            }
        } else {
            Self {
                secure: false,
                session: "td_session",
                login: "td_login",
            }
        }
    }

    /// `Set-Cookie` value: `HttpOnly; SameSite=Lax; Path=/` (+ `Secure`), `Max-Age=max_age_secs`.
    pub fn set(&self, name: &str, value: &str, max_age_secs: i64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        let v = format!(
            "{name}={value}; HttpOnly{secure}; SameSite=Lax; Path=/; Max-Age={}",
            max_age_secs.max(0)
        );
        HeaderValue::from_str(&v).expect("cookie values are base64url")
    }

    /// `Set-Cookie` value that deletes `name`.
    pub fn clear(&self, name: &str) -> HeaderValue {
        self.set(name, "", 0)
    }
}

/// Value of cookie `name` from the request's `Cookie` headers.
pub fn get_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

/// Deletes expired sessions and pending logins (periodic maintenance).
pub async fn cleanup_expired(state: &AppState) -> anyhow::Result<(u64, u64)> {
    let now = state.clock().now_ms();
    let mut tx = state.db().begin_write().await?;
    let sessions = tagdrive_db::sessions::delete_expired(&mut tx, now).await?;
    let logins = tagdrive_db::oidc::delete_expired(&mut tx, now).await?;
    tx.commit().await?;
    Ok((sessions, logins))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(url: &str) -> Config {
        let mut c = Config::default();
        c.server.public_url = Some(url.parse().unwrap());
        c.server.allow_insecure_http = true;
        c
    }

    #[test]
    fn cookie_names_follow_public_url_scheme() {
        let s = Cookies::for_config(&config("https://drive.example"));
        assert_eq!(s.session, "__Host-td_session");
        assert_eq!(s.login, "__Host-td_login");
        assert_eq!(
            s.set(s.login, "abc", 600).to_str().unwrap(),
            "__Host-td_login=abc; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=600"
        );
        let i = Cookies::for_config(&config("http://127.0.0.1:1"));
        assert_eq!(i.session, "td_session");
        assert_eq!(
            i.clear(i.login).to_str().unwrap(),
            "td_login=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"
        );
    }

    #[test]
    fn parses_cookie_header() {
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, "a=1; td_session=xyz".parse().unwrap());
        h.append(header::COOKIE, "b=2; empty=".parse().unwrap());
        assert_eq!(get_cookie(&h, "td_session"), Some("xyz"));
        assert_eq!(get_cookie(&h, "b"), Some("2"));
        assert_eq!(get_cookie(&h, "empty"), None);
        assert_eq!(get_cookie(&h, "td"), None);
    }

    #[test]
    fn random_and_hash() {
        let a = random_b64(32);
        assert_eq!(a.len(), 43);
        assert_ne!(a, random_b64(32));
        assert_eq!(sha256(b"x").len(), 32);
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
