//! Server configuration: TOML file (`--config`) overlaid with `TAGDRIVE_<SECTION>__<KEY>` environment variables.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use figment::providers::{Env, Format, Toml};
use figment::Figment;
use serde::Deserialize;
use url::Url;

/// A secret string: never printed by `Debug`/`Display`.
#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"[redacted]\"")
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub oidc: OidcConfig,
    pub auth: AuthConfig,
    pub quota: QuotaConfig,
    pub upload: UploadConfig,
    pub gc: GcConfig,
    pub download: DownloadConfig,
    pub trash: TrashConfig,
    pub limits: LimitsConfig,
    pub log: LogConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    /// Externally visible base URL; its scheme decides cookie security (§3.12). Required.
    pub public_url: Option<Url>,
    /// Allow an `http://` public URL (dev only): cookies drop `Secure` and the `__Host-` prefix.
    pub allow_insecure_http: bool,
    /// Separate Prometheus listener (`/metrics`); off when unset.
    pub metrics_bind: Option<SocketAddr>,
    /// Graceful shutdown deadline for in-flight requests.
    pub shutdown_timeout_secs: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 8080)),
            public_url: None,
            allow_insecure_http: false,
            metrics_bind: None,
            shutdown_timeout_secs: 30,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    /// `/readyz` reports not ready below this many free bytes on the data volume.
    pub min_free_bytes: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("data"),
            min_free_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcConfig {
    pub issuer: Option<Url>,
    pub client_id: String,
    pub client_secret: Secret,
    pub scopes: Vec<String>,
    /// Claim inspected for admin membership (string or array of strings).
    pub admin_claim: String,
    pub admin_value: String,
    /// Fetch userinfo after the token exchange and merge its claims (sub must match).
    pub use_userinfo: bool,
    /// Accept a discovery document whose `token_endpoint`, `userinfo_endpoint` or `jwks_uri` is on a different host
    /// than `issuer`. Off by default: a tampered or misconfigured discovery document could otherwise send the client
    /// secret, authorization codes and access tokens to (or take signing keys from) a foreign host. Enable only for
    /// providers that really serve these endpoints from another host.
    pub allow_cross_origin_endpoints: bool,
}

