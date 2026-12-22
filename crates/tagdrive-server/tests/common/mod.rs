//! Shared helpers for server integration tests: spawn the real `tagdrive` binary against an in-process mock IdP,
//! drive the browser login flow with a cookie-jar client, and poke the SQLite database directly.

#![allow(dead_code)] // each test binary uses a different subset

pub mod drive;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, LOCATION, SET_COOKIE};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use tagdrive_testkit::{free_local_addr, temp_dir, MockIdp, MockUser, ServerProcess, TempDir};

pub const SESSION_COOKIE: &str = "td_session";
pub const LOGIN_COOKIE: &str = "td_login";
pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;

/// The admin persona (`tagdrive-admins` group).
pub fn alice() -> MockUser {
    MockUser::new("alice").with_groups(["tagdrive-admins"])
}

/// A regular user.
pub fn bob() -> MockUser {
    MockUser::new("bob").with_groups(["staff"])
}

pub fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A running server plus its IdP and data dir.
pub struct TestServer {
    pub idp: MockIdp,
    pub proc: ServerProcess,
    pub data: TempDir,
    extra: Vec<(String, String)>,
    program: PathBuf,
    metrics: Option<SocketAddr>,
    addr: SocketAddr,
}

impl TestServer {
    /// IdP with personas alice (admin) and bob; server with default config.
    pub async fn start() -> Self {
        Self::start_with(&[]).await
    }

    /// As [`TestServer::start`] with extra `TAGDRIVE_*` env overrides, e.g. `("QUOTA__DEFAULT_BYTES", "1")`.
    pub async fn start_with(extra: &[(&str, &str)]) -> Self {
        let idp = MockIdp::start().await.expect("start mock IdP");
        idp.add_persona(alice());
        idp.add_persona(bob());
        idp.set_user(bob());
        let data = temp_dir();
        let extra: Vec<(String, String)> = extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let program = PathBuf::from(env!("CARGO_BIN_EXE_tagdrive"));
        let addr = free_local_addr();
        let proc = spawn_server(&program, addr, &idp, data.path(), &extra, None).await;
        Self {
            idp,
            proc,
            data,
            extra,
            program,
            metrics: None,
            addr,
        }
    }

