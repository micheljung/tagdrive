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

fn fsck(s: &Setup, repair: bool) -> (Option<i32>, String) {
    let mut cmd = Command::new(BIN);
    cmd.arg("--config").arg(&s.config).args(["admin", "fsck"]);
    if repair {
        cmd.arg("--repair");
    }
    let out = cmd.output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[tokio::test]
async fn admin_fsck_reports_repairs_and_flags_integrity_errors() {
    let s = setup();
    let data = s.dir.path().join("data");
    // Fresh data dir: clean.
    assert_eq!(fsck(&s, false).0, Some(0));
    // An orphan block file and a leftover tmp file: fixable issues (exit 3), repaired with --repair.
    let hex = tagdrive_core::BlockHash::of(b"orphan").to_hex();
    let dir = data.join("blocks").join(&hex[0..2]).join(&hex[2..4]);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(&hex), b"orphan").unwrap();
    std::fs::create_dir_all(data.join("blocks").join(".tmp")).unwrap();
    std::fs::write(data.join("blocks").join(".tmp").join("x"), b"tmp").unwrap();
    let (code, out) = fsck(&s, false);
    assert_eq!(code, Some(3), "{out}");
    assert!(
        out.contains("orphan block file") && out.contains("leftover tmp file"),
        "{out}"
    );
    assert_eq!(fsck(&s, true).0, Some(0));
    assert!(!dir.join(&hex).exists());
    assert_eq!(fsck(&s, false).0, Some(0));
    // A lease referencing a block that has no row: integrity error (exit 1), never "repaired".
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(data.join("tagdrive.db")))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (id, issuer, subject, quota_bytes, created_at) VALUES ('u', 'i', 's', 1, 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO block_leases (id, user_id, hash, holder, size, charged, expires_at)
         VALUES ('l', 'u', ?, 'direct', 6, 0, 0)",
    )
    .bind(tagdrive_core::BlockHash::of(b"gone").as_bytes().to_vec())
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let (code, out) = fsck(&s, true);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("INTEGRITY ERROR"), "{out}");
}

#[tokio::test]
async fn admin_fsck_refuses_while_server_runs() {
    let idp = MockIdp::start().await.unwrap();
    let s = setup_with_issuer(idp.issuer());
    let _srv = spawn(&s.config, &s.base_url).await.unwrap();
    let out = Command::new(BIN)
        .arg("--config")
        .arg(&s.config)
        .args(["admin", "fsck"])
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("locked by another tagdrive process"));
}
