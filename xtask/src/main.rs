//! Development tasks: `cargo xtask <task>`.
//!
//! - `rss idle [--binary <tagdrive>] [--mock-idp <tagdrive-mock-idp>] [--idle-secs N] [--limit BYTES]` — AC4 idle
//!   memory check (see [`rss`]).
//! - `rss transfer-2g [--binary <tagdrive>] [--bytes N] [--no-session] [--limit BYTES]` — AC5 peak memory while
//!   uploading (block protocol + upload session) and downloading (full + range) a 2 GiB file.
//! - `openapi [--check]` — write `docs/openapi.json` from the server's annotations, or check it is up to date (see
//!   [`openapi`]).

mod openapi;
mod rss;
mod transfer;

use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  rss idle [--binary <path>] [--mock-idp <path>] [--idle-secs <n>] [--limit <bytes>]
      Start the release `tagdrive` against the mock IdP, log in once, idle, and check VmRSS < limit
      (default 30000000). Without --binary the release binaries are built first.
  rss transfer-2g [--binary <path>] [--mock-idp <path>] [--bytes <n>] [--no-session] [--limit <bytes>]
      Upload a 2 GiB file via the block protocol and an upload session, download it fully and the last
      100 MiB as a range; check BLAKE3 equality and VmHWM < limit (default 100000000).
  openapi [--check]
      Write the server's OpenAPI document to docs/openapi.json; with --check, fail if the committed
      file differs from the generated one.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("rss") => rss::main(&args[1..]),
        Some("openapi") => openapi::main(&args[1..]),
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
