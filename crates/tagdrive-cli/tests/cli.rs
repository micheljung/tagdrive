//! End-to-end tests of the `tagdrive-cli` binary against a spawned `tagdrive-test-server` + mock IdP:
//! login with a PAT, upload/download/pull round trips (AC21), CLI delta statistics (AC3), conflict copies (AC20)
//! and the `reauth_required` hint.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Once;

use reqwest::header::{HeaderValue, LOCATION};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tagdrive_testkit::{
    free_local_addr, temp_dir, DataGen, MockIdp, MockUser, ServerProcess, TempDir,
};

const MIB: usize = 1024 * 1024;
const HOST: &str = "testhost";

/// `tagdrive-test-server` next to the CLI binary; built on demand when this crate is tested alone.
fn server_bin() -> PathBuf {
    static BUILD: Once = Once::new();
    let cli = Path::new(env!("CARGO_BIN_EXE_tagdrive-cli"));
    let bin = cli.with_file_name("tagdrive-test-server");
    BUILD.call_once(|| {
        if bin.is_file() {
            return;
        }
        let mut cmd = std::process::Command::new(env!("CARGO"));
        cmd.args([
            "build",
            "-p",
            "tagdrive-testkit",
            "--bin",
            "tagdrive-test-server",
        ]);
        if cli.parent().and_then(|p| p.file_name()) == Some("release".as_ref()) {
            cmd.arg("--release");
        }
        let st = cmd.status().expect("run cargo build");
        assert!(st.success(), "building tagdrive-test-server failed");
    });
    assert!(bin.is_file(), "{} missing", bin.display());
    bin
}

/// Server, IdP, a PAT and an isolated CLI config.
struct Env {
    _idp: MockIdp,
    srv: ServerProcess,
    _data: TempDir,
    work: TempDir,
    token: String,
    http: Client,
}

impl Env {
    async fn start() -> Self {
        let idp = MockIdp::start().await.expect("start mock IdP");
        idp.add_persona(MockUser::new("bob"));
        idp.set_user(MockUser::new("bob"));
        let data = temp_dir();
        let addr = free_local_addr();
        let base = format!("http://{addr}");
        let srv = ServerProcess::builder(server_bin())
            .base_url(&base)
            .env("RUST_LOG", "info")
            .env("TAGDRIVE_SERVER__BIND", addr.to_string())
            .env("TAGDRIVE_SERVER__PUBLIC_URL", &base)
            .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
            .env("TAGDRIVE_STORAGE__DATA_DIR", data.path())
            .env("TAGDRIVE_STORAGE__MIN_FREE_BYTES", "0")
            .env("TAGDRIVE_GC__INTERVAL_SECS", "3600")
            .env("TAGDRIVE_OIDC__ISSUER", idp.issuer())
            .env("TAGDRIVE_OIDC__CLIENT_ID", idp.client_id())
            .env("TAGDRIVE_OIDC__CLIENT_SECRET", idp.client_secret())
            .spawn()
            .await
            .expect("spawn tagdrive-test-server");
        let token = create_pat(srv.base_url()).await;
        Self {
            _idp: idp,
            srv,
            _data: data,
            work: temp_dir(),
            token,
            http: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.work.path().join(rel)
    }

    fn config_path(&self) -> PathBuf {
        self.path("config/tagdrive/config.toml")
    }

    /// Runs the CLI.
    fn run(&self, args: &[&str]) -> Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_tagdrive-cli"))
            .args(args)
            .env("TAGDRIVE_CLI_CONFIG", self.config_path())
            .env("TAGDRIVE_CLI_HOST", HOST)
            .env_remove("TAGDRIVE_TOKEN")
            .current_dir(self.work.path())
            .output()
            .expect("run tagdrive-cli")
    }

