//! AC12, AC13 and `ac_auth_*`: OIDC login, sessions, CSRF and personal access tokens against the real binary.

mod common;

use std::time::Duration;

use common::*;
use reqwest::header::COOKIE;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tagdrive_testkit::Tamper;

#[tokio::test]
async fn ac12_oidc_login_jit_provisioning() {
    let srv = TestServer::start().await;
    let b = Browser::new();

    let authorize = b
        .start_login(&srv, "/auth/login?return_to=/files/x%3Fy%3D1")
        .await;
    assert!(authorize.starts_with(srv.idp.issuer()), "{authorize}");
    let p = srv.idp.last_authorize_params();
    assert!(p.is_none(), "IdP not contacted yet");
    let cb = b.authorize(&authorize).await;
    let p = srv.idp.last_authorize_params().unwrap();
    assert_eq!(p["code_challenge_method"], "S256");
    assert_eq!(p["response_mode"], "query");
    assert_eq!(p["redirect_uri"], srv.url("/auth/callback"));
    assert!(p["nonce"].len() >= 43 && p["state"].len() >= 43);
    assert!(p["scope"].split(' ').any(|s| s == "openid"));

    let r = b.client.get(cb).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/files/x?y=1");
    let session = set_cookie_value(r.headers(), SESSION_COOKIE).expect("session cookie");
    assert_eq!(session.len(), 43, "256-bit base64url");
    assert_eq!(
        set_cookie_value(r.headers(), LOGIN_COOKIE).as_deref(),
        Some(""),
        "binding cookie cleared"
    );
    let raw = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(
        raw.iter().any(|c| c.starts_with("td_session=")
            && c.contains("HttpOnly")
            && c.contains("SameSite=Lax")
            && c.contains("Path=/")),
        "{raw:?}"
    );

    let me = srv.me(&b).await;
    assert_eq!(me["email"], "bob@example.test");
    assert_eq!(me["display_name"], "bob");
    assert_eq!(me["is_admin"], false);
    assert_eq!(me["used_bytes"], 0);

    // Keyed by (issuer, sub); the session is stored hashed.
    let n = srv
        .scalar_i64(
            "SELECT COUNT(*) FROM users WHERE issuer = ? AND subject = 'bob' AND last_login_at IS NOT NULL",
            &[Bind::S(srv.idp.issuer())],
        )
        .await;
    assert_eq!(n, 1);
    let plain_rows = srv
        .scalar_i64(
            "SELECT COUNT(*) FROM sessions WHERE id_hash = CAST(? AS BLOB)",
            &[Bind::S(&session)],
        )
        .await;
    assert_eq!(plain_rows, 0, "session secret must not be stored in plain");
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM sessions", &[]).await,
        1
    );
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM oidc_logins", &[])
            .await,
        0,
        "login consumed"
    );

    // Second login of the same subject: same user, no duplicate.
    let b2 = srv.login_as("bob").await;
    assert_eq!(srv.me(&b2).await["id"], me["id"]);
    assert_eq!(srv.scalar_i64("SELECT COUNT(*) FROM users", &[]).await, 1);
}

