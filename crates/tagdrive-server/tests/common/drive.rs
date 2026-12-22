//! Storage-test helpers (M4a): logged-in users with a PAT client, test-server control (`/__test/*` hooks, clock,
//! maintenance), metrics scraping, file fixtures and the fsck teardown.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{json, Value};
use tagdrive_core::api::NodeSnapshot;
use tagdrive_testkit::{DataGen, DriveClient};

use super::{plain, Browser, TestServer};

/// A logged-in user: browser session, PAT-authenticated API client, ids.
pub struct User {
    pub browser: Browser,
    pub api: DriveClient,
    pub token: String,
    pub id: String,
    pub root: NodeSnapshot,
}

pub const MIB: u64 = 1024 * 1024;

impl TestServer {
    /// Logs in as persona `sub`, creates a PAT and returns the user with its root folder.
    pub async fn user(&self, sub: &str) -> User {
        let browser = self.login_as(sub).await;
        let me = self.me(&browser).await;
        let (_, token) = self.create_token(&browser, "test").await;
        let api = DriveClient::new(self.base(), &token).with_client_id(format!("client-{sub}"));
        let root = api.root().await.expect("root");
        User {
            browser,
            api,
            token,
            id: me["id"].as_str().unwrap().to_owned(),
            root,
        }
    }

