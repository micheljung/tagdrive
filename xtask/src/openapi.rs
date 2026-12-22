//! `openapi [--check]`: writes the server's OpenAPI document to `docs/openapi.json`, or (`--check`) fails if the
//! committed file differs from what the code generates.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Committed location of the document, relative to the workspace root.
const DOC: &str = "docs/openapi.json";

pub fn main(args: &[String]) -> ExitCode {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => {
            eprintln!("usage: cargo xtask openapi [--check]");
            return ExitCode::from(2);
        }
    };
    let path = workspace_root().join(DOC);
    let spec = tagdrive_server::openapi::spec_json();
    if check {
        match std::fs::read_to_string(&path) {
            Ok(committed) if committed == spec => {
                println!("{DOC} is up to date");
                ExitCode::SUCCESS
            }
            Ok(_) => {
                eprintln!("{DOC} is out of date; run `cargo xtask openapi` and commit the result");
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!(
                    "cannot read {}: {e}; run `cargo xtask openapi`",
                    path.display()
                );
                ExitCode::FAILURE
            }
        }
    } else {
        match std::fs::write(&path, spec) {
            Ok(()) => {
                println!("wrote {DOC}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("cannot write {}: {e}", path.display());
                ExitCode::FAILURE
            }
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace root")
        .to_path_buf()
}