    /// Like [`TestServer::start_with`] but runs `tagdrive-test-server` (test hooks, adjustable clock,
    /// `/__test/*` routes) with a metrics listener. GC runs only on [`TestServer::maintenance`] unless `extra`
    /// sets `GC__INTERVAL_MS`.
    pub async fn start_hooked(extra: &[(&str, &str)]) -> Self {
        let idp = MockIdp::start().await.expect("start mock IdP");
        idp.add_persona(alice());
        idp.add_persona(bob());
        idp.set_user(bob());
        let data = temp_dir();
        let mut all: Vec<(String, String)> = vec![("GC__INTERVAL_SECS".into(), "3600".into())];
        all.extend(
            extra
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        let program = test_server_bin();
        let metrics = Some(free_local_addr());
        let addr = free_local_addr();
        let proc = spawn_server(&program, addr, &idp, data.path(), &all, metrics).await;
        Self {
            idp,
            proc,
            data,
            extra: all,
            program,
            metrics,
            addr,
        }
    }

    /// Kills the server and starts a new one on the same data dir with `extra` overrides.
    pub async fn restart_with(&mut self, extra: &[(&str, &str)]) {
        self.proc.kill().expect("kill server");
        self.extra = extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        self.proc = spawn_server(
            &self.program,
            self.addr,
            &self.idp,
            self.data.path(),
            &self.extra,
            self.metrics,
        )
        .await;
    }

    /// SIGKILLs the server (crash) and starts it again with the same configuration.
    pub async fn crash_restart(&mut self) {
        let _ = self.proc.kill();
        self.proc = spawn_server(
            &self.program,
            self.addr,
            &self.idp,
            self.data.path(),
            &self.extra,
            self.metrics,
        )
        .await;
    }

    pub fn url(&self, path: &str) -> String {
        self.proc.url(path)
    }

    pub fn base(&self) -> &str {
        self.proc.base_url()
    }

    pub fn db_path(&self) -> PathBuf {
        self.data.path().join("tagdrive.db")
    }

    /// Direct connection to the server's SQLite database (WAL; concurrent with the server).
    pub async fn db(&self) -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(self.db_path())
                    .busy_timeout(Duration::from_secs(10)),
            )
            .await
            .expect("open test db connection")
    }

    /// Runs one SQL statement with string/integer binds.
    pub async fn exec(&self, sql: &'static str, binds: &[Bind<'_>]) {
        let pool = self.db().await;
        let mut q = sqlx::query(sql);
        for b in binds {
            q = match b {
                Bind::I(i) => q.bind(*i),
                Bind::S(s) => q.bind(*s),
            };
        }
        q.execute(&pool).await.expect("exec test sql");
        pool.close().await;
    }

    /// One integer cell.
    pub async fn scalar_i64(&self, sql: &'static str, binds: &[Bind<'_>]) -> i64 {
        let pool = self.db().await;
        let mut q = sqlx::query_scalar::<_, i64>(sql);
        for b in binds {
            q = match b {
                Bind::I(i) => q.bind(*i),
                Bind::S(s) => q.bind(*s),
            };
        }
        let v = q.fetch_one(&pool).await.expect("query test sql");
        pool.close().await;
        v
    }

    /// Full browser login as persona `sub` (via `login_hint`); asserts success and returns the logged-in client.
    pub async fn login_as(&self, sub: &str) -> Browser {
        let b = Browser::new();
        let resp = b
            .login(self, &format!("/auth/login?login_hint={sub}"))
            .await;
        assert_eq!(
            resp.status(),
            StatusCode::SEE_OTHER,
            "login as {sub} failed: {}",
            resp.text().await.unwrap_or_default()
        );
        b
    }

    /// `GET /api/v1/me` JSON with a logged-in browser.
    pub async fn me(&self, b: &Browser) -> Value {
        let r = b.client.get(self.url("/api/v1/me")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        r.json().await.unwrap()
    }

    /// Creates a PAT through the session; returns `(id, secret)`.
    pub async fn create_token(&self, b: &Browser, name: &str) -> (String, String) {
        let r = b
            .csrf(self, b.client.post(self.url("/api/v1/tokens")))
            .json(&serde_json::json!({"name": name}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
        let v: Value = r.json().await.unwrap();
        (
            v["id"].as_str().unwrap().to_owned(),
            v["token"].as_str().unwrap().to_owned(),
        )
    }
}

pub enum Bind<'a> {
    I(i64),
    S(&'a str),
}

/// The `tagdrive-test-server` binary next to `tagdrive` (built by `cargo test --workspace`).
pub fn test_server_bin() -> PathBuf {
    let p = Path::new(env!("CARGO_BIN_EXE_tagdrive")).with_file_name("tagdrive-test-server");
    assert!(
        p.is_file(),
        "{} not built: run `cargo test --workspace` or `cargo build -p tagdrive-testkit --bin tagdrive-test-server`",
        p.display()
    );
    p
}

async fn spawn_server(
    program: &Path,
    addr: SocketAddr,
    idp: &MockIdp,
    data: &Path,
    extra: &[(String, String)],
    metrics: Option<SocketAddr>,
) -> ServerProcess {
    let base = format!("http://{addr}");
    let mut b = ServerProcess::builder(program)
        .base_url(&base)
        .env("RUST_LOG", "info,tagdrive_server=debug")
        .env("TAGDRIVE_SERVER__BIND", addr.to_string())
        .env("TAGDRIVE_SERVER__PUBLIC_URL", &base)
        .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
        .env("TAGDRIVE_STORAGE__DATA_DIR", data)
        .env("TAGDRIVE_STORAGE__MIN_FREE_BYTES", "0")
        .env("TAGDRIVE_OIDC__ISSUER", idp.issuer())
        .env("TAGDRIVE_OIDC__CLIENT_ID", idp.client_id())
        .env("TAGDRIVE_OIDC__CLIENT_SECRET", idp.client_secret());
    if let Some(m) = metrics {
        b = b.env("TAGDRIVE_SERVER__METRICS_BIND", m.to_string());
    }
    for (k, v) in extra {
        b = b.env(format!("TAGDRIVE_{k}"), v);
    }
    b.spawn().await.expect("spawn tagdrive")
}

/// A browser-like client: cookie jar, redirects not followed.
pub struct Browser {
    pub client: Client,
}

impl Default for Browser {
    fn default() -> Self {
        Self::new()
    }
}

impl Browser {
    pub fn new() -> Self {
        Self {
            client: Client::builder()
                .cookie_store(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    /// Adds the CSRF header and a matching `Origin`.
    pub fn csrf(&self, srv: &TestServer, rb: RequestBuilder) -> RequestBuilder {
        rb.header("X-TagDrive-Request", "1")
            .header("Origin", srv.base())
    }

    /// `GET path` on the server; must redirect (303) to the IdP. Returns the IdP authorize URL.
    pub async fn start_login(&self, srv: &TestServer, path: &str) -> String {
        let r = self.client.get(srv.url(path)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER, "{path}");
        location(&r)
    }

    /// Follows the IdP authorize URL; returns the callback URL it redirects to.
    pub async fn authorize(&self, authorize_url: &str) -> String {
        let r = self.client.get(authorize_url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER, "authorize");
        let loc = location(&r);
        assert!(loc.contains("/auth/callback?"), "{loc}");
        loc
    }

    /// Full flow: login → IdP → callback; returns the callback response.
    pub async fn login(&self, srv: &TestServer, path: &str) -> Response {
        let auth = self.start_login(srv, path).await;
        let cb = self.authorize(&auth).await;
        self.client.get(cb).send().await.unwrap()
    }
}

pub fn location(r: &Response) -> String {
    r.headers()
        .get(LOCATION)
        .expect("Location header")
        .to_str()
        .unwrap()
        .to_owned()
}

/// Value of cookie `name` set by `r` (`None` if not set).
pub fn set_cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| {
            let first = v.split(';').next()?;
            let (k, val) = first.split_once('=')?;
            (k.trim() == name).then(|| val.trim().to_owned())
        })
}

/// A plain client (no jar, no redirects) sending `Cookie: td_session=<value>`.
pub fn with_session_cookie(value: &str) -> (Client, HeaderValue) {
    (
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        HeaderValue::from_str(&format!("{SESSION_COOKIE}={value}")).unwrap(),
    )
}

/// A plain client for bearer requests.
pub fn plain() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// Asserts the `{error, message, details}` body and returns it.
pub async fn expect_error(r: Response, status: StatusCode, code: &str) -> Value {
    let got = r.status();
    let body: Value = r.json().await.unwrap_or(Value::Null);
    assert_eq!(got, status, "body: {body}");
    assert_eq!(body["error"], code, "body: {body}");
    body
}