#[tokio::test]
async fn ac12_oidc_rejects_tampered() {
    let srv = TestServer::start().await;
    for t in [
        Tamper::BadSignature,
        Tamper::WrongAudience,
        Tamper::WrongIssuer,
        Tamper::AlgNone,
        Tamper::Expired,
        Tamper::IssuedInFuture,
        Tamper::WrongNonce,
        Tamper::MissingNonce,
        Tamper::UnpublishedKey,
    ] {
        srv.idp.tamper_next_id_token(t);
        let b = Browser::new();
        let r = b.login(&srv, "/auth/login").await;
        assert!(
            set_cookie_value(r.headers(), SESSION_COOKIE).is_none(),
            "{t:?}"
        );
        assert_eq!(
            set_cookie_value(r.headers(), LOGIN_COOKIE).as_deref(),
            Some(""),
            "binding cookie cleared on error: {t:?}"
        );
        expect_error(r, StatusCode::UNAUTHORIZED, "invalid_id_token").await;
        let me = b.client.get(srv.url("/api/v1/me")).send().await.unwrap();
        assert_eq!(me.status(), StatusCode::UNAUTHORIZED, "{t:?}");
    }
    assert_eq!(srv.scalar_i64("SELECT COUNT(*) FROM users", &[]).await, 0);
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM sessions", &[]).await,
        0
    );

    // Unknown state.
    let b = Browser::new();
    let auth = b.start_login(&srv, "/auth/login").await;
    let cb = b.authorize(&auth).await;
    let forged = cb.replace("state=", "state=x");
    expect_error(
        b.client.get(&forged).send().await.unwrap(),
        StatusCode::BAD_REQUEST,
        "invalid_state",
    )
    .await;
    expect_error(
        b.client
            .get(srv.url("/auth/callback?code=abc"))
            .send()
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "invalid_state",
    )
    .await;

    // Replayed state: first use succeeds, second is rejected.
    let r = b.client.get(&cb).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    expect_error(
        b.client.get(&cb).send().await.unwrap(),
        StatusCode::BAD_REQUEST,
        "invalid_state",
    )
    .await;

    // IdP-reported error.
    srv.idp.set_deny_authorization(true);
    let b = Browser::new();
    let r = b.login(&srv, "/auth/login").await;
    assert_eq!(
        set_cookie_value(r.headers(), LOGIN_COOKIE).as_deref(),
        Some(""),
        "binding cookie cleared on error"
    );
    expect_error(r, StatusCode::UNAUTHORIZED, "login_denied").await;
}

#[tokio::test]
async fn ac12_callback_without_binding_cookie_rejected() {
    let srv = TestServer::start().await;

    // Missing binding cookie: callback opened in a different browser.
    let victim_less = Browser::new();
    let a = Browser::new();
    let auth = a.start_login(&srv, "/auth/login").await;
    let cb = a.authorize(&auth).await;
    let r = victim_less.client.get(&cb).send().await.unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "binding_missing").await;
    // The state is single-use even after a failed attempt.
    expect_error(
        a.client.get(&cb).send().await.unwrap(),
        StatusCode::BAD_REQUEST,
        "invalid_state",
    )
    .await;

    // Mismatched binding cookie: attacker's callback URL in a victim browser that has its own pending login.
    let attacker = Browser::new();
    let auth = attacker.start_login(&srv, "/auth/login").await;
    let attacker_cb = attacker.authorize(&auth).await;
    let victim = Browser::new();
    victim.start_login(&srv, "/auth/login").await;
    let r = victim.client.get(&attacker_cb).send().await.unwrap();
    assert!(
        set_cookie_value(r.headers(), LOGIN_COOKIE).is_none(),
        "the victim's own pending login stays usable"
    );
    expect_error(r, StatusCode::BAD_REQUEST, "binding_mismatch").await;
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM sessions", &[]).await,
        0
    );
}

#[tokio::test]
async fn ac12_return_to_external_rejected() {
    let srv = TestServer::start().await;
    for (rt, want) in [
        ("https%3A%2F%2Fevil.example%2F", "/"),
        ("%2F%2Fevil.example", "/"),
        ("%2F%5Cevil.example", "/"),
        ("evil", "/"),
        ("%2Fcaf%C3%A9", "/"),
        ("%2Fa%20b", "/"),
        ("%2Fa%7Fb", "/"),
        ("%2Flabels%2Fwork", "/labels/work"),
    ] {
        let b = Browser::new();
        let r = b.login(&srv, &format!("/auth/login?return_to={rt}")).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&r), want, "{rt}");
    }
}

