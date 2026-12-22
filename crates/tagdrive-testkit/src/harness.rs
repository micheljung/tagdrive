//! Generic process/test harness helpers: temp dirs, free ports and a [`ServerProcess`] that spawns a server binary,
//! waits for its readiness endpoint and kills it on drop.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub use tempfile::TempDir;

/// A fresh temporary directory (`tagdrive-test-*`), removed on drop.
pub fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("tagdrive-test-")
        .tempdir()
        .expect("create temp dir")
}

/// A currently free `127.0.0.1:<port>` (bound then released; a small reuse race is accepted in tests).
pub fn free_local_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("bind 127.0.0.1:0")
}

/// Builder for [`ServerProcess`].
#[derive(Debug)]
pub struct ServerProcessBuilder {
    program: PathBuf,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    current_dir: Option<PathBuf>,
    base_url: String,
    ready_path: String,
    timeout: Duration,
}

impl ServerProcessBuilder {
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Base URL the server will listen on (e.g. `http://127.0.0.1:<port>`); the caller configures the server to match.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_owned();
        self
    }

    /// Path polled until it returns 200 (default `/readyz`).
    pub fn ready_path(mut self, path: impl Into<String>) -> Self {
        self.ready_path = path.into();
        self
    }

    /// Maximum time to wait for readiness (default 120 s).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Spawns the process (stdout+stderr go to a log file) and waits until `ready_path` answers 200.
    /// On failure the error message includes the captured log.
    pub async fn spawn(self) -> io::Result<ServerProcess> {
        let log_dir = temp_dir();
        let log_path = log_dir.path().join("server.log");
        let log = File::create(&log_path)?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .envs(self.envs.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        if let Some(dir) = &self.current_dir {
            cmd.current_dir(dir);
        }
        let child = cmd.spawn().map_err(|e| {
            io::Error::new(e.kind(), format!("spawn {}: {e}", self.program.display()))
        })?;
        let mut proc = ServerProcess {
            child: Some(child),
            base_url: self.base_url,
            log_path,
            _log_dir: log_dir,
        };
        proc.wait_ready(&self.ready_path, self.timeout).await?;
        Ok(proc)
    }
}

/// A spawned server process. Killed (SIGKILL) on drop unless already stopped.
#[derive(Debug)]
pub struct ServerProcess {
    child: Option<Child>,
    base_url: String,
    log_path: PathBuf,
    _log_dir: TempDir,
}

impl ServerProcess {
    pub fn builder(program: impl Into<PathBuf>) -> ServerProcessBuilder {
        ServerProcessBuilder {
            program: program.into(),
            args: Vec::new(),
            envs: Vec::new(),
            current_dir: None,
            base_url: String::new(),
            ready_path: "/readyz".into(),
            // Generous: a fresh data dir pre-creates 65 536 block prefix directories before the listener binds,
            // which takes tens of seconds when many test servers start at once on a loaded machine.
            timeout: Duration::from_secs(120),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `base_url + path`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// OS process id (0 once the process has been reaped).
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    /// Captured stdout+stderr so far.
    pub fn logs(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    /// Returns the exit status if the process has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => c.try_wait(),
            None => Ok(None),
        }
    }

    /// Sends SIGTERM (graceful shutdown) and waits up to `timeout`, then SIGKILLs. Blocks the calling thread.
    pub fn terminate(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        let Some(mut child) = self.child.take() else {
            return Err(io::Error::other("process already stopped"));
        };
        send_sigterm(&child)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                child.kill()?;
                return child.wait();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// SIGKILLs the process and reaps it.
    pub fn kill(&mut self) -> io::Result<ExitStatus> {
        let Some(mut child) = self.child.take() else {
            return Err(io::Error::other("process already stopped"));
        };
        let _ = child.kill();
        child.wait()
    }

    async fn wait_ready(&mut self, path: &str, timeout: Duration) -> io::Result<()> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(io::Error::other)?;
        let url = self.url(path);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.try_wait()? {
                return Err(io::Error::other(format!(
                    "server exited before ready ({status}); log:\n{}",
                    self.logs()
                )));
            }
            if let Ok(resp) = client.get(&url).send().await {
                if resp.status() == reqwest::StatusCode::OK {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{url} not ready after {timeout:?}; log:\n{}", self.logs()),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn send_sigterm(child: &Child) -> io::Result<()> {
    let pid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
    // SAFETY: plain kill(2) on a pid we own and have not reaped yet.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn send_sigterm(child: &Child) -> io::Result<()> {
    let _ = child;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SIGTERM requires unix",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_idp::MockIdp;

    #[tokio::test]
    async fn spawn_failure_reports_log() {
        let err = ServerProcess::builder("/bin/sh")
            .args(["-c", "echo boom >&2; exit 3"])
            .base_url(format!("http://{}", free_local_addr()))
            .spawn()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
    }

    #[tokio::test]
    async fn waits_for_ready_and_terminates() {
        // Use the in-process mock IdP as the "ready" endpoint and a sleeping child as the process.
        let idp = MockIdp::start().await.unwrap();
        let mut p = ServerProcess::builder("/bin/sh")
            .args(["-c", "exec sleep 30"])
            .base_url(idp.issuer())
            .ready_path("/.well-known/openid-configuration")
            .spawn()
            .await
            .unwrap();
        assert!(p.pid() > 0);
        assert_eq!(p.url("/x"), format!("{}/x", idp.issuer()));
        let status = p.terminate(Duration::from_secs(5)).unwrap();
        assert!(!status.success());
    }
}
