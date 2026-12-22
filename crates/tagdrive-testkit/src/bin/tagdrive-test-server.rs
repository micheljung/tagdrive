//! `tagdrive-test-server`: `tagdrive serve` with the `test-hooks` feature — fault/pause injection points, an
//! adjustable clock and unauthenticated `/__test/*` control routes. For integration tests only; never shipped.
//!
//! Configuration as for `tagdrive` (`TAGDRIVE_CONFIG` file and `TAGDRIVE_<SECTION>__<KEY>` variables).
//!
//! The `/__test/*` routes are unauthenticated, so the binary refuses to start unless `server.bind` is a loopback
//! address or `TAGDRIVE_TEST_SERVER_ALLOW_ANY=1` is set.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use tagdrive_server::app::{self, ServeOptions};
use tagdrive_server::config::Config;
use tagdrive_server::hooks::CommitHooks;
use tagdrive_server::telemetry;
use tagdrive_server::test_hooks::{self, TestControl};

fn main() -> ExitCode {
    let path = std::env::var_os("TAGDRIVE_CONFIG").map(PathBuf::from);
    let config = match Config::load(path.as_deref()).map(|c| (c.validate_for_serve(), c)) {
        Ok((Ok(()), c)) => c,
        Ok((Err(e), _)) | Err(e) => {
            eprintln!("tagdrive-test-server: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = check_bind(&config) {
        eprintln!("tagdrive-test-server: {e}");
        return ExitCode::from(2);
    }
    telemetry::init(&config.log);
    let runtime = match app::build_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tagdrive-test-server: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let control = TestControl::default();
    let opts = ServeOptions {
        clock: Arc::clone(&control.clock) as _,
        hooks: CommitHooks::with_registry(Arc::clone(&control.registry)),
        extra_routes: Some(test_hooks::router(control)),
    };
    match runtime.block_on(app::serve_with(config, opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tagdrive-test-server: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Opt-out of the loopback-only bind check.
const ALLOW_ANY_ENV: &str = "TAGDRIVE_TEST_SERVER_ALLOW_ANY";

fn check_bind(config: &Config) -> Result<(), String> {
    let allow_any = std::env::var_os(ALLOW_ANY_ENV).is_some_and(|v| v == "1");
    if config.server.bind.ip().is_loopback() || allow_any {
        Ok(())
    } else {
        Err(format!(
            "refusing to bind {} (unauthenticated /__test routes): use a loopback address or set {ALLOW_ANY_ENV}=1",
            config.server.bind
        ))
    }
}