impl Default for OidcConfig {
    fn default() -> Self {
        Self {
            issuer: None,
            client_id: String::new(),
            client_secret: Secret::default(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
            admin_claim: "groups".into(),
            admin_value: "tagdrive-admins".into(),
            use_userinfo: true,
            allow_cross_origin_endpoints: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub session_idle_hours: u64,
    pub session_absolute_hours: u64,
    /// Absolute session lifetime for admins.
    pub admin_session_hours: u64,
    pub pat_default_days: u64,
    /// Sessions/PATs rejected when the last web login is older than this.
    pub max_offline_days: u64,
    /// Minimum interval between JWKS refreshes triggered by an unknown `kid`.
    pub jwks_refresh_min_secs: u64,
    /// Maximum number of unexpired pending logins (`/auth/login` without a completed callback). Further logins get
    /// 503 `login_busy` until older ones expire, bounding unauthenticated database writes.
    pub max_pending_logins: u64,
}

/// Default for [`AuthConfig::max_pending_logins`].
pub const MAX_PENDING_LOGINS: u64 = 10_000;

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_idle_hours: 7 * 24,
            session_absolute_hours: 30 * 24,
            admin_session_hours: 12,
            pat_default_days: 90,
            max_offline_days: 30,
            jwks_refresh_min_secs: 60,
            max_pending_logins: MAX_PENDING_LOGINS,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuotaConfig {
    /// Quota assigned at first login (later changes don't affect existing users).
    pub default_bytes: u64,
    /// Maximum number of nodes (files and folders, trashed included) per user.
    pub max_nodes: u64,
}

impl Default for QuotaConfig {
    fn default() -> Self {
        Self {
            default_bytes: 10 * 1024 * 1024 * 1024,
            max_nodes: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadConfig {
    pub max_active_sessions: u32,
    pub session_ttl_hours: u64,
    /// Finished (committed/failed/aborted) upload-session rows are deleted this long after their last activity.
    pub finished_retention_hours: u64,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            max_active_sessions: 8,
            session_ttl_hours: 24,
            finished_retention_hours: 7 * 24,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GcConfig {
    pub interval_secs: u64,
    /// Overrides `interval_secs` with millisecond resolution (tests run the GC every 50 ms).
    pub interval_ms: Option<u64>,
    pub grace_secs: u64,
    /// Lifetime of a block lease granted by a direct PUT.
    pub lease_ttl_secs: u64,
    /// Block prefix directories (`ab/cd/`, 65 536 in total) scanned per maintenance pass for orphan block files
    /// (files without a `blocks` row, e.g. after a crash between promote and the lease transaction); 0 disables.
    /// With the defaults a full cycle takes 128 passes ≈ 21 h.
    pub orphan_scan_dirs: u32,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            interval_secs: 600,
            interval_ms: None,
            grace_secs: 3600,
            lease_ttl_secs: 6 * 3600,
            orphan_scan_dirs: 512,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownloadConfig {
    pub manifest_page_rows: u32,
}

impl GcConfig {
    /// Maintenance/GC loop period.
    pub fn interval(&self) -> std::time::Duration {
        match self.interval_ms {
            Some(ms) => std::time::Duration::from_millis(ms.max(1)),
            None => std::time::Duration::from_secs(self.interval_secs),
        }
    }
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            manifest_page_rows: 1000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrashConfig {
    pub retention_days: u64,
}

impl Default for TrashConfig {
    fn default() -> Self {
        Self { retention_days: 30 }
    }
}

/// Concurrency and body-size limits (§3.2 `limits`, §3.13 memory budget).
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// Concurrent server-side chunking tasks (upload-session completion).
    pub ingest_permits: u32,
    /// Concurrent large JSON bodies (commit/check).
    pub json_body_permits: u32,
    pub commit_body_max_bytes: u64,
    pub check_body_max_bytes: u64,
    /// Maximum size of one upload-session PATCH body.
    pub upload_patch_max_bytes: u64,
    /// A JSON request body must arrive completely within this time (408 `body_timeout`).
    pub body_read_timeout_secs: u64,
    /// Streaming bodies (block PUT, upload PATCH) fail with 408 `body_timeout` when no data arrives for this long.
    pub body_idle_timeout_secs: u64,
    /// Maximum wait for a `json_body_permits` permit (503 `busy`).
    pub json_permit_wait_secs: u64,
    /// Maximum folder nesting depth (the root is depth 0).
    pub max_depth: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            ingest_permits: 2,
            json_body_permits: 2,
            commit_body_max_bytes: 8 * 1024 * 1024,
            check_body_max_bytes: 1024 * 1024,
            upload_patch_max_bytes: 8 * 1024 * 1024,
            body_read_timeout_secs: 30,
            body_idle_timeout_secs: 60,
            json_permit_wait_secs: 30,
            max_depth: 256,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Pretty,
    Json,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing` env-filter directive; `RUST_LOG` overrides it when set.
    pub filter: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Pretty,
            filter: "info".into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config: {0}")]
    Load(#[from] Box<figment::Error>),
    #[error("invalid config:\n  - {}", .0.join("\n  - "))]
    Invalid(Vec<String>),
}

/// Prefix of configuration environment variables (`TAGDRIVE_SERVER__BIND=...`).
pub const ENV_PREFIX: &str = "TAGDRIVE_";

impl Config {
    /// Loads defaults ← TOML file (if given) ← `TAGDRIVE_*__*` environment. Does not validate.
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigError> {
        Self::figment(path)
            .extract()
            .map_err(|e| ConfigError::Load(Box::new(e)))
    }

    pub fn figment(path: Option<&Path>) -> Figment {
        let mut fig = Figment::new();
        if let Some(path) = path {
            fig = fig.merge(Toml::file_exact(path));
        }
        // Only `SECTION__KEY` variables are configuration; others (e.g. TAGDRIVE_CONFIG) are ignored.
        fig.merge(
            Env::prefixed(ENV_PREFIX)
                .filter(|k| k.as_str().contains("__"))
                .split("__"),
        )
    }

    /// Validation shared by all subcommands.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs = Vec::new();
        match &self.server.public_url {
            None => errs.push("server.public_url is required".into()),
            Some(u) => {
                match u.scheme() {
                    "https" => {}
                    "http" if self.server.allow_insecure_http => {}
                    "http" => errs.push(
                        "server.public_url uses http:// — set server.allow_insecure_http = true (development only)"
                            .into(),
                    ),
                    s => errs.push(format!("server.public_url: unsupported scheme {s:?}")),
                }
                if u.query().is_some() || u.fragment().is_some() {
                    errs.push("server.public_url must not contain a query or fragment".into());
                }
            }
        }
        if self.server.metrics_bind == Some(self.server.bind) {
            errs.push("server.metrics_bind must differ from server.bind".into());
        }
        if self.storage.data_dir.as_os_str().is_empty() {
            errs.push("storage.data_dir must not be empty".into());
        }
        let positive: [(&str, u64); 22] = [
            ("auth.session_idle_hours", self.auth.session_idle_hours),
            ("auth.max_pending_logins", self.auth.max_pending_logins),
            (
                "auth.session_absolute_hours",
                self.auth.session_absolute_hours,
            ),
            ("auth.admin_session_hours", self.auth.admin_session_hours),
            ("auth.pat_default_days", self.auth.pat_default_days),
            ("auth.max_offline_days", self.auth.max_offline_days),
            (
                "upload.max_active_sessions",
                self.upload.max_active_sessions.into(),
            ),
            ("upload.session_ttl_hours", self.upload.session_ttl_hours),
            (
                "upload.finished_retention_hours",
                self.upload.finished_retention_hours,
            ),
            ("gc.interval_secs", self.gc.interval_secs),
            ("gc.lease_ttl_secs", self.gc.lease_ttl_secs),
            (
                "download.manifest_page_rows",
                self.download.manifest_page_rows.into(),
            ),
            ("trash.retention_days", self.trash.retention_days),
            ("limits.ingest_permits", self.limits.ingest_permits.into()),
            (
                "limits.json_body_permits",
                self.limits.json_body_permits.into(),
            ),
            (
                "limits.commit_body_max_bytes",
                self.limits.commit_body_max_bytes,
            ),
            (
                "limits.upload_patch_max_bytes",
                self.limits.upload_patch_max_bytes,
            ),
            (
                "limits.body_read_timeout_secs",
                self.limits.body_read_timeout_secs,
            ),
            (
                "limits.body_idle_timeout_secs",
                self.limits.body_idle_timeout_secs,
            ),
            (
                "limits.json_permit_wait_secs",
                self.limits.json_permit_wait_secs,
            ),
            ("limits.max_depth", self.limits.max_depth.into()),
            ("quota.max_nodes", self.quota.max_nodes),
        ];
        errs.extend(
            positive
                .iter()
                .filter(|(_, v)| *v == 0)
                .map(|(k, _)| format!("{k} must be > 0")),
        );
        if self.auth.session_idle_hours > self.auth.session_absolute_hours {
            errs.push("auth.session_idle_hours must not exceed auth.session_absolute_hours".into());
        }
        if let Err(e) = tracing_subscriber::EnvFilter::try_new(&self.log.filter) {
            errs.push(format!("log.filter: {e}"));
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errs))
        }
    }

    /// [`Config::validate`] plus what `serve` needs (OIDC client settings).
    pub fn validate_for_serve(&self) -> Result<(), ConfigError> {
        let mut errs = match self.validate() {
            Ok(()) => Vec::new(),
            Err(ConfigError::Invalid(e)) => e,
            Err(e) => return Err(e),
        };
        match &self.oidc.issuer {
            None => errs.push("oidc.issuer is required".into()),
            Some(u) if u.scheme() == "https" => {}
            Some(u) if u.scheme() == "http" && self.insecure_idp_allowed() => {}
            Some(_) => errs.push(
                "oidc.issuer must be https:// (http:// only with server.allow_insecure_http and an http:// server.public_url)"
                    .into(),
            ),
        }
        if self.oidc.client_id.is_empty() {
            errs.push("oidc.client_id is required".into());
        }
        if self.oidc.client_secret.is_empty() {
            errs.push("oidc.client_secret is required".into());
        }
        if !self.oidc.scopes.iter().any(|s| s == "openid") {
            errs.push("oidc.scopes must include \"openid\"".into());
        }
        if self.oidc.admin_claim.is_empty() {
            errs.push("oidc.admin_claim must not be empty".into());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errs))
        }
    }

    /// Whether plain-http IdP URLs (issuer and discovered endpoints) are accepted: development mode only, i.e.
    /// `server.allow_insecure_http` together with an `http://` public URL.
    pub fn insecure_idp_allowed(&self) -> bool {
        self.server.allow_insecure_http
            && self
                .server
                .public_url
                .as_ref()
                .is_some_and(|u| u.scheme() == "http")
    }

    /// Whether cookies are `Secure` with the `__Host-` prefix (https public URL).
    pub fn secure_cookies(&self) -> bool {
        self.server
            .public_url
            .as_ref()
            .is_some_and(|u| u.scheme() == "https")
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err)] // figment::Jail closures return figment::Error
mod tests {
    use super::*;
    use figment::Jail;

    const MINIMAL: &str = r#"
        [server]
        public_url = "https://drive.example.org"
        [oidc]
        issuer = "https://idp.example.org/realms/x"
        client_id = "tagdrive"
        client_secret = "s3cret-value"
    "#;

    fn load_in(jail: &Jail) -> Config {
        Config::load(Some(&jail.directory().join("tagdrive.toml"))).expect("load")
    }

    #[test]
    fn defaults_and_file() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            let c = load_in(jail);
            c.validate_for_serve().unwrap();
            assert_eq!(c.auth.admin_session_hours, 12);
            assert_eq!(c.auth.pat_default_days, 90);
            assert_eq!(c.auth.max_offline_days, 30);
            assert_eq!(c.upload.max_active_sessions, 8);
            assert_eq!(c.upload.session_ttl_hours, 24);
            assert_eq!(c.upload.finished_retention_hours, 168);
            assert_eq!(c.gc.interval_secs, 600);
            assert_eq!(c.gc.grace_secs, 3600);
            assert_eq!(c.download.manifest_page_rows, 1000);
            assert_eq!(c.trash.retention_days, 30);
            assert_eq!(c.quota.max_nodes, 1_000_000);
            assert_eq!(c.limits.max_depth, 256);
            assert_eq!(c.limits.body_read_timeout_secs, 30);
            assert_eq!(c.limits.body_idle_timeout_secs, 60);
            assert_eq!(c.limits.json_permit_wait_secs, 30);
            assert_eq!(c.gc.orphan_scan_dirs, 512);
            assert!(c.oidc.use_userinfo);
            assert!(c.secure_cookies());
            Ok(())
        });
    }

    #[test]
    fn env_overrides_file_with_double_underscore_nesting() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            jail.set_env("TAGDRIVE_SERVER__BIND", "0.0.0.0:9000");
            jail.set_env("TAGDRIVE_GC__GRACE_SECS", "1");
            jail.set_env("TAGDRIVE_OIDC__CLIENT_SECRET", "from-env");
            jail.set_env("TAGDRIVE_OIDC__SCOPES", "[openid, email, groups]");
            jail.set_env("TAGDRIVE_LOG__FORMAT", "json");
            // Not configuration (no `__`): must not trip deny_unknown_fields.
            jail.set_env("TAGDRIVE_CONFIG", "/etc/tagdrive.toml");
            jail.set_env("TAGDRIVE_REQUIRE_WEB", "1");
            let c = load_in(jail);
            assert_eq!(c.server.bind, "0.0.0.0:9000".parse().unwrap());
            assert_eq!(c.gc.grace_secs, 1);
            assert_eq!(c.oidc.client_secret.expose(), "from-env");
            assert_eq!(c.oidc.scopes, ["openid", "email", "groups"]);
            assert_eq!(c.log.format, LogFormat::Json);
            Ok(())
        });
    }

    #[test]
    fn env_only_config() {
        Jail::expect_with(|jail| {
            jail.set_env("TAGDRIVE_SERVER__PUBLIC_URL", "https://d.example");
            jail.set_env("TAGDRIVE_STORAGE__DATA_DIR", "/data");
            let c = Config::load(None).unwrap();
            c.validate().unwrap();
            assert_eq!(c.storage.data_dir, PathBuf::from("/data"));
            assert!(c.validate_for_serve().is_err());
            Ok(())
        });
    }

    #[test]
    fn http_public_url_requires_allow_insecure() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            jail.set_env("TAGDRIVE_SERVER__PUBLIC_URL", "http://localhost:8080");
            let c = load_in(jail);
            let err = c.validate().unwrap_err().to_string();
            assert!(err.contains("allow_insecure_http"), "{err}");

            jail.set_env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true");
            let c = load_in(jail);
            c.validate().unwrap();
            assert!(!c.secure_cookies());
            Ok(())
        });
    }

    #[test]
    fn invalid_values_are_reported() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            jail.set_env("TAGDRIVE_UPLOAD__MAX_ACTIVE_SESSIONS", "0");
            jail.set_env("TAGDRIVE_OIDC__ISSUER", "http://idp.local");
            let err = load_in(jail).validate_for_serve().unwrap_err().to_string();
            assert!(
                err.contains("upload.max_active_sessions must be > 0"),
                "{err}"
            );
            assert!(err.contains("oidc.issuer must be https://"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn http_issuer_requires_insecure_mode_and_http_public_url() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            jail.set_env("TAGDRIVE_OIDC__ISSUER", "http://idp.local");
            jail.set_env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true");
            // https public URL: http issuer still rejected.
            let err = load_in(jail).validate_for_serve().unwrap_err().to_string();
            assert!(err.contains("oidc.issuer must be https://"), "{err}");

            jail.set_env("TAGDRIVE_SERVER__PUBLIC_URL", "http://localhost:8080");
            let c = load_in(jail);
            c.validate_for_serve().unwrap();
            assert!(c.insecure_idp_allowed());
            Ok(())
        });
    }

    #[test]
    fn max_pending_logins_default_and_positive() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            let c = load_in(jail);
            assert_eq!(c.auth.max_pending_logins, MAX_PENDING_LOGINS);
            assert!(!c.oidc.allow_cross_origin_endpoints);
            jail.set_env("TAGDRIVE_AUTH__MAX_PENDING_LOGINS", "0");
            let err = load_in(jail).validate().unwrap_err().to_string();
            assert!(err.contains("auth.max_pending_logins must be > 0"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn unknown_keys_rejected() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", "[server]\nbindd = \"x\"\n")?;
            assert!(Config::load(Some(&jail.directory().join("tagdrive.toml"))).is_err());
            Ok(())
        });
    }

    #[test]
    fn secrets_are_redacted_in_debug() {
        Jail::expect_with(|jail| {
            jail.create_file("tagdrive.toml", MINIMAL)?;
            let dbg = format!("{:?}", load_in(jail));
            assert!(!dbg.contains("s3cret-value"), "{dbg}");
            assert!(dbg.contains("[redacted]"));
            Ok(())
        });
    }
}
