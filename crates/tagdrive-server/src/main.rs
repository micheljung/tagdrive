//! `tagdrive` — self-hosted file storage server.

mod admin;
mod api;
mod app;
// Foundation APIs (config accessors, error constructors, notify registry) are consumed by later milestones.
#[allow(dead_code)]
mod config;
#[allow(dead_code)]
mod error;
#[allow(dead_code)]
mod state;
mod telemetry;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config::Config;

#[derive(Debug, Parser)]
#[command(name = "tagdrive", version, about = "TagDrive file storage server")]
struct Cli {
    /// TOML configuration file; `TAGDRIVE_<SECTION>__<KEY>` environment variables override it.
    #[arg(long, short, global = true, env = "TAGDRIVE_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server (default).
    Serve,
    /// Offline administration.
    Admin {
        #[command(subcommand)]
        command: AdminCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
    /// Check block store and metadata consistency (run while the server is stopped).
    Fsck {
        /// Repair fixable inconsistencies.
        #[arg(long)]
        repair: bool,
    },
}

/// Exit code for configuration/usage errors.
const EXIT_CONFIG: u8 = 2;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve);

    let config = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tagdrive: {e}");
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let valid = match command {
        Command::Serve => config.validate_for_serve(),
        Command::Admin { .. } => config.validate(),
    };
    if let Err(e) = valid {
        eprintln!("tagdrive: {e}");
        return ExitCode::from(EXIT_CONFIG);
    }
    telemetry::init(&config.log);

    let runtime = match build_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tagdrive: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async move {
        match command {
            Command::Serve => app::serve(config).await.map(|()| ExitCode::SUCCESS),
            Command::Admin {
                command: AdminCommand::Fsck { repair },
            } => admin::fsck(&config, repair).await,
        }
    });
    match result {
        Ok(code) => code,
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "fatal");
            eprintln!("tagdrive: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Multi-threaded runtime sized for the RSS budget (§3.13): `min(cpus, 4)` workers, 16 blocking threads.
fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpus.min(4))
        .max_blocking_threads(16)
        .thread_name("tagdrive-worker")
        .enable_all()
        .build()
}
