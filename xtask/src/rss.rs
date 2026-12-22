//! `cargo xtask rss idle`: AC4 idle-memory check.
//!
//! Builds (or takes) the release `tagdrive` and `tagdrive-mock-idp` binaries, starts the IdP and the server on a
//! fresh temp data dir, waits for `/readyz`, performs one browser-style login and one authenticated
//! `GET /api/v1/me`, then idles for `--idle-secs` (default 10) with a few `/healthz` hits, reads `VmRSS` from
//! `/proc/<pid>/status` and fails if it is `>= --limit` bytes (default 30 000 000, decimal MB per plan §1).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use tagdrive_testkit::{free_local_addr, temp_dir, ServerProcess};

const DEFAULT_LIMIT: u64 = 30_000_000;
const DEFAULT_IDLE_SECS: u64 = 10;

struct Opts {
    binary: Option<PathBuf>,
    mock_idp: Option<PathBuf>,
    idle_secs: u64,
    limit: u64,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        binary: None,
        mock_idp: None,
        idle_secs: DEFAULT_IDLE_SECS,
        limit: DEFAULT_LIMIT,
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
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

pub fn main(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("idle") => {}
        _ => {
            eprintln!("usage: cargo xtask rss idle [--binary <path>] [--mock-idp <path>] [--idle-secs <n>] [--limit <bytes>]");
            return ExitCode::from(2);
        }
    }
    let opts = match parse(&args[1..]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask rss: {e}");
            return ExitCode::from(2);
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    match rt.block_on(idle(opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask rss idle: {e}");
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
    let status = Command::new(cargo)
        .current_dir(workspace_root())
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "tagdrive-server",
            "--bin",
            "tagdrive",
            "-p",
            "tagdrive-testkit",
            "--bin",
            "tagdrive-mock-idp",
        ])
        .status()
        .map_err(|e| format!("run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed: {status}"));
    }
    let dir = target_dir().join("release");
    Ok((dir.join("tagdrive"), dir.join("tagdrive-mock-idp")))
}

/// `(VmRSS, VmHWM)` in bytes.
fn read_rss(pid: u32) -> Result<(u64, u64), String> {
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

async fn expect_status(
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

fn location(resp: &reqwest::Response) -> Result<String, String> {
    resp.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| "missing Location header".to_owned())
}

async fn idle(o: Opts) -> Result<(), String> {
    let (binary, mock_idp) = match (o.binary, o.mock_idp) {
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

    let idp_addr = free_local_addr();
    let idp_url = format!("http://{idp_addr}");
    let _idp = ServerProcess::builder(&mock_idp)
        .env("MOCK_IDP_BIND", idp_addr.to_string())
        .base_url(&idp_url)
        .ready_path("/.well-known/openid-configuration")
        .spawn()
        .await
        .map_err(|e| format!("start mock IdP: {e}"))?;

    let data = temp_dir();
    let addr = free_local_addr();
    let base = format!("http://{addr}");
    let server = ServerProcess::builder(&binary)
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
    let pid = server.pid();

    // One browser login (cookie jar, manual redirects) and one authenticated GET /api/v1/me.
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
