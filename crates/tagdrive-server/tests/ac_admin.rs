//! AC14: admin role from the IdP claim, admin endpoints (session-only), admin session cap.

mod common;

use common::*;
use reqwest::StatusCode;
use serde_json::{json, Value};

#[tokio::test]
async fn ac14_admin_from_claim() {
    let srv = TestServer::start().await;
    let a = srv.login_as("alice").await;
    let me = srv.me(&a).await;
    assert_eq!(me["is_admin"], true);
    let uid = me["id"].as_str().unwrap().to_owned();
    let r = a
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Admin sessions are capped at auth.admin_session_hours (12 h).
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
    assert_eq!(abs - created, 12 * HOUR_MS);
    assert_eq!(idle, abs, "idle window capped by absolute expiry");

    // Groups only in userinfo: still admin (merged after the sub check).
    srv.idp.set_groups_in_id_token(false);
    let a2 = srv.login_as("alice").await;
    assert_eq!(srv.me(&a2).await["is_admin"], true);
    srv.idp.set_groups_in_id_token(true);

    // Demotion takes effect at the next login.
    srv.idp.add_persona(alice().with_groups(["staff"]));
    let r = a
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "existing session keeps role until next login"
    );
    let demoted = srv.login_as("alice").await;
    assert_eq!(srv.me(&demoted).await["is_admin"], false);
    let r = demoted
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "forbidden").await;
    // The role is read per request, so the older session is demoted as well.
    let r = a
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "forbidden").await;

    // Admin claim as a plain string, custom claim name.
    let srv =
        TestServer::start_with(&[("OIDC__ADMIN_CLAIM", "role"), ("OIDC__ADMIN_VALUE", "boss")])
            .await;
    srv.idp.add_persona(bob().with_claim("role", json!("boss")));
    let b = srv.login_as("bob").await;
    assert_eq!(srv.me(&b).await["is_admin"], true);
    let a = srv.login_as("alice").await;
    assert_eq!(
        srv.me(&a).await["is_admin"],
        false,
        "groups no longer grant admin"
    );
}

#[tokio::test]
async fn ac14_admin_session_cap_on_promotion() {
    // A session created while the user was not an admin is not capped at creation; admin routes enforce the cap.
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let uid = srv.me(&b).await["id"].as_str().unwrap().to_owned();
    srv.exec(
        "UPDATE users SET is_admin = 1 WHERE id = ?",
        &[Bind::S(&uid)],
    )
    .await;
    let r = b
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    srv.exec(
        "UPDATE sessions SET created_at = ? WHERE user_id = ?",
        &[Bind::I(now_ms() - 13 * HOUR_MS), Bind::S(&uid)],
    )
    .await;
    let r = b
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "admin_reauth_required").await;
    // Non-admin routes keep working with that session.
    srv.me(&b).await;
}

#[tokio::test]
async fn ac14_non_admin_forbidden() {
    let srv = TestServer::start().await;
    let b = srv.login_as("bob").await;
    let uid = srv.me(&b).await["id"].as_str().unwrap().to_owned();
    let r = b
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "forbidden").await;
    let r = b
        .csrf(
            &srv,
            b.client
                .patch(srv.url(&format!("/api/v1/admin/users/{uid}"))),
        )
        .json(&json!({"quota_bytes": 1u64 << 40}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "forbidden").await;
    let r = plain()
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
}

