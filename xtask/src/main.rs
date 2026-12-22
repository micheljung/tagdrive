//! Development tasks: `cargo xtask <task>`.
//!
//! - `rss idle [--binary <tagdrive>] [--mock-idp <tagdrive-mock-idp>] [--idle-secs N] [--limit BYTES]` — AC4 idle
//!   memory check (see [`rss`]).

mod rss;

use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  rss idle [--binary <path>] [--mock-idp <path>] [--idle-secs <n>] [--limit <bytes>]
      Start the release `tagdrive` against the mock IdP, log in once, idle, and check VmRSS < limit
      (default 30000000). Without --binary the release binaries are built first.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("rss") => rss::main(&args[1..]),
        Some("-h" | "--help") | None => {
            eprintln!("{USAGE}");
            if args.is_empty() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            }
        }
        Some(t) => {
            eprintln!("unknown task: {t}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