    /// Runs the CLI, asserting success; returns stdout.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "tagdrive-cli {args:?} failed ({}):\nstdout: {}\nstderr: {}\nserver log:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
            self.srv.logs()
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Runs the CLI with `--json`, asserting success.
    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.ok(&a);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("bad JSON from {args:?}: {e}: {out}"))
    }

    fn login(&self) {
        self.ok(&[
            "login",
            "--server",
            self.srv.base_url(),
            "--token",
            &self.token,
        ]);
    }

    fn api(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.srv.url(&format!("/api/v1{path}")))
            .bearer_auth(&self.token)
    }

    async fn api_json(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let mut rb = self.api(method.clone(), path);
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let r = rb.send().await.unwrap();
        let status = r.status();
        let text = r.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    /// Node id of the entry `name` in the CLI listing of `folder`.
    fn id_of(&self, folder: &str, name: &str) -> String {
        let list = self.json(&["ls", folder]);
        list.as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .unwrap_or_else(|| panic!("{name} not in {folder}: {list}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

/// Browser login (cookie jar) as `bob`, then `POST /tokens` with the CSRF headers.
async fn create_pat(base: &str) -> String {
    let b = Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let loc = |r: &reqwest::Response| {
        r.headers()
            .get(LOCATION)
            .and_then(|v: &HeaderValue| v.to_str().ok())
            .expect("Location")
            .to_owned()
    };
    let r = b
        .get(format!("{base}/auth/login?login_hint=bob"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let r = b.get(loc(&r)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let r = b.get(loc(&r)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER, "login callback");
    let r = b
        .post(format!("{base}/api/v1/tokens"))
        .header("X-TagDrive-Request", "1")
        .header("Origin", base)
        .json(&json!({"name": "cli"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let v: Value = r.json().await.unwrap();
    v["token"].as_str().unwrap().to_owned()
}

fn blake3_hex(path: &Path) -> String {
    tagdrive_core::BlockHash::of(&std::fs::read(path).unwrap()).to_hex()
}

fn u(v: &Value, k: &str) -> u64 {
    v[k].as_u64()
        .unwrap_or_else(|| panic!("{k} missing in {v}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn ac21_cli_upload_download_pull() {
    let env = Env::start().await;
    env.login();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(env.config_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "config file mode");
    }
    let mut g = DataGen::new(21);
    let a = env.path("a.bin");
    g.write_file(&a, 3 * MIB as u64 + 12_345).unwrap();
    let b = env.path("b.txt");
    std::fs::write(&b, b"hello tagdrive\n").unwrap();

    env.ok(&["mkdir", "-p", "docs/sub"]);
    let up = env.json(&["upload", a.to_str().unwrap(), "docs"]);
    assert_eq!(u(&up, "bytes_total"), 3 * MIB as u64 + 12_345);
    assert_eq!(u(&up, "bytes_sent"), u(&up, "bytes_total"));
    assert_eq!(u(&up, "blocks_sent"), u(&up, "blocks_total"));
    assert!(u(&up, "blocks_total") >= 1);
    assert!(up["duration_ms"].is_u64());
    assert!(up["conflict_copy"].is_null());
    // Same content again: a new revision without sending a single block.
    let again = env.json(&["upload", a.to_str().unwrap(), "docs"]);
    assert_eq!(u(&again, "bytes_sent"), 0);
    assert_eq!(u(&again, "blocks_sent"), 0);
    assert_eq!(again["node_id"], up["node_id"]);
    env.json(&["upload", b.to_str().unwrap(), "docs/sub"]);

    let ls = env.ok(&["ls", "docs"]);
    assert!(ls.contains("a.bin") && ls.contains("sub/"), "{ls}");

    // Download: byte-identical.
    let out = env.path("out.bin");
    let dl = env.json(&["download", "docs/a.bin", out.to_str().unwrap()]);
    assert_eq!(dl["blake3"].as_str().unwrap(), blake3_hex(&a));
    assert_eq!(blake3_hex(&out), blake3_hex(&a));
    assert_eq!(u(&dl, "resumed_from"), 0);

    // Pull: full resync.
    let mirror = env.path("mirror");
    let m = mirror.to_str().unwrap();
    let p = env.json(&["pull", "docs", m]);
    assert_eq!(p["resync"], true);
    assert_eq!(u(&p, "files_total"), 2);
    assert_eq!(u(&p, "files_fetched"), 2);
    assert_eq!(blake3_hex(&mirror.join("a.bin")), blake3_hex(&a));
    assert_eq!(
        std::fs::read(mirror.join("sub/b.txt")).unwrap(),
        b"hello tagdrive\n"
    );

    // Re-run: idempotent, nothing fetched.
    let p = env.json(&["pull", "docs", m]);
    assert_eq!(p["resync"], false);
    assert_eq!(u(&p, "files_fetched"), 0);
    assert_eq!(u(&p, "bytes_fetched"), 0);
    assert_eq!(u(&p, "files_total"), 2);

    // Remote rename, move, trash and a new file.
    let docs = env.id_of("/", "docs");
    let a_id = env.id_of("docs", "a.bin");
    let sub_id = env.id_of("docs", "sub");
    let b_id = env.id_of("docs/sub", "b.txt");
    env.api_json(
        reqwest::Method::PATCH,
        &format!("/nodes/{a_id}"),
        Some(json!({"name": "renamed.bin"})),
    )
    .await;
    env.api_json(
        reqwest::Method::PATCH,
        &format!("/nodes/{b_id}"),
        Some(json!({"parent_id": docs})),
    )
    .await;
    env.api_json(reqwest::Method::DELETE, &format!("/nodes/{sub_id}"), None)
        .await;
    let c = env.path("c.txt");
    std::fs::write(&c, b"new file").unwrap();
    env.json(&["upload", c.to_str().unwrap(), "docs"]);

    let p = env.json(&["pull", "docs", m]);
    assert_eq!(p["resync"], false);
    assert_eq!(u(&p, "files_total"), 3, "{p}");
    assert_eq!(u(&p, "files_fetched"), 1, "{p}");
    assert_eq!(u(&p, "files_moved"), 2, "{p}");
    assert!(!mirror.join("a.bin").exists());
    assert_eq!(blake3_hex(&mirror.join("renamed.bin")), blake3_hex(&a));
    assert_eq!(
        std::fs::read(mirror.join("b.txt")).unwrap(),
        b"hello tagdrive\n"
    );
    assert!(
        !mirror.join("sub").exists(),
        "trashed folder removed locally"
    );
    assert_eq!(std::fs::read(mirror.join("c.txt")).unwrap(), b"new file");

    // Trash a file: removed locally.
    let c_id = env.id_of("docs", "c.txt");
    env.api_json(reqwest::Method::DELETE, &format!("/nodes/{c_id}"), None)
        .await;
    let p = env.json(&["pull", "docs", m]);
    assert_eq!(u(&p, "files_deleted"), 1, "{p}");
    assert!(!mirror.join("c.txt").exists());
    assert_eq!(u(&p, "files_total"), 2);

    // A fresh mirror converges to the same layout.
    let fresh = env.path("fresh");
    let p = env.json(&["pull", "docs", fresh.to_str().unwrap()]);
    assert_eq!(u(&p, "files_total"), 2);
    assert!(fresh.join("renamed.bin").is_file() && fresh.join("b.txt").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac21_cli_download_resume() {
    let env = Env::start().await;
    env.login();
    let src = env.path("big.bin");
    let len = 5 * MIB + 7;
    let data = DataGen::new(5).bytes(len);
    std::fs::write(&src, &data).unwrap();
    env.json(&["upload", src.to_str().unwrap()]);
    let id = env.id_of("/", "big.bin");
    let r = env
        .api(reqwest::Method::GET, &format!("/files/{id}/content"))
        .send()
        .await
        .unwrap();
    let etag = r.headers()["etag"].to_str().unwrap().to_owned();
    drop(r);

    // An interrupted download: the first 2 MiB plus the ETag record.
    let dest = env.path("dl.bin");
    std::fs::write(env.path("dl.bin.tdpart"), &data[..2 * MIB]).unwrap();
    std::fs::write(env.path("dl.bin.tdpart.etag"), &etag).unwrap();
    let dl = env.json(&["download", "big.bin", dest.to_str().unwrap()]);
    assert_eq!(u(&dl, "resumed_from"), 2 * MIB as u64);
    assert_eq!(u(&dl, "bytes_received"), (len - 2 * MIB) as u64);
    assert_eq!(blake3_hex(&dest), blake3_hex(&src));
    assert!(!env.path("dl.bin.tdpart").exists());

    // A partial file of another revision (stale ETag): If-Range fails, full download.
    let dest2 = env.path("dl2.bin");
    std::fs::write(env.path("dl2.bin.tdpart"), b"garbage").unwrap();
    std::fs::write(
        env.path("dl2.bin.tdpart.etag"),
        "\"0190a1b2-0000-7000-8000-000000000000\"",
    )
    .unwrap();
    let dl = env.json(&["download", "big.bin", dest2.to_str().unwrap()]);
    assert_eq!(u(&dl, "resumed_from"), 0);
    assert_eq!(u(&dl, "bytes_received"), len as u64);
    assert_eq!(blake3_hex(&dest2), blake3_hex(&src));
}

/// AC20 (CLI side): a stale base revision → the upload becomes a conflict copy; the next pull restores the
/// server version and keeps the local edit.
#[tokio::test(flavor = "multi_thread")]
async fn ac21_cli_conflict_copy() {
    let env = Env::start().await;
    env.login();
    env.ok(&["mkdir", "w"]);
    let f = env.path("f.txt");
    std::fs::write(&f, b"version 1").unwrap();
    env.json(&["upload", f.to_str().unwrap(), "w"]);
    let mirror = env.path("mirror");
    env.json(&["pull", "w", mirror.to_str().unwrap()]);

    // Someone else uploads version 2.
    let other = env.path("other/f.txt");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, b"version 2 from elsewhere").unwrap();
    env.json(&["upload", other.to_str().unwrap(), "w"]);

    // Local edit based on version 1.
    let local = mirror.join("f.txt");
    std::fs::write(&local, b"local edit").unwrap();
    let up = env.json(&["upload", local.to_str().unwrap()]);
    let copy = up["conflict_copy"]
        .as_str()
        .expect("conflict copy")
        .to_owned();
    assert!(
        copy.starts_with(&format!("f (conflict {HOST} ")) && copy.ends_with(").txt"),
        "{copy}"
    );
    assert_eq!(up["name"].as_str(), Some(copy.as_str()));
    let date = &copy[format!("f (conflict {HOST} ").len()..copy.len() - ").txt".len()];
    assert_eq!(date.len(), 10, "{date}");
    assert!(
        date.as_bytes()[4] == b'-' && date.as_bytes()[7] == b'-',
        "{date}"
    );

    let names: Vec<String> = env
        .json(&["ls", "w"])
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        names.contains(&"f.txt".to_owned()) && names.contains(&copy),
        "{names:?}"
    );
    // The server version is untouched.
    let dl = env.path("check.txt");
    env.json(&["download", "w/f.txt", dl.to_str().unwrap()]);
    assert_eq!(std::fs::read(&dl).unwrap(), b"version 2 from elsewhere");

    // The local edit now lives under the conflict name; pull brings back the server version.
    assert_eq!(std::fs::read(mirror.join(&copy)).unwrap(), b"local edit");
    let p = env.json(&["pull", "w", mirror.to_str().unwrap()]);
    assert_eq!(u(&p, "files_total"), 2, "{p}");
    assert_eq!(std::fs::read(&local).unwrap(), b"version 2 from elsewhere");
    assert_eq!(std::fs::read(mirror.join(&copy)).unwrap(), b"local edit");
    let p = env.json(&["pull", "w", mirror.to_str().unwrap()]);
    assert_eq!(u(&p, "files_fetched"), 0, "{p}");

    // Uploading a mirrored file without conflict updates in place (no copy).
    std::fs::write(&local, b"version 3").unwrap();
    let up = env.json(&["upload", local.to_str().unwrap()]);
    assert!(up["conflict_copy"].is_null(), "{up}");
    assert_eq!(up["name"], "f.txt");
    let p = env.json(&["pull", "w", mirror.to_str().unwrap()]);
    assert_eq!(
        u(&p, "files_fetched"),
        0,
        "own upload is not fetched back: {p}"
    );
}

/// AC3 via the CLI: (a) 1 MiB overwrite and (b) 1 MiB insert in a 256 MiB file send < 5% (CLI `--json`
/// stats); (c) a pull on a mirror after the remote edit fetches < 5% via `GET /blocks`.
#[tokio::test(flavor = "multi_thread")]
async fn ac03_pull_delta_under_5pct() {
    const SIZE: usize = 256 * MIB;
    let limit = (SIZE as u64) * 5 / 100;
    let env = Env::start().await;
    env.login();
    env.ok(&["mkdir", "big"]);
    let mut g = DataGen::new(3);
    let mut data = g.bytes(SIZE);
    let file = env.path("big.bin");
    std::fs::write(&file, &data).unwrap();
    let up = env.json(&["upload", file.to_str().unwrap(), "big"]);
    assert_eq!(u(&up, "bytes_sent"), SIZE as u64);

    let mirror = env.path("mirror");
    let m = mirror.to_str().unwrap();
    let p = env.json(&["pull", "big", m]);
    assert_eq!(u(&p, "bytes_fetched"), SIZE as u64);

    // (a) overwrite 1 MiB in the middle.
    g.overwrite(&mut data, SIZE / 2, MIB);
    std::fs::write(&file, &data).unwrap();
    let up = env.json(&["upload", file.to_str().unwrap(), "big"]);
    assert_eq!(u(&up, "bytes_total"), SIZE as u64);
    assert!(u(&up, "bytes_sent") < limit, "overwrite sent {up}");
    eprintln!("ac03 upload: {up}");
    assert!(u(&up, "blocks_sent") < u(&up, "blocks_total") / 10, "{up}");

    // (c) pull after the remote edit.
    let p = env.json(&["pull", "big", m]);
    assert_eq!(u(&p, "files_fetched"), 1);
    assert!(u(&p, "bytes_fetched") < limit, "pull fetched {p}");
    eprintln!("ac03 pull: {p}");
    assert!(u(&p, "bytes_reused") > SIZE as u64 * 9 / 10, "{p}");
    assert_eq!(blake3_hex(&mirror.join("big.bin")), blake3_hex(&file));

    // (b) insert 1 MiB at 100 MiB.
    let data = g.insert(&data, 100 * MIB, MIB);
    std::fs::write(&file, &data).unwrap();
    drop(data);
    let up = env.json(&["upload", file.to_str().unwrap(), "big"]);
    assert_eq!(u(&up, "bytes_total"), (SIZE + MIB) as u64);
    assert!(u(&up, "bytes_sent") < limit, "insert sent {up}");
    eprintln!("ac03 upload: {up}");

    let p = env.json(&["pull", "big", m]);
    assert!(u(&p, "bytes_fetched") < limit, "pull fetched {p}");
    eprintln!("ac03 pull: {p}");
    assert_eq!(blake3_hex(&mirror.join("big.bin")), blake3_hex(&file));
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_reauth_required_hint() {
    let env = Env::start().await;
    env.login();
    let usage = env.ok(&["usage"]);
    assert!(usage.starts_with("used "), "{usage}");
    let me = env.json(&["usage"]);
    assert!(me["quota_bytes"].as_u64().unwrap() > 0);

    // Not logged in to the web UI for longer than auth.max_offline_days (30).
    let r = env
        .http
        .post(env.srv.url("/__test/clock"))
        .json(&json!({"advance_ms": 31i64 * 24 * 3_600_000}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let out = env.run(&["usage"]);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("log in to the web UI once to reactivate your tokens"),
        "{stderr}"
    );
    // `login` with the same token reports the same hint and writes nothing.
    std::fs::remove_file(env.config_path()).unwrap();
    let out = env.run(&[
        "login",
        "--server",
        env.srv.base_url(),
        "--token",
        &env.token,
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("log in to the web UI once to reactivate your tokens"));
    assert!(!env.config_path().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_login_rejects_bad_token_and_labels() {
    let env = Env::start().await;
    let out = env.run(&[
        "login",
        "--server",
        env.srv.base_url(),
        "--token",
        "tdp_invalid",
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert!(!env.config_path().exists());
    env.ok(&[
        "login",
        "--server",
        env.srv.base_url(),
        "--token",
        &env.token,
        "--client-id",
        "my-laptop",
    ]);
    let cfg = std::fs::read_to_string(env.config_path()).unwrap();
    assert!(cfg.contains("client_id = \"my-laptop\""), "{cfg}");
    // Re-login keeps the client id.
    env.login();
    let cfg = std::fs::read_to_string(env.config_path()).unwrap();
    assert!(cfg.contains("client_id = \"my-laptop\""), "{cfg}");

    let cursor = env
        .api_json(reqwest::Method::GET, "/changes/cursor", None)
        .await["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    env.ok(&["mkdir", "-p", "p/q"]);
    let f = env.path("x.txt");
    std::fs::write(&f, b"x").unwrap();
    env.json(&["upload", f.to_str().unwrap(), "p/q"]);
    env.ok(&["labels", "create", "work", "--color", "#ff0000"]);
    env.ok(&["labels", "create", "urgent"]);
    let labels = env.json(&["labels", "list"]);
    assert_eq!(labels.as_array().unwrap().len(), 2);
    env.ok(&["labels", "assign", "p/q/x.txt", "work", "urgent"]);
    env.ok(&["labels", "assign", "p", "work"]);
    let all = env.json(&["labels", "view", "work", "urgent"]);
    let names: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["x.txt"]);
    let any = env.json(&["labels", "view", "work", "urgent", "--any"]);
    assert_eq!(any.as_array().unwrap().len(), 2);
    env.ok(&["labels", "unassign", "p/q/x.txt", "urgent"]);
    let all = env.json(&["labels", "view", "work", "urgent"]);
    assert!(all.as_array().unwrap().is_empty());

    // Change events carry the configured client id as origin.
    let page = env
        .api_json(
            reqwest::Method::GET,
            &format!("/changes?cursor={cursor}"),
            None,
        )
        .await;
    let origins: Vec<&Value> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["origin"])
        .collect();
    assert!(origins.iter().any(|o| *o == "my-laptop"), "{page}");
}
