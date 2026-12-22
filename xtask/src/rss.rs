//! RSS checks against a release `tagdrive` binary (built here unless `--binary` is given):
//!
//! - `cargo xtask rss idle` (AC4): start the IdP and the server on a fresh temp data dir, wait for `/readyz`, perform
//!   one browser-style login and one authenticated `GET /api/v1/me`, idle for `--idle-secs` (default 10) with a few
//!   `/healthz` hits, read `VmRSS` from `/proc/<pid>/status` and fail if it is `>= --limit` bytes (default
//!   30 000 000, decimal MB per plan §1).
//! - `cargo xtask rss transfer-2g` (AC5): log in, create a PAT, generate a 2 GiB file, upload it via the block
//!   protocol (testkit client) and via an upload session (8 MiB PATCHes, server-side chunking), download it fully
//!   and the last 100 MiB as a range, check BLAKE3 equality, read `VmHWM` and fail if it is `>= --limit` (default
//!   100 000 000).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use tagdrive_testkit::{free_local_addr, temp_dir, ServerProcess};

const DEFAULT_LIMIT: u64 = 30_000_000;
const DEFAULT_TRANSFER_LIMIT: u64 = 100_000_000;
const DEFAULT_IDLE_SECS: u64 = 10;
const DEFAULT_TRANSFER_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) struct Opts {
    pub(crate) binary: Option<PathBuf>,
    pub(crate) mock_idp: Option<PathBuf>,
    pub(crate) idle_secs: u64,
    pub(crate) limit: u64,
    pub(crate) bytes: u64,
    pub(crate) session: bool,
}

