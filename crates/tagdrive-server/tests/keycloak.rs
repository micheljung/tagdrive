//! Keycloak compatibility (AC12/AC14): real browser-style login against Keycloak with the realm from
//! `crates/tagdrive-testkit/keycloak/realm.json`.
//!
//! Runs only when `KEYCLOAK_URL` is set (e.g. `http://127.0.0.1:8080`, realm `tagdrive` imported); otherwise it
//! prints a skip message and returns. Start Keycloak locally with:
//!
//! ```sh
//! docker run -p 127.0.0.1:8080:8080 -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=admin \
//!   -v $PWD/crates/tagdrive-testkit/keycloak:/opt/keycloak/data/import:ro \
//!   quay.io/keycloak/keycloak:26.4 start-dev --import-realm
//! KEYCLOAK_URL=http://127.0.0.1:8080 cargo test -p tagdrive-server --test keycloak
//! ```

use std::time::Duration;

use reqwest::header::LOCATION;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tagdrive_testkit::{free_local_addr, temp_dir, ServerProcess};

const CLIENT_ID: &str = "tagdrive";
const CLIENT_SECRET: &str = "tagdrive-secret";

fn browser() -> Client {
    Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

fn location(r: &reqwest::Response) -> String {
    r.headers()[LOCATION].to_str().unwrap().to_owned()
}

/// Minimal HTML entity decoding for attribute values.
fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// `action` of the Keycloak login form (`<form id="kc-form-login" … action="…">`).
fn login_form_action(html: &str) -> String {
    let start = html
        .find("id=\"kc-form-login\"")
        .unwrap_or_else(|| panic!("no Keycloak login form in page:\n{html}"));
    let form = &html[html[..start].rfind("<form").unwrap()..];
    let a = form.find("action=\"").unwrap() + "action=\"".len();
    let end = form[a..].find('"').unwrap();
    unescape(&form[a..a + end])
}

/// Full login: tagdrive `/auth/login` → Keycloak login form → POST credentials → tagdrive callback.
async fn login(server: &ServerProcess, user: &str, password: &str) -> Client {
    let b = browser();
    let r = b
        .get(server.url("/auth/login?return_to=/"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let r = b.get(location(&r)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK, "Keycloak login page");
    let action = login_form_action(&r.text().await.unwrap());
    let r = b
        .post(&action)
        .form(&[
            ("username", user),
            ("password", password),
            ("credentialId", ""),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::FOUND,
        "credentials accepted for {user}"
    );
    let callback = location(&r);
    assert!(
        callback.starts_with(&server.url("/auth/callback?")),
        "{callback}"
    );
    let r = b.get(&callback).send().await.unwrap();
    let status = r.status();
    assert_eq!(
        status,
        StatusCode::SEE_OTHER,
        "callback: {}",
        r.text().await.unwrap_or_default()
    );
    b
}

async fn me(server: &ServerProcess, b: &Client) -> Value {
    let r = b.get(server.url("/api/v1/me")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.json().await.unwrap()
}

#[tokio::test]
async fn keycloak_login_jit_admin() {
    let Some(kc) = std::env::var("KEYCLOAK_URL").ok().filter(|v| !v.is_empty()) else {
        eprintln!("skipping keycloak_login_jit_admin: KEYCLOAK_URL is not set");
        return;
    };
    let issuer = format!("{}/realms/tagdrive", kc.trim_end_matches('/'));
    let data = temp_dir();
    let addr = free_local_addr();
    let base = format!("http://{addr}");
    let server = ServerProcess::builder(env!("CARGO_BIN_EXE_tagdrive"))
        .base_url(&base)
        .timeout(Duration::from_secs(90))
        .env("TAGDRIVE_SERVER__BIND", addr.to_string())
        .env("TAGDRIVE_SERVER__PUBLIC_URL", &base)
        .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
        .env("TAGDRIVE_STORAGE__DATA_DIR", data.path())
        .env("TAGDRIVE_STORAGE__MIN_FREE_BYTES", "0")
        .env("TAGDRIVE_OIDC__ISSUER", &issuer)
        .env("TAGDRIVE_OIDC__CLIENT_ID", CLIENT_ID)
        .env("TAGDRIVE_OIDC__CLIENT_SECRET", CLIENT_SECRET)
        .spawn()
        .await
        .expect("tagdrive against Keycloak");

    // alice: JIT-provisioned admin (group claim `groups` contains `tagdrive-admins`).
    let alice = login(&server, "alice", "alice-password").await;
    let m = me(&server, &alice).await;
    assert_eq!(m["email"], "alice@example.test");
    assert_eq!(m["is_admin"], true, "{m}");
    let r = alice
        .get(server.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // bob: regular user.
    let bob = login(&server, "bob", "bob-password").await;
    let m = me(&server, &bob).await;
    assert_eq!(m["email"], "bob@example.test");
    assert_eq!(m["is_admin"], false, "{m}");
    let r = bob
        .get(server.url("/api/v1/admin/users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // A PAT minted by bob's session works as bearer.
    let r = bob
        .post(server.url("/api/v1/tokens"))
        .header("X-TagDrive-Request", "1")
        .header("Origin", &base)
        .json(&json!({"name": "keycloak-test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let token: Value = r.json().await.unwrap();
    let r = Client::new()
        .get(server.url("/api/v1/me"))
        .bearer_auth(token["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Second login of alice maps to the same user (issuer, sub).
    let alice2 = login(&server, "alice", "alice-password").await;
    assert_eq!(
        me(&server, &alice2).await["id"],
        me(&server, &alice).await["id"]
    );
}
