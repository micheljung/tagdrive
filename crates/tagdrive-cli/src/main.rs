//! `tagdrive-cli` — command-line client for TagDrive: login with a personal access token, browse, labels,
//! block-protocol uploads with conflict copies, resumable downloads and one-way folder mirroring (`pull`).

mod client;
mod config;
mod conflict;
mod download;
mod http;
mod pull;
mod state;
mod upload;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{bail, Context as _};
use clap::{Parser, Subcommand};
use serde::Serialize;
use tagdrive_core::api::{NodeKind, NodeSnapshot, OnConflict};
use tagdrive_core::LabelId;

use crate::client::{Api, Target};
use crate::config::Config;
use crate::http::{api_error, Http};
use crate::state::{local_path, stamp, LocalEntry, MirrorState, RemoteNode};
use crate::upload::Plan;

/// Hint printed for `401 reauth_required` (plan §3.12).
const REAUTH_HINT: &str = "log in to the web UI once to reactivate your tokens";

#[derive(Parser)]
#[command(name = "tagdrive-cli", version, about = "TagDrive command-line client")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Store server URL and personal access token (verified with `GET /me`).
    Login {
        /// Server base URL, e.g. https://drive.example.com
        #[arg(long)]
        server: String,
        /// Personal access token (`tdp_…`), created in the web UI.
        #[arg(long, env = "TAGDRIVE_TOKEN", hide_env_values = true)]
        token: String,
        /// Client id sent as `X-TagDrive-Client-Id` (default: kept from the old config, else generated).
        #[arg(long)]
        client_id: Option<String>,
    },
    /// List a folder (or show a file) by path or id.
    Ls {
        #[arg(default_value = "/")]
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a folder.
    Mkdir {
        path: String,
        /// Create missing parent folders.
        #[arg(short, long)]
        parents: bool,
    },
    /// Manage labels.
    Labels {
        #[command(subcommand)]
        command: LabelCommand,
    },
    /// Show storage usage.
    Usage {
        #[arg(long)]
        json: bool,
    },
    /// Upload a file (block protocol; only missing blocks are sent).
    ///
    /// Without REMOTE_FOLDER a file inside a pulled mirror goes to its mirrored location (based on the revision
    /// last pulled); otherwise to the root folder. An existing file of the same name gets a new revision; if it
    /// changed meanwhile the upload is stored as `<name> (conflict <host> <date>)`.
    Upload {
        local: PathBuf,
        remote_folder: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Download a file (resumes an interrupted download).
    Download {
        remote: String,
        local: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Mirror a remote folder into a local directory (incremental via the change feed, block-level delta).
    Pull {
        remote_folder: String,
        local_dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum LabelCommand {
    /// List labels.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Create a label.
    Create {
        name: String,
        /// `#rrggbb`
        #[arg(long)]
        color: Option<String>,
    },
    /// Attach labels (names or ids) to a node (path or id).
    Assign {
        node: String,
        #[arg(required = true)]
        labels: Vec<String>,
    },
    /// Detach labels from a node.
    Unassign {
        node: String,
        #[arg(required = true)]
        labels: Vec<String>,
    },
    /// Nodes carrying all (or with --any, any) of the labels.
    View {
        #[arg(required = true)]
        labels: Vec<String>,
        #[arg(long)]
        any: bool,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(cli.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if api_error(&e).is_some_and(|a| a.is(401, "reauth_required")) {
                eprintln!("error: {REAUTH_HINT}");
                return ExitCode::from(3);
            }
            if api_error(&e).is_some_and(|a| a.status == 401) {
                eprintln!("error: {e:#}\nhint: the token is invalid, expired or revoked; create a new one in the web UI and run `tagdrive-cli login`");
                return ExitCode::from(3);
            }
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn print_json(v: &impl Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

struct Session {
    config: Config,
    api: Api,
}

fn session() -> anyhow::Result<Session> {
    let config = Config::load(&config::path()?)?;
    let http = Http::new(&config.server, &config.token, Some(&config.client_id))?;
    Ok(Session {
        config,
        api: Api::new(http),
    })
}

/// Human-readable byte count (binary units).
fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn print_nodes(nodes: &[NodeSnapshot]) {
    for n in nodes {
        match n.kind {
            NodeKind::Folder => println!("d {:>10}  {}/  {}", "-", n.name, n.id),
            NodeKind::File => println!("f {:>10}  {}  {}", human(n.size), n.name, n.id),
        }
    }
}

async fn run(cmd: Command) -> anyhow::Result<()> {
    match cmd {
        Command::Login {
            server,
            token,
            client_id,
        } => login(server, token, client_id).await,
        Command::Ls { target, json } => {
            let s = session()?;
            let node = s.api.resolve(&target).await?;
            let list = match node.kind {
                NodeKind::Folder => s.api.children(node.id).await?,
                NodeKind::File => vec![node],
            };
            if json {
                print_json(&list)
            } else {
                print_nodes(&list);
                Ok(())
            }
        }
        Command::Mkdir { path, parents } => {
            let s = session()?;
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            let Some((last, init)) = parts.split_last() else {
                bail!("mkdir needs a folder name");
            };
            let mut cur = s.api.root().await?;
            for p in init {
                cur = match s.api.child_named(cur.id, p).await? {
                    Some(c) if c.kind == NodeKind::Folder => c,
                    Some(_) => bail!("{p:?} is a file"),
                    None if parents => s.api.create_folder(cur.id, p, OnConflict::Reject).await?,
                    None => bail!("no such folder: {p:?} (use -p to create parents)"),
                };
            }
            if parents {
                if let Some(c) = s.api.child_named(cur.id, last).await? {
                    if c.kind == NodeKind::Folder {
                        println!("{}", c.id);
                        return Ok(());
                    }
                }
            }
            let f = s
                .api
                .create_folder(cur.id, last, OnConflict::Reject)
                .await?;
            println!("{}", f.id);
            Ok(())
        }
        Command::Labels { command } => labels(command).await,
        Command::Usage { json } => {
            let s = session()?;
            let me = s.api.me().await?;
            if json {
                return print_json(&me);
            }
            let pct = if me.quota_bytes == 0 {
                0.0
            } else {
                me.used_bytes as f64 * 100.0 / me.quota_bytes as f64
            };
            println!(
                "used {} of {} ({pct:.1}%)",
                human(me.used_bytes),
                human(me.quota_bytes)
            );
            Ok(())
        }
        Command::Upload {
            local,
            remote_folder,
            json,
        } => cmd_upload(&local, remote_folder.as_deref(), json).await,
        Command::Download {
            remote,
            local,
            json,
        } => {
            let s = session()?;
            let node = s.api.resolve(&remote).await?;
            if node.kind != NodeKind::File {
                bail!("{remote:?} is a folder; use `pull` for folders");
            }
            let dest = if local.is_dir() {
                local.join(&node.name)
            } else {
                local
            };
            let stats = download::download(&s.api, node.id, &dest).await?;
            if json {
                print_json(&stats)
            } else {
                println!(
                    "downloaded {} ({}) to {}",
                    node.name,
                    human(stats.bytes_total),
                    dest.display()
                );
                Ok(())
            }
        }
        Command::Pull {
            remote_folder,
            local_dir,
            json,
        } => {
            let s = session()?;
            let folder = s.api.resolve(&remote_folder).await?;
            if folder.kind != NodeKind::Folder {
                bail!("{remote_folder:?} is not a folder");
            }
            let stats = pull::pull(&s.api, &s.config.server, folder.id, &local_dir).await?;
            if json {
                print_json(&stats)
            } else {
                println!(
                    "{} files; {} updated, {} moved, {} deleted; fetched {} ({} blocks), reused {}",
                    stats.files_total,
                    stats.files_fetched,
                    stats.files_moved,
                    stats.files_deleted,
                    human(stats.bytes_fetched),
                    stats.blocks_fetched,
                    human(stats.bytes_reused)
                );
                Ok(())
            }
        }
    }
}

async fn login(server: String, token: String, client_id: Option<String>) -> anyhow::Result<()> {
    let path = config::path()?;
    let old_id = Config::load(&path).ok().map(|c| c.client_id);
    let client_id = client_id
        .or(old_id)
        .unwrap_or_else(|| format!("cli-{}", uuid::Uuid::now_v7()));
    let http = Http::new(&server, &token, Some(&client_id))?;
    let me = Api::new(http).me().await.context("verifying the token")?;
    let config = Config {
        server: server.trim_end_matches('/').to_owned(),
        token,
        client_id,
    };
    config.save(&path)?;
    let who = me
        .email
        .or(me.display_name)
        .unwrap_or_else(|| me.id.to_string());
    println!("logged in to {} as {who}", config.server);
    Ok(())
}

async fn labels(cmd: LabelCommand) -> anyhow::Result<()> {
    let s = session()?;
    match cmd {
        LabelCommand::List { json } => {
            let all = s.api.labels().await?;
            if json {
                return print_json(&all);
            }
            for l in all {
                println!("{}  {}  {}", l.name, l.color.unwrap_or_default(), l.id);
            }
        }
        LabelCommand::Create { name, color } => {
            let l = s.api.create_label(&name, color).await?;
            println!("{}", l.id);
        }
        LabelCommand::Assign { node, labels } => assign(&s.api, &node, &labels, true).await?,
        LabelCommand::Unassign { node, labels } => assign(&s.api, &node, &labels, false).await?,
        LabelCommand::View { labels, any, json } => {
            let mut ids: Vec<LabelId> = Vec::new();
            for l in &labels {
                ids.push(s.api.resolve_label(l).await?.id);
            }
            let nodes = s.api.label_view(&ids, any).await?;
            if json {
                return print_json(&nodes);
            }
            print_nodes(&nodes);
        }
    }
    Ok(())
}

async fn assign(api: &Api, node: &str, labels: &[String], on: bool) -> anyhow::Result<()> {
    let n = api.resolve(node).await?;
    for l in labels {
        let label = api.resolve_label(l).await?;
        api.set_label(n.id, label.id, on).await?;
    }
    Ok(())
}

/// `--json` output of `upload`.
#[derive(Serialize)]
struct UploadReport {
    #[serde(flatten)]
    stats: upload::UploadStats,
    node_id: String,
    revision_id: String,
    name: String,
    conflict_copy: Option<String>,
}

async fn cmd_upload(local: &Path, remote_folder: Option<&str>, json: bool) -> anyhow::Result<()> {
    let s = session()?;
    let meta = std::fs::metadata(local).with_context(|| format!("{}", local.display()))?;
    if !meta.is_file() {
        bail!("{} is not a regular file", local.display());
    }
    let file_name = local
        .file_name()
        .and_then(|n| n.to_str())
        .context("local file name is not valid UTF-8")?
        .to_owned();
    let mirror = match remote_folder {
        None => MirrorState::find(local)?,
        Some(_) => None,
    };
    let outcome = if let Some((root, mut st)) = mirror {
        let rel = std::path::absolute(local)?
            .strip_prefix(&root)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let plan = mirror_plan(&st, &rel, &file_name)?;
        let out = upload::upload(&s.api, local, &plan).await?;
        record_mirror_upload(&mut st, &root, local, &rel, &out)?;
        st.save(&root)?;
        out
    } else {
        let folder = s.api.resolve(remote_folder.unwrap_or("/")).await?;
        if folder.kind != NodeKind::Folder {
            bail!("{:?} is not a folder", folder.name);
        }
        let target = match s.api.child_named(folder.id, &file_name).await? {
            Some(n) if n.kind == NodeKind::File => Target::Revision {
                node: n.id,
                base: n.current_revision_id,
            },
            Some(_) => bail!("{file_name:?} is a folder on the server"),
            None => Target::New {
                parent: folder.id,
                name: file_name.clone(),
                on_conflict: OnConflict::Reject,
            },
        };
        let plan = Plan {
            target,
            parent: folder.id,
            name: file_name,
        };
        upload::upload(&s.api, local, &plan).await?
    };
    if json {
        print_json(&UploadReport {
            stats: outcome.stats.clone(),
            node_id: outcome.result.node.id.to_string(),
            revision_id: outcome.result.revision_id.to_string(),
            name: outcome.result.node.name.clone(),
            conflict_copy: outcome.conflict_copy.clone(),
        })
    } else {
        println!(
            "uploaded {} ({}; sent {} in {} of {} blocks)",
            outcome.result.node.name,
            human(outcome.stats.bytes_total),
            human(outcome.stats.bytes_sent),
            outcome.stats.blocks_sent,
            outcome.stats.blocks_total
        );
        Ok(())
    }
}

/// Upload plan for the file at mirror-relative path `rel`.
fn mirror_plan(st: &MirrorState, rel: &str, file_name: &str) -> anyhow::Result<Plan> {
    if let Some((id, e)) = st.local_at(rel) {
        if e.kind != NodeKind::File {
            bail!("{rel} is a folder in the mirror");
        }
        let parent = st
            .remote
            .get(&id)
            .and_then(|r| r.parent_id)
            .unwrap_or(st.folder_id);
        return Ok(Plan {
            target: Target::Revision {
                node: id,
                base: e.revision_id,
            },
            parent,
            name: st
                .remote
                .get(&id)
                .map_or_else(|| file_name.to_owned(), |r| r.name.clone()),
        });
    }
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    let parent = if dir.is_empty() {
        st.folder_id
    } else {
        match st.local_at(dir) {
            Some((id, e)) if e.kind == NodeKind::Folder => id,
            _ => bail!("folder {dir:?} is not on the server; create it (mkdir) and pull first"),
        }
    };
    Ok(Plan {
        target: Target::New {
            parent,
            name: file_name.to_owned(),
            on_conflict: OnConflict::Reject,
        },
        parent,
        name: file_name.to_owned(),
    })
}

/// Records an upload from inside a mirror so the next `pull` does not fetch it back. A conflict copy is renamed
/// locally to its server name (the original path then receives the server's version on the next pull).
fn record_mirror_upload(
    st: &mut MirrorState,
    root: &Path,
    local: &Path,
    rel: &str,
    out: &upload::Outcome,
) -> anyhow::Result<()> {
    let node = &out.result.node;
    let rel = if out.conflict_copy.is_some() {
        let new_rel = match rel.rsplit_once('/') {
            Some((d, _)) => format!("{d}/{}", node.name),
            None => node.name.clone(),
        };
        let dest = local_path(root, &new_rel);
        if dest.exists() {
            bail!("{} already exists", dest.display());
        }
        std::fs::rename(local, &dest)?;
        eprintln!("local file renamed to {}", dest.display());
        new_rel
    } else {
        rel.to_owned()
    };
    let (size, mtime_ms) = stamp(&local_path(root, &rel)).unwrap_or((0, 0));
    st.remote.insert(node.id, RemoteNode::from(node));
    st.local.insert(
        node.id,
        LocalEntry {
            path: rel,
            kind: NodeKind::File,
            revision_id: Some(out.result.revision_id),
            size,
            mtime_ms,
            blocks: out.chunks.iter().map(|c| c.entry).collect(),
        },
    );
    Ok(())
}