fn parse(args: &[String], limit: u64) -> Result<Opts, String> {
    let mut o = Opts {
        binary: None,
        mock_idp: None,
        idle_secs: DEFAULT_IDLE_SECS,
        limit,
        bytes: DEFAULT_TRANSFER_BYTES,
        session: true,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--binary" => o.binary = Some(val()?.into()),
            "--mock-idp" => o.mock_idp = Some(val()?.into()),
            "--idle-secs" => {
                o.idle_secs = val()?.parse().map_err(|e| format!("--idle-secs: {e}"))?
            }
            "--limit" => o.limit = val()?.parse().map_err(|e| format!("--limit: {e}"))?,
            "--bytes" => o.bytes = val()?.parse().map_err(|e| format!("--bytes: {e}"))?,
            "--no-session" => o.session = false,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

const USAGE: &str = "usage: cargo xtask rss idle [--binary <path>] [--mock-idp <path>] [--idle-secs <n>] [--limit <bytes>]
       cargo xtask rss transfer-2g [--binary <path>] [--mock-idp <path>] [--bytes <n>] [--no-session] [--limit <bytes>]";

pub fn main(args: &[String]) -> ExitCode {
    let (task, limit) = match args.first().map(String::as_str) {
        Some("idle") => ("idle", DEFAULT_LIMIT),
        Some("transfer-2g") => ("transfer-2g", DEFAULT_TRANSFER_LIMIT),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let opts = match parse(&args[1..], limit) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask rss: {e}");
            return ExitCode::from(2);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let res = match task {
        "idle" => rt.block_on(idle(opts)),
        _ => rt.block_on(crate::transfer::transfer(opts)),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask rss {task}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace root")
        .to_path_buf()
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|p| {
            if p.is_absolute() {
                p
            } else {
                workspace_root().join(p)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"))
}

/// `cargo build --release` for the server and mock IdP binaries; returns their paths.
fn build_release() -> Result<(PathBuf, PathBuf), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    eprintln!("xtask rss: building release binaries…");
    // Two invocations: building tagdrive-testkit in the same one would unify tagdrive-server's `test-hooks`
    // feature (enabled by the testkit's test server) into the measured `tagdrive` binary.
    for (pkg, bin) in [
        ("tagdrive-server", "tagdrive"),
        ("tagdrive-testkit", "tagdrive-mock-idp"),
    ] {
        let status = Command::new(&cargo)
            .current_dir(workspace_root())
            .args(["build", "--release", "--locked", "-p", pkg, "--bin", bin])
            .status()
            .map_err(|e| format!("run cargo: {e}"))?;
        if !status.success() {
            return Err(format!("cargo build -p {pkg} failed: {status}"));
        }
    }
    let dir = target_dir().join("release");
    Ok((dir.join("tagdrive"), dir.join("tagdrive-mock-idp")))
}

/// `(VmRSS, VmHWM)` in bytes.
pub(crate) fn read_rss(pid: u32) -> Result<(u64, u64), String> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map_err(|e| format!("read /proc/{pid}/status: {e}"))?;
    let field = |name: &str| -> Result<u64, String> {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().strip_suffix("kB"))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|kb| kb * 1024)
            .ok_or(format!("{name} missing in /proc/{pid}/status"))
    };
    Ok((field("VmRSS:")?, field("VmHWM:")?))
}

pub(crate) async fn expect_status(
    resp: reqwest::Response,
    want: u16,
    what: &str,
) -> Result<reqwest::Response, String> {
    if resp.status().as_u16() == want {
        Ok(resp)
    } else {
        Err(format!("{what}: expected {want}, got {}", resp.status()))
    }
}

pub(crate) fn location(resp: &reqwest::Response) -> Result<String, String> {
    resp.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| "missing Location header".to_owned())
}

/// Resolves (or builds) the server and mock IdP binaries.
pub(crate) fn binaries(o: &Opts) -> Result<(PathBuf, PathBuf), String> {
    let (binary, mock_idp) = match (o.binary.clone(), o.mock_idp.clone()) {
        (Some(b), Some(m)) => (b, m),
        // `--binary` alone: the mock IdP next to it (same target dir).
        (Some(b), None) => {
            let m = b.with_file_name("tagdrive-mock-idp");
            (b, m)
        }
        (None, m) => {
            let (b, built_m) = build_release()?;
            (b, m.unwrap_or(built_m))
        }
    };
    for p in [&binary, &mock_idp] {
        if !p.exists() {
            return Err(format!("binary not found: {}", p.display()));
        }
    }
    Ok((binary, mock_idp))
}

/// A running mock IdP + `tagdrive` on a fresh data dir.
pub(crate) struct Running {
    pub(crate) _idp: ServerProcess,
    pub(crate) server: ServerProcess,
    pub(crate) _data: tagdrive_testkit::TempDir,
}

pub(crate) async fn start(binary: &Path, mock_idp: &Path) -> Result<Running, String> {
    let idp_addr = free_local_addr();
    let idp_url = format!("http://{idp_addr}");
    let idp = ServerProcess::builder(mock_idp)
        .env("MOCK_IDP_BIND", idp_addr.to_string())
        .base_url(&idp_url)
        .ready_path("/.well-known/openid-configuration")
        .spawn()
        .await
        .map_err(|e| format!("start mock IdP: {e}"))?;

    let data = temp_dir();
    let addr = free_local_addr();
    let base = format!("http://{addr}");
    let server = ServerProcess::builder(binary)
        .env("TAGDRIVE_SERVER__BIND", addr.to_string())
        .env("TAGDRIVE_SERVER__PUBLIC_URL", &base)
        .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
        .env("TAGDRIVE_STORAGE__DATA_DIR", data.path())
        .env("TAGDRIVE_OIDC__ISSUER", &idp_url)
        .env("TAGDRIVE_OIDC__CLIENT_ID", "tagdrive")
        .env("TAGDRIVE_OIDC__CLIENT_SECRET", "tagdrive-secret")
        .base_url(&base)
        .spawn()
        .await
        .map_err(|e| format!("start tagdrive: {e}"))?;
    Ok(Running {
        _idp: idp,
        server,
        _data: data,
    })
}

/// Browser-style login (cookie jar, manual redirects); returns the logged-in client.
pub(crate) async fn login(server: &ServerProcess) -> Result<reqwest::Client, String> {
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let get = |url: String| {
        let c = client.clone();
        async move { c.get(url).send().await.map_err(|e| e.to_string()) }
    };
    let r = expect_status(
        get(server.url("/auth/login?login_hint=user")).await?,
        303,
        "/auth/login",
    )
    .await?;
    let r = expect_status(get(location(&r)?).await?, 303, "IdP /authorize").await?;
    let r = expect_status(get(location(&r)?).await?, 303, "/auth/callback").await?;
    drop(r);
    Ok(client)
}

async fn idle(o: Opts) -> Result<(), String> {
    let (binary, mock_idp) = binaries(&o)?;
    let running = start(&binary, &mock_idp).await?;
    let server = &running.server;
    let client = login(server).await?;
    let get = |url: String| {
        let c = client.clone();
        async move { c.get(url).send().await.map_err(|e| e.to_string()) }
    };
    let pid = server.pid();

    expect_status(get(server.url("/api/v1/me")).await?, 200, "GET /api/v1/me").await?;

    let hits = 5u64;
    for _ in 0..hits {
        tokio::time::sleep(Duration::from_secs(o.idle_secs) / u32::try_from(hits).unwrap_or(1))
            .await;
        expect_status(get(server.url("/healthz")).await?, 200, "/healthz").await?;
    }
    let (rss, hwm) = read_rss(pid)?;
    println!(
        "tagdrive idle: VmRSS = {rss} bytes ({:.1} MB), VmHWM = {hwm} bytes, limit = {} bytes",
        rss as f64 / 1e6,
        o.limit
    );
    if rss >= o.limit {
        return Err(format!("VmRSS {rss} >= limit {}", o.limit));
    }
    Ok(())
}
