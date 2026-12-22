//! `tagdrive-test-server`: `tagdrive serve` with the `test-hooks` feature — fault/pause injection points, an
//! adjustable clock and unauthenticated `/__test/*` control routes. For integration tests only; never shipped.
//!
//! Configuration as for `tagdrive` (`TAGDRIVE_CONFIG` file and `TAGDRIVE_<SECTION>__<KEY>` variables).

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