    /// Sets a test hook (`pause`, `fail`, `panic`, `off`) at `point`.
    pub async fn hook(&self, point: &str, action: &str) {
        let r = plain()
            .post(self.url("/__test/hooks"))
            .json(&json!({"point": point, "action": action}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "set hook {point}");
    }

    /// How often `point` was hit.
    pub async fn reached(&self, point: &str) -> u64 {
        let v: Value = plain()
            .get(self.url(&format!("/__test/hooks/{point}")))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["reached"].as_u64().unwrap()
    }

    /// Waits until `point` was hit at least `n` times.
    pub async fn wait_reached(&self, point: &str, n: u64) {
        for _ in 0..1000 {
            if self.reached(point).await >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "hook {point} not reached {n} times; log:\n{}",
            self.proc.logs()
        );
    }

    /// Advances the server clock.
    pub async fn advance_clock(&self, ms: i64) {
        let r = plain()
            .post(self.url("/__test/clock"))
            .json(&json!({ "advance_ms": ms }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    /// Runs one maintenance pass (expiry, retention, GC) and returns its report.
    pub async fn maintenance(&self) -> Value {
        let r = plain()
            .post(self.url("/__test/maintenance"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "maintenance");
        r.json().await.unwrap()
    }

    /// The Prometheus exposition text of the metrics listener.
    pub async fn metrics_text(&self) -> String {
        let addr = self
            .metrics
            .expect("server started without metrics listener");
        plain()
            .get(format!("http://{addr}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    /// Current value of a Prometheus counter (0 if not yet emitted). Sums all label sets.
    pub async fn metric(&self, name: &str) -> f64 {
        let text = self.metrics_text().await;
        text.lines()
            .filter(|l| {
                l.strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('{'))
            })
            .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
            .sum()
    }

    /// `users` row columns `(used_bytes, pending_bytes)`.
    pub async fn usage(&self, user_id: &str) -> (i64, i64) {
        let used = self
            .scalar_i64(
                "SELECT used_bytes FROM users WHERE id = ?",
                &[super::Bind::S(user_id)],
            )
            .await;
        let pending = self
            .scalar_i64(
                "SELECT pending_bytes FROM users WHERE id = ?",
                &[super::Bind::S(user_id)],
            )
            .await;
        (used, pending)
    }

    /// The §3.7 model value of `pending_bytes` (no PUT in flight).
    pub async fn model_pending(&self, user_id: &str) -> i64 {
        self.scalar_i64(
            "SELECT (SELECT COALESCE(SUM(size), 0) FROM block_leases
                      WHERE user_id = ?1 AND charged = 1 AND holder = 'direct')
                  + (SELECT COALESCE(SUM(reserved_bytes), 0) FROM upload_sessions
                      WHERE user_id = ?1 AND status IN ('receiving', 'processing'))",
            &[super::Bind::S(user_id)],
        )
        .await
    }

    /// Waits until `pending_bytes` equals `want` (async reservation refunds).
    pub async fn wait_pending(&self, user_id: &str, want: i64) {
        let mut last = 0;
        for _ in 0..500 {
            last = self.usage(user_id).await.1;
            if last == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("pending_bytes stayed {last}, expected {want}");
    }

    pub async fn count(&self, sql: &'static str) -> i64 {
        self.scalar_i64(sql, &[]).await
    }

    /// Path of a block file in the data dir.
    pub fn block_file(&self, hex: &str) -> PathBuf {
        self.data
            .path()
            .join("blocks")
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(hex)
    }

    /// Number of block files on disk.
    pub fn block_files(&self) -> usize {
        let blocks = self.data.path().join("blocks");
        let mut n = 0;
        for d1 in std::fs::read_dir(&blocks).unwrap().flatten() {
            if d1.file_name() == ".tmp" || !d1.file_type().unwrap().is_dir() {
                continue;
            }
            for d2 in std::fs::read_dir(d1.path()).unwrap().flatten() {
                n += std::fs::read_dir(d2.path()).unwrap().count();
            }
        }
        n
    }

    /// Runs `tagdrive admin fsck` (server must be stopped). Returns (exit code, output).
    pub fn fsck(&self, repair: bool) -> (i32, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tagdrive"));
        cmd.args(["admin", "fsck"]);
        if repair {
            cmd.arg("--repair");
        }
        cmd.env("TAGDRIVE_SERVER__PUBLIC_URL", self.base())
            .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
            .env("TAGDRIVE_STORAGE__DATA_DIR", self.data.path())
            .env("RUST_LOG", "warn");
        let out = cmd.output().expect("run tagdrive admin fsck");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    /// Teardown: graceful stop, then `fsck` must report a clean data dir.
    pub fn finish(mut self) {
        let _ = self.proc.terminate(Duration::from_secs(10));
        let (code, out) = self.fsck(false);
        assert_eq!(
            code,
            0,
            "fsck not clean:\n{out}\nserver log:\n{}",
            self.proc.logs()
        );
    }
}

/// Writes `len` deterministic bytes (seed) to `dir/name`.
pub fn random_file(dir: &Path, name: &str, len: u64, seed: u64) -> PathBuf {
    let p = dir.join(name);
    DataGen::new(seed).write_file(&p, len).unwrap();
    p
}

/// BLAKE3 of a byte slice.
pub fn blake3_of(data: &[u8]) -> tagdrive_core::BlockHash {
    tagdrive_core::BlockHash::of(data)
}

impl TestServer {
    /// A drive service on the running server's database (folder/trash operations whose HTTP routes come in M4b).
    pub async fn drive(&self) -> tagdrive_server::service::DriveService {
        let db = tagdrive_db::Db::open(&self.db_path()).await.unwrap();
        tagdrive_server::service::DriveService::new(
            db,
            std::sync::Arc::new(tagdrive_core::SystemClock),
            tagdrive_server::service::ServiceConfig::default(),
        )
    }
}

impl User {
    pub fn caller(&self) -> tagdrive_server::service::Caller {
        tagdrive_server::service::Caller::new(self.id.parse().unwrap())
    }

    /// Creates a folder under `parent` (service layer on the server's database).
    pub async fn folder(
        &self,
        srv: &TestServer,
        parent: tagdrive_core::NodeId,
        name: &str,
    ) -> NodeSnapshot {
        srv.drive()
            .await
            .create_folder(
                &self.caller(),
                &tagdrive_core::api::CreateFolder {
                    parent_id: parent,
                    name: name.into(),
                    on_conflict: tagdrive_core::api::OnConflict::Reject,
                },
                None,
            )
            .await
            .unwrap()
    }
}

impl User {
    /// Uploads `len` deterministic bytes (seed) as a new file `name` under `parent` (block protocol).
    pub async fn upload(
        &self,
        parent: tagdrive_core::NodeId,
        name: &str,
        len: u64,
        seed: u64,
    ) -> NodeSnapshot {
        let dir = tagdrive_testkit::temp_dir();
        let p = random_file(dir.path(), "f", len, seed);
        let (r, _) = self
            .api
            .upload_file(&tagdrive_testkit::Target::new_file(parent, name), &p)
            .await
            .unwrap_or_else(|e| panic!("upload {name}: {e}"));
        r.node
    }

    /// Creates folder `name` under `parent` over HTTP (rejecting conflicts).
    pub async fn mkdir(&self, parent: tagdrive_core::NodeId, name: &str) -> NodeSnapshot {
        self.api
            .create_folder(parent, name, tagdrive_core::api::OnConflict::Reject)
            .await
            .unwrap_or_else(|e| panic!("create folder {name}: {e}"))
    }

    /// Names of the live children of `id`, by name key.
    pub async fn names(&self, id: tagdrive_core::NodeId) -> Vec<String> {
        self.api
            .children(id)
            .await
            .unwrap()
            .into_iter()
            .map(|n| n.name)
            .collect()
    }
}
