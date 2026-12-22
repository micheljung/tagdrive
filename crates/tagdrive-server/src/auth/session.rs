//! Web sessions: 256-bit random cookie value, SHA-256 at rest; idle and absolute expiry (admins capped at
//! `auth.admin_session_hours`); idle expiry slides on use with at most one write per [`TOUCH_INTERVAL_MS`].

use tagdrive_db::sessions::{self, Session};
use tagdrive_db::SqliteConnection;

use super::{hours_ms, random_b64, sha256};
use crate::config::AuthConfig;

/// Minimum interval between `last_seen_at` / idle-expiry writes for one session.
pub const TOUCH_INTERVAL_MS: i64 = 60_000;

/// Absolute lifetime of a new session in ms.
pub fn absolute_lifetime_ms(auth: &AuthConfig, is_admin: bool) -> i64 {
    let abs = hours_ms(auth.session_absolute_hours);
    if is_admin {
        abs.min(hours_ms(auth.admin_session_hours))
    } else {
        abs
    }
}

/// Creates a session row; returns the cookie value (shown only once) and the stored row.
pub async fn create(
    conn: &mut SqliteConnection,
    auth: &AuthConfig,
    user_id: &str,
    is_admin: bool,
    user_agent: Option<&str>,
    now: i64,
) -> tagdrive_db::Result<(String, Session)> {
    let secret = random_b64(32);
    let abs = now.saturating_add(absolute_lifetime_ms(auth, is_admin));
    let idle = now
        .saturating_add(hours_ms(auth.session_idle_hours))
        .min(abs);
    let s = Session {
        id_hash: sha256(secret.as_bytes()),
        user_id: user_id.to_owned(),
        created_at: now,
        last_seen_at: now,
        idle_expires_at: idle,
        abs_expires_at: abs,
        user_agent: user_agent.map(|ua| ua.chars().take(256).collect()),
    };
    sessions::insert(conn, &s).await?;
    Ok((secret, s))
}

/// Whether the session's idle expiry should be pushed forward now.
pub fn needs_touch(s: &Session, now: i64) -> bool {
    now - s.last_seen_at >= TOUCH_INTERVAL_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_lifetime_is_capped() {
        let a = AuthConfig::default();
        assert_eq!(absolute_lifetime_ms(&a, false), 30 * 24 * 3_600_000);
        assert_eq!(absolute_lifetime_ms(&a, true), 12 * 3_600_000);
    }
}