#[tokio::test]
async fn ac14_bearer_cannot_admin() {
    let srv = TestServer::start().await;
    let a = srv.login_as("alice").await;
    let uid = srv.me(&a).await["id"].as_str().unwrap().to_owned();
    let (_, secret) = srv.create_token(&a, "admin-cli").await;
    // The PAT itself works for normal routes …
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // … but never for admin routes.
    let r = plain()
        .get(srv.url("/api/v1/admin/users"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    let r = plain()
        .get(srv.url("/api/v1/admin/overview"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
    let r = plain()
        .patch(srv.url(&format!("/api/v1/admin/users/{uid}")))
        .bearer_auth(&secret)
        .json(&json!({"quota_bytes": 1}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "session_required").await;
}

#[tokio::test]
async fn ac14_admin_sets_quota() {
    let srv = TestServer::start().await;
    let a = srv.login_as("alice").await;
    let b = srv.login_as("bob").await;
    let bob_id = srv.me(&b).await["id"].as_str().unwrap().to_owned();

    let r = a
        .csrf(
            &srv,
            a.client
                .patch(srv.url(&format!("/api/v1/admin/users/{bob_id}"))),
        )
        .json(&json!({"quota_bytes": 5_000_000}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["quota_bytes"], 5_000_000);
    assert_eq!(srv.me(&b).await["quota_bytes"], 5_000_000);

    // Paged listing.
    let p1: Value = a
        .client
        .get(srv.url("/api/v1/admin/users?limit=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p1["users"].as_array().unwrap().len(), 1);
    let after = p1["next_after"].as_str().expect("next page").to_owned();
    let p2: Value = a
        .client
        .get(srv.url(&format!("/api/v1/admin/users?limit=1&after={after}")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2["users"].as_array().unwrap().len(), 1);
    assert_eq!(p2["next_after"], Value::Null);
    let mut ids = vec![p1["users"][0]["id"].clone(), p2["users"][0]["id"].clone()];
    ids.sort_by_key(|v| v.as_str().unwrap().to_owned());
    let mut want = vec![json!(bob_id), srv.me(&a).await["id"].clone()];
    want.sort_by_key(|v| v.as_str().unwrap().to_owned());
    assert_eq!(ids, want);
    let full: Value = a
        .client
        .get(srv.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_row = full["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == bob_id.as_str())
        .unwrap();
    assert_eq!(bob_row["quota_bytes"], 5_000_000);
    assert_eq!(bob_row["used_bytes"], 0);
    assert_eq!(bob_row["email"], "bob@example.test");

    // Errors: unknown user, bad body, bad limit, CSRF.
    let r = a
        .csrf(
            &srv,
            a.client
                .patch(srv.url("/api/v1/admin/users/0190e0e0-0000-7000-8000-000000000000")),
        )
        .json(&json!({"quota_bytes": 1}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let r = a
        .csrf(
            &srv,
            a.client
                .patch(srv.url(&format!("/api/v1/admin/users/{bob_id}"))),
        )
        .json(&json!({"quota": 1}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_client_error());
    let r = a
        .client
        .get(srv.url("/api/v1/admin/users?limit=0"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_query").await;
    let r = a
        .client
        .patch(srv.url(&format!("/api/v1/admin/users/{bob_id}")))
        .json(&json!({"quota_bytes": 1}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::FORBIDDEN, "csrf").await;
}

#[tokio::test]
async fn admin_overview_aggregates_without_leaking_names() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    a.upload(a.root.id, "mine.MP4", 3000, 1).await;
    b.upload(b.root.id, "secret-plan.pdf", 2000, 2).await;
    b.upload(b.root.id, "noext", 500, 3).await;
    b.upload(b.root.id, ".zip", 100, 4).await;
    b.upload(b.root.id, "x.fire-carol", 50, 5).await;

    let get = |c: &Browser| c.client.get(srv.url("/api/v1/admin/overview")).send();
    expect_error(
        get(&b.browser).await.unwrap(),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;

    let r = get(&a.browser).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let text = r.text().await.unwrap();
    assert!(!text.contains("secret-plan"), "{text}");
    assert!(!text.contains("fire-carol"), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["users"], 2);
    assert_eq!(v["users_new"], 2);
    assert_eq!(v["files"], 5);
    assert_eq!(v["files_new"], 5);
    assert_eq!(v["stored_bytes"], 5650);
    assert_eq!(v["trashed_files"], 0);
    assert_eq!(v["version_bytes"], 0);
    let by_type: Vec<(&str, u64, u64)> = v["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["category"].as_str().unwrap(),
                c["files"].as_u64().unwrap(),
                c["bytes"].as_u64().unwrap(),
            )
        })
        .collect();
    // A leading dot is not an extension.
    assert_eq!(
        by_type,
        [("video", 1, 3000), ("document", 1, 2000), ("other", 3, 650)]
    );
    let largest = v["largest"].as_array().unwrap();
    assert_eq!(largest[0]["name"], "mine.MP4");
    assert_eq!(largest[0]["extension"], "mp4");
    assert_eq!(largest[1]["name"], Value::Null);
    assert_eq!(largest[1]["extension"], "pdf");
    assert_eq!(largest[1]["owner"]["id"], b.id.as_str());

    let activity = v["activity"].as_array().unwrap();
    assert!(activity.iter().any(|e| e["name"] == "mine.MP4"));
    assert!(activity
        .iter()
        .filter(|e| e["user"]["id"] == b.id.as_str())
        .all(|e| e["name"] == Value::Null));
    assert!(activity
        .iter()
        .any(|e| e["user"]["id"] == b.id.as_str() && e["change"] == "node.created"));
    assert!(activity.iter().any(|e| e["change"] == Value::Null));
    // Root folder creation is not listed: one event per upload.
    let created = activity.iter().filter(|e| e["change"] == "node.created");
    assert_eq!(created.count(), 5);
}
