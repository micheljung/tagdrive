//! CLI configuration file (`$TAGDRIVE_CLI_CONFIG`, else `$XDG_CONFIG_HOME/tagdrive/config.toml`, else
//! `~/.config/tagdrive/config.toml`), written with mode 0600 because it holds the access token.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Server base URL, e.g. `https://drive.example.com`.
    pub server: String,
    /// Personal access token (`tdp_…`).
    pub token: String,
    /// Sent as `X-TagDrive-Client-Id` (recorded as `origin` of change events).
    pub client_id: String,
}

/// Location of the configuration file.
pub fn path() -> anyhow::Result<PathBuf> {
    if let Some(p) = std::env::var_os("TAGDRIVE_CLI_CONFIG").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => match std::env::var_os("HOME").filter(|p| !p.is_empty()) {
            Some(h) => PathBuf::from(h).join(".config"),
            None => bail!("cannot locate the config directory: set TAGDRIVE_CLI_CONFIG or HOME"),
        },
    };
    Ok(base.join("tagdrive").join("config.toml"))
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let s = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                bail!("not logged in: run `tagdrive-cli login --server URL --token tdp_...`")
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&s).with_context(|| format!("parsing {}", path.display()))
    }

    /// Writes the file atomically with mode 0600 (parent directory 0700 when created).
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !dir.exists() {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("toml.tmp");
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(toml::to_string(self)?.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}
