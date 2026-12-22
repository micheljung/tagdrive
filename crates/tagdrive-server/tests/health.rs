//! Spawns the built `tagdrive` binary and checks health/readiness, metrics, locking, shutdown and CLI exit codes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tagdrive_testkit::{free_local_addr, temp_dir, MockIdp, ServerProcess, TempDir};

const BIN: &str = env!("CARGO_BIN_EXE_tagdrive");

struct Setup {
    dir: TempDir,
    config: PathBuf,
    base_url: String,
    metrics_url: String,
}

fn setup() -> Setup {
    setup_with_issuer("http://127.0.0.1:1")
}

/// Readiness requires OIDC discovery, so serving tests pass a reachable (mock) issuer.
fn setup_with_issuer(issuer: &str) -> Setup {
    let dir = temp_dir();
    let addr = free_local_addr();
    let metrics = free_local_addr();
    let data = dir.path().join("data");
    let config = dir.path().join("tagdrive.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[server]
bind = "{addr}"
public_url = "http://{addr}"
allow_insecure_http = true
metrics_bind = "{metrics}"
shutdown_timeout_secs = 5

[storage]
data_dir = "{data}"

[oidc]
issuer = "{issuer}"
client_id = "tagdrive"
client_secret = "test-secret-value"
"#,
            data = data.display()
        ),
    )
    .unwrap();
    Setup {
        dir,
        config,
        base_url: format!("http://{addr}"),
        metrics_url: format!("http://{metrics}/metrics"),
    }
}

async fn spawn(config: &Path, base_url: &str) -> std::io::Result<ServerProcess> {
    ServerProcess::builder(BIN)
        .arg("--config")
        .arg(config)
        .arg("serve")
        .env("TAGDRIVE_LOG__FORMAT", "json")
        .base_url(base_url)
        .spawn()
        .await
}

#[tokio::test]
async fn healthz_readyz_metrics_and_graceful_shutdown() {
    let idp = MockIdp::start().await.unwrap();
    let s = setup_with_issuer(idp.issuer());
    let mut server = spawn(&s.config, &s.base_url).await.unwrap();
    let client = reqwest::Client::new();

    let resp = client.get(server.url("/healthz")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().contains_key("x-request-id"));
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");

    let resp = client.get(server.url("/readyz")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ready");

    let resp = client
        .get(server.url("/api/v1/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_found");

    let resp = client.get(&s.metrics_url).send().await.unwrap();
    assert_eq!(resp.status(), 200);

    // A second instance on the same data dir must refuse to start.
    let other = free_local_addr();
    let out = Command::new(BIN)
        .args(["--config"])
        .arg(&s.config)
        .env("TAGDRIVE_SERVER__BIND", other.to_string())
        .env(
            "TAGDRIVE_SERVER__METRICS_BIND",
            free_local_addr().to_string(),
        )
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("locked by another tagdrive process"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let status = server.terminate(Duration::from_secs(10)).unwrap();
    assert!(status.success(), "exit {status}; log:\n{}", server.logs());
    let logs = server.logs();
    assert!(
        !logs.contains("test-secret-value"),
        "secret leaked:\n{logs}"
    );
    drop(s.dir);
}

#[test]
fn insecure_http_public_url_rejected_without_opt_in() {
    let s = setup();
    let out = Command::new(BIN)
        .arg("--config")
        .arg(&s.config)
        .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "false")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("allow_insecure_http"));
}

#[test]
fn admin_fsck_not_yet_available() {
    let s = setup();
    let out = Command::new(BIN)
        .arg("--config")
        .arg(&s.config)
        .args(["admin", "fsck", "--repair"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("fsck not yet available"));
}
