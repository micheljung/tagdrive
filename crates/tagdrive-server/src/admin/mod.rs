//! `tagdrive admin ...` subcommands.

pub mod fsck;

use std::process::ExitCode;

use crate::app::acquire_data_dir_lock;
use crate::config::Config;

/// Exit code: integrity errors found.
pub const EXIT_INTEGRITY: u8 = 1;
/// Exit code: fixable issues found (run with `--repair`).
pub const EXIT_ISSUES: u8 = 3;

/// `tagdrive admin fsck [--repair]` (§3.10). Takes the data-dir lock, so it refuses to run while the server is up.
/// Exit 0 = clean (or every issue repaired), 1 = integrity errors, 3 = fixable issues found without `--repair`.
pub async fn fsck(config: &Config, repair: bool) -> anyhow::Result<ExitCode> {
    let _lock = acquire_data_dir_lock(&config.storage.data_dir)?;
    let report = fsck::run(&config.storage.data_dir, repair).await?;
    for e in &report.integrity_errors {
        println!("INTEGRITY ERROR: {e}");
    }
    for i in &report.issues {
        println!("{}: {i}", if repair { "repaired" } else { "issue" });
    }
    let code = if !report.integrity_errors.is_empty() {
        EXIT_INTEGRITY
    } else if !report.issues.is_empty() && !repair {
        EXIT_ISSUES
    } else {
        0
    };
    println!(
        "fsck: {} integrity error(s), {} issue(s){}",
        report.integrity_errors.len(),
        report.issues.len(),
        if repair { " (repaired)" } else { "" }
    );
    Ok(ExitCode::from(code))
}
