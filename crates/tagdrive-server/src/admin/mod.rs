//! `tagdrive admin ...` subcommands.

use std::process::ExitCode;

use crate::config::Config;

/// `tagdrive admin fsck [--repair]` (§3.10). Implemented in M4a; until then it reports unavailability and exits 2.
pub async fn fsck(_config: &Config, _repair: bool) -> anyhow::Result<ExitCode> {
    eprintln!("tagdrive admin fsck: fsck not yet available");
    Ok(ExitCode::from(2))
}