#[tokio::test]
async fn ac12_session_rotated_on_login() {
    let srv = TestServer::start().await;
    let b = Browser::new();
    let r = b.login(&srv, "/auth/login").await;
    let first = set_cookie_value(r.headers(), SESSION_COOKIE).unwrap();
    let r = b.login(&srv, "/auth/login").await;
    let second = set_cookie_value(r.headers(), SESSION_COOKIE).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM sessions", &[]).await,
        1,
        "old session deleted"
    );

    let (c, old) = with_session_cookie(&first);
    let r = c
        .get(srv.url("/api/v1/me"))
        .header(COOKIE, old)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
    let (c, new) = with_session_cookie(&second);
    let r = c
        .get(srv.url("/api/v1/me"))
        .header(COOKIE, new)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn ac12_userinfo_sub_mismatch_rejected() {
    let srv = TestServer::start().await;
    srv.idp.set_userinfo_sub_override(Some("mallory".into()));
    let r = Browser::new().login(&srv, "/auth/login").await;
    expect_error(r, StatusCode::UNAUTHORIZED, "userinfo_sub_mismatch").await;
    assert_eq!(srv.scalar_i64("SELECT COUNT(*) FROM users", &[]).await, 0);
    srv.idp.set_userinfo_sub_override(None);
    let r = Browser::new().login(&srv, "/auth/login").await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn ac13_default_quota_on_first_login() {
    let mut srv = TestServer::start_with(&[("QUOTA__DEFAULT_BYTES", "12345")]).await;
    let b = srv.login_as("bob").await;
    let me = srv.me(&b).await;
    assert_eq!(me["quota_bytes"], 12345);
    assert_eq!(me["used_bytes"], 0);

    srv.restart_with(&[("QUOTA__DEFAULT_BYTES", "999")]).await;
    let b = srv.login_as("bob").await;
    assert_eq!(
        srv.me(&b).await["quota_bytes"],
        12345,
        "existing user unchanged"
    );
    let a = srv.login_as("alice").await;
    assert_eq!(
        srv.me(&a).await["quota_bytes"],
        999,
        "new user gets the new default"
    );
}

#[tokio::test]
async fn ac_auth_csrf_required() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let body = json!({"name": "cli"});

    let r = b
        .client
        .post(srv.url("/api/v1/tokens"))
        .json(&body)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    let r = b
        .client
        .post(srv.url("/api/v1/tokens"))
        .header("X-TagDrive-Request", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    let r = b
        .client
        .post(srv.url("/api/v1/tokens"))
        .header("X-TagDrive-Request", "1")
        .header("Origin", "http://evil.example")
        .json(&body)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    // Also enforced on unknown routes and other methods (middleware runs before routing).
    let r = b
        .client
        .delete(srv.url("/api/v1/tokens/whatever"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    let r = b
        .csrf(&srv, b.client.post(srv.url("/api/v1/tokens")))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    // Safe methods need no CSRF header.
    let r = b
        .client
        .get(srv.url("/api/v1/tokens"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Bearer requests are exempt from CSRF (and rejected by the session-only route instead).
    let (_, secret) = srv.create_token(&b, "t2").await;
    let r = plain()
        .post(srv.url("/api/v1/tokens"))
        .bearer_auth(&secret)
        .json(&body)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;

    // Logout requires CSRF too.
    let r = b.client.post(srv.url("/auth/logout")).send().await.unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    let r = plain().post(srv.url("/auth/logout")).send().await.unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
    let r = b
        .csrf(&srv, b.client.post(srv.url("/auth/logout")))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        set_cookie_value(r.headers(), SESSION_COOKIE).as_deref(),
        Some("")
    );
    let r = b.client.get(srv.url("/api/v1/me")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM sessions", &[]).await,
        0
    );
}

#[tokio::test]
async fn ac_auth_token_revoked() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let (id, secret) = srv.create_token(&b, "laptop").await;
    assert!(secret.starts_with("tdp_") && secret.len() == 47, "{secret}");

    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let me: Value = r.json().await.unwrap();
    assert_eq!(me["email"], "bob@example.test");

    // Listing never reveals the secret; last_used_at, 90-day default expiry recorded.
    let list: Value = b
        .client
        .get(srv.url("/api/v1/tokens"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let t = &list["tokens"][0];
    assert_eq!(t["id"], id.as_str());
    assert_eq!(t["name"], "laptop");
    assert!(t.get("token").is_none() && !list.to_string().contains(&secret));
    assert!(secret.starts_with(t["prefix"].as_str().unwrap()));
    assert!(t["last_used_at"].is_i64());
    let lifetime = t["expires_at"].as_i64().unwrap() - t["created_at"].as_i64().unwrap();
    assert_eq!(lifetime, 90 * DAY_MS);
    assert_eq!(
        srv.scalar_i64(
            "SELECT COUNT(*) FROM api_tokens WHERE token_hash = CAST(? AS BLOB)",
            &[Bind::S(&secret)]
        )
        .await,
        0,
        "secret stored hashed only"
    );

    // Garbage and unknown tokens.
    for bad in [
        "nope",
        "tdp_short",
        "tdp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    ] {
        let r = plain()
            .get(srv.url("/api/v1/me"))
            .bearer_auth(bad)
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::UNAUTHORIZED, "invalid_token").await;
    }
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .header("Authorization", "Basic Zm9vOmJhcg==")
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "invalid_token").await;

    // Revoke (session-only, CSRF) → 401; second revoke → 404; foreign user cannot revoke.
    let other = srv.login_as("alice").await;
    let r = other
        .csrf(
            &srv,
            other
                .client
                .delete(srv.url(&format!("/api/v1/tokens/{id}"))),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let r = plain()
        .delete(srv.url(&format!("/api/v1/tokens/{id}")))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    let r = b
        .csrf(
            &srv,
            b.client.delete(srv.url(&format!("/api/v1/tokens/{id}"))),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "invalid_token").await;
    let r = b
        .csrf(
            &srv,
            b.client.delete(srv.url(&format!("/api/v1/tokens/{id}"))),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;

    // Expired token.
    let (id2, secret2) = srv.create_token(&b, "short").await;
    srv.exec(
        "UPDATE api_tokens SET expires_at = ? WHERE id = ?",
        &[Bind::I(now_ms() - 1), Bind::S(&id2)],
    )
    .await;
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret2)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "invalid_token").await;

    // Validation of create.
    for body in [
        json!({"name": ""}),
        json!({"name": "x", "expires_in_days": 0}),
        json!({"name": "x", "expires_in_days": 366}),
    ] {
        let r = b
            .csrf(&srv, b.client.post(srv.url("/api/v1/tokens")))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[tokio::test]
async fn ac_auth_bearer_cannot_manage_tokens() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let (id, secret) = srv.create_token(&b, "cli").await;
    let c = plain();
    let r = c
        .get(srv.url("/api/v1/tokens"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    let r = c
        .post(srv.url("/api/v1/tokens"))
        .bearer_auth(&secret)
        .json(&json!({"name": "minted"}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    let r = c
        .delete(srv.url(&format!("/api/v1/tokens/{id}")))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM api_tokens", &[]).await,
        1
    );
    // Unauthenticated → 401.
    let r = c.get(srv.url("/api/v1/tokens")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
}

#[tokio::test]
async fn ac_auth_session_expiry() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let uid = srv.me(&b).await["id"].as_str().unwrap().to_owned();
    let created = srv
        .scalar_i64(
            "SELECT created_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)],
        )
        .await;
    let abs = srv
        .scalar_i64(
            "SELECT abs_expires_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)],
        )
        .await;
    let idle = srv
        .scalar_i64(
            "SELECT idle_expires_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)],
        )
        .await;
    assert_eq!(abs - created, 30 * DAY_MS);
    assert_eq!(idle - created, 7 * DAY_MS);

    // Touch slides the idle expiry (at most once per minute).
    let now = now_ms();
    srv.exec(
        "UPDATE sessions SET last_seen_at = ?, idle_expires_at = ? WHERE user_id = ?",
        &[Bind::I(now - 120_000), Bind::I(now + 60_000), Bind::S(&uid)],
    )
    .await;
    srv.me(&b).await;
    let idle = srv
        .scalar_i64(
            "SELECT idle_expires_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)],
        )
        .await;
    assert!(idle >= now + 7 * DAY_MS - 1000, "idle expiry extended");
    let seen = srv
        .scalar_i64(
            "SELECT last_seen_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)],
        )
        .await;
    srv.me(&b).await;
    assert_eq!(
        srv.scalar_i64(
            "SELECT last_seen_at FROM sessions WHERE user_id = ?",
            &[Bind::S(&uid)]
        )
        .await,
        seen,
        "no write within a minute"
    );

    // Idle expiry.
    srv.exec(
        "UPDATE sessions SET idle_expires_at = ? WHERE user_id = ?",
        &[Bind::I(now_ms() - 1), Bind::S(&uid)],
    )
    .await;
    let r = b.client.get(srv.url("/api/v1/me")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;

    // Absolute expiry wins even if the idle window is open.
    let b = srv.login_as("bob").await;
    srv.exec(
        "UPDATE sessions SET idle_expires_at = ?, abs_expires_at = ? WHERE user_id = ?",
        &[
            Bind::I(now_ms() + DAY_MS),
            Bind::I(now_ms() - 1),
            Bind::S(&uid),
        ],
    )
    .await;
    let r = b.client.get(srv.url("/api/v1/me")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;

    // Configured lifetimes apply.
    let srv = TestServer::start_with(&[
        ("AUTH__SESSION_IDLE_HOURS", "2"),
        ("AUTH__SESSION_ABSOLUTE_HOURS", "5"),
    ])
    .await;
    srv.login_as("bob").await;
    let created = srv.scalar_i64("SELECT created_at FROM sessions", &[]).await;
    assert_eq!(
        srv.scalar_i64("SELECT abs_expires_at FROM sessions", &[])
            .await
            - created,
        5 * HOUR_MS
    );
    assert_eq!(
        srv.scalar_i64("SELECT idle_expires_at FROM sessions", &[])
            .await
            - created,
        2 * HOUR_MS
    );
}

#[tokio::test]
async fn ac_auth_disabled_user() {
    let srv = TestServer::start().await;
    let admin = srv.login_as("alice").await;
    let bob = srv.login_as("bob").await;
    let bob_id = srv.me(&bob).await["id"].as_str().unwrap().to_owned();
    let (_, secret) = srv.create_token(&bob, "cli").await;

    let r = admin
        .csrf(
            &srv,
            admin
                .client
                .patch(srv.url(&format!("/api/v1/admin/users/{bob_id}"))),
        )
        .json(&json!({"disabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["disabled"], true);

    // Sessions are deleted, PATs rejected, new logins refused.
    let r = bob.client.get(srv.url("/api/v1/me")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "account_disabled").await;
    let r = Browser::new()
        .login(&srv, "/auth/login?login_hint=bob")
        .await;
    assert!(set_cookie_value(r.headers(), SESSION_COOKIE).is_none());
    expect_error(r, StatusCode::FORBIDDEN, "account_disabled").await;

    // Admin cannot disable themselves.
    let alice_id = srv.me(&admin).await["id"].as_str().unwrap().to_owned();
    let r = admin
        .csrf(
            &srv,
            admin
                .client
                .patch(srv.url(&format!("/api/v1/admin/users/{alice_id}"))),
        )
        .json(&json!({"disabled": true}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "cannot_disable_self").await;

    // Re-enable: token works again.
    let r = admin
        .csrf(
            &srv,
            admin
                .client
                .patch(srv.url(&format!("/api/v1/admin/users/{bob_id}"))),
        )
        .json(&json!({"disabled": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn ac_auth_max_offline() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let uid = srv.me(&b).await["id"].as_str().unwrap().to_owned();
    let (_, secret) = srv.create_token(&b, "cli").await;

    srv.exec(
        "UPDATE users SET last_login_at = ? WHERE id = ?",
        &[Bind::I(now_ms() - 31 * DAY_MS), Bind::S(&uid)],
    )
    .await;
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::UNAUTHORIZED, "reauth_required").await;
    assert_eq!(
        body["message"],
        "log in to the web UI once to reactivate your tokens"
    );
    let r = b.client.get(srv.url("/api/v1/me")).send().await.unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "reauth_required").await;

    // Within the window (29 days) the token still works.
    srv.exec(
        "UPDATE users SET last_login_at = ? WHERE id = ?",
        &[Bind::I(now_ms() - 29 * DAY_MS), Bind::S(&uid)],
    )
    .await;
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // A web login reactivates the token.
    srv.exec(
        "UPDATE users SET last_login_at = ? WHERE id = ?",
        &[Bind::I(now_ms() - 31 * DAY_MS), Bind::S(&uid)],
    )
    .await;
    srv.login_as("bob").await;
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn ac_auth_jwks_refresh_rate_limited() {
    let srv = TestServer::start_with(&[("AUTH__JWKS_REFRESH_MIN_SECS", "2")]).await;
    let initial = srv.idp.jwks_fetch_count();
    assert_eq!(initial, 1, "one fetch at discovery");

    // Key rotation: unknown kid triggers one refresh, login succeeds.
    srv.idp.rotate_key();
    let r = Browser::new().login(&srv, "/auth/login").await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(srv.idp.jwks_fetch_count(), initial + 1);
    // Known kid: no fetch.
    let r = Browser::new().login(&srv, "/auth/login").await;
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(srv.idp.jwks_fetch_count(), initial + 1);

    // Unknown kid again within the interval: rejected without fetching.
    for _ in 0..3 {
        srv.idp.tamper_next_id_token(Tamper::UnpublishedKey);
        let r = Browser::new().login(&srv, "/auth/login").await;
        expect_error(r, StatusCode::UNAUTHORIZED, "invalid_id_token").await;
    }
    assert_eq!(
        srv.idp.jwks_fetch_count(),
        initial + 1,
        "refresh rate-limited"
    );

    // After the interval one refresh is allowed again.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    srv.idp.tamper_next_id_token(Tamper::UnpublishedKey);
    let r = Browser::new().login(&srv, "/auth/login").await;
    expect_error(r, StatusCode::UNAUTHORIZED, "invalid_id_token").await;
    assert_eq!(srv.idp.jwks_fetch_count(), initial + 2);
}

#[tokio::test]
async fn ac_auth_malformed_state_rejected_without_db_access() {
    let srv = TestServer::start().await;
    // A pending login whose state does not have the generated format: a callback naming it must be rejected before
    // the single-use `DELETE … RETURNING`, so the row survives.
    let far = now_ms() + HOUR_MS;
    for st in ["short", &"a".repeat(44), &format!("{}+", "a".repeat(42))] {
        srv.exec(
            "INSERT INTO oidc_logins (state, binding_hash, pkce_verifier, nonce, return_to, expires_at)
             VALUES (?, x'00', 'v', 'n', '/', ?)",
            &[Bind::S(st), Bind::I(far)],
        )
        .await;
        let r = plain()
            .get(srv.url(&format!(
                "/auth/callback?state={}&code=abc",
                st.replace('+', "%2B")
            )))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::BAD_REQUEST, "invalid_state").await;
        assert_eq!(
            srv.scalar_i64(
                "SELECT COUNT(*) FROM oidc_logins WHERE state = ?",
                &[Bind::S(st)]
            )
            .await,
            1,
            "{st:?} reached the database"
        );
    }
    assert_eq!(srv.idp.token_request_count(), 0);
}

#[tokio::test]
async fn ac_auth_pending_login_cap() {
    let srv = TestServer::start_with(&[("AUTH__MAX_PENDING_LOGINS", "2")]).await;
    let a = Browser::new();
    let auth_a = a.start_login(&srv, "/auth/login").await;
    Browser::new().start_login(&srv, "/auth/login").await;
    let r = plain().get(srv.url("/auth/login")).send().await.unwrap();
    assert!(set_cookie_value(r.headers(), LOGIN_COOKIE).is_none());
    expect_error(r, StatusCode::SERVICE_UNAVAILABLE, "login_busy").await;
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM oidc_logins", &[])
            .await,
        2
    );

    // Completing a login frees its slot.
    let cb = a.authorize(&auth_a).await;
    let r = a.client.get(cb).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    Browser::new().start_login(&srv, "/auth/login").await;
    expect_error(
        plain().get(srv.url("/auth/login")).send().await.unwrap(),
        StatusCode::SERVICE_UNAVAILABLE,
        "login_busy",
    )
    .await;

    // Expired pending logins do not count, even before cleanup removes them.
    srv.exec(
        "UPDATE oidc_logins SET expires_at = ?",
        &[Bind::I(now_ms() - 1)],
    )
    .await;
    Browser::new().start_login(&srv, "/auth/login").await;
    Browser::new().start_login(&srv, "/auth/login").await;
}

#[tokio::test]
async fn ac_auth_id_token_not_yet_valid_rejected() {
    let srv = TestServer::start().await;
    let now = now_ms() / 1000;
    srv.idp.set_user(bob().with_claim("nbf", json!(now + 3600)));
    let b = Browser::new();
    let r = b.login(&srv, "/auth/login").await;
    assert!(set_cookie_value(r.headers(), SESSION_COOKIE).is_none());
    assert_eq!(
        set_cookie_value(r.headers(), LOGIN_COOKIE).as_deref(),
        Some(""),
        "binding cookie cleared on error"
    );
    expect_error(r, StatusCode::UNAUTHORIZED, "invalid_id_token").await;
    assert_eq!(srv.scalar_i64("SELECT COUNT(*) FROM users", &[]).await, 0);

    // Within the clock-skew leeway it is accepted.
    srv.idp.set_user(bob().with_claim("nbf", json!(now + 30)));
    srv.login_as("bob").await;
}
