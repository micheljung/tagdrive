//! Standalone mock OIDC provider for E2E tests and the Docker smoke test.
//!
//! Environment:
//! - `MOCK_IDP_BIND` (default `127.0.0.1:8081`)
//! - `MOCK_IDP_ISSUER` (default `http://<bind>`) — public issuer URL as reachable by the TagDrive server
//! - `MOCK_IDP_CLIENT_ID` / `MOCK_IDP_CLIENT_SECRET` (default `tagdrive` / `tagdrive-secret`)
//! - `MOCK_IDP_GROUPS_CLAIM` (default `groups`)
//! - `MOCK_IDP_USERS` — JSON array of users (`{"sub","email","name","groups"}`); the first is the current user, all
//!   are personas selectable via `login_hint` or `PUT /_mock/user {"sub": ..}` (control API is always on here).

use std::process::ExitCode;

use tagdrive_testkit::{MockIdp, MockIdpConfig, MockUser};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let bind = env("MOCK_IDP_BIND").unwrap_or_else(|| "127.0.0.1:8081".into());
    let defaults = MockIdpConfig::default();
    let config = MockIdpConfig {
        client_id: env("MOCK_IDP_CLIENT_ID").unwrap_or(defaults.client_id.clone()),
        client_secret: env("MOCK_IDP_CLIENT_SECRET").unwrap_or(defaults.client_secret.clone()),
        groups_claim: env("MOCK_IDP_GROUPS_CLAIM").unwrap_or(defaults.groups_claim.clone()),
        issuer: env("MOCK_IDP_ISSUER"),
        control_api: true,
        ..defaults
    };
    let users: Vec<MockUser> = match env("MOCK_IDP_USERS").map(|j| serde_json::from_str(&j)) {
        None => vec![
            MockUser::new("admin").with_groups(["tagdrive-admins"]),
            MockUser::new("user"),
        ],
        Some(Ok(u)) => u,
        Some(Err(e)) => {
            eprintln!("tagdrive-mock-idp: invalid MOCK_IDP_USERS: {e}");
            return ExitCode::from(2);
        }
    };
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("tagdrive-mock-idp: bind {bind}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let idp = match MockIdp::serve(listener, config) {
        Ok(idp) => idp,
        Err(e) => {
            eprintln!("tagdrive-mock-idp: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(first) = users.first() {
        idp.set_user(first.clone());
    }
    for u in users {
        idp.add_persona(u);
    }
    println!(
        "tagdrive-mock-idp listening on {} (issuer {})",
        idp.addr(),
        idp.issuer()
    );
    let _ = tokio::signal::ctrl_c().await;
    idp.shutdown().await;
    ExitCode::SUCCESS
}
