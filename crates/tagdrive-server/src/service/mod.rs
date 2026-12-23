//! Drive service layer (plan §3.2, M2): every domain invariant lives here; HTTP handlers stay thin.
//!
//! [`DriveService`] operates on behalf of an authenticated user ([`Caller`]). Every mutation runs
//! in one `BEGIN IMMEDIATE` transaction that also appends its change events (and, for idempotent
//! routes, the stored response). After commit the affected users are woken through the
//! [`ChangeNotifier`] (the HTTP layer passes the `AppState` notify registry).
//!
//! Resources of other users are indistinguishable from missing ones ([`authz`], `not_found`).

pub mod archive;
pub mod authz;
pub mod changes;
pub mod commit;
pub mod download;
pub mod drive;
pub mod error;
pub mod gc;
pub mod idempotency;
pub mod ingest;
pub mod labels;
pub mod metrics;
pub mod quota;
pub mod search;
pub mod storage;
pub mod trash;
pub mod uploads;

use std::str::FromStr;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::Serialize;
use tagdrive_core::api::{NodeKind, NodeSnapshot};
use tagdrive_core::{Clock, UserId};
use tagdrive_db::nodes::Node;
use tagdrive_db::{Db, SqliteConnection, WriteTx};

use crate::config::Config;
use crate::state::NotifyRegistry;

pub use error::{ServiceError, ServiceResult};
pub use idempotency::{with_idempotency, IdempotencyKey, Idempotent};
pub use storage::StorageService;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Maximum page size of every listing.
pub const MAX_PAGE: u32 = 1000;

/// Retention knobs and tree limits of the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceConfig {
    /// Trash roots older than this are purged by [`DriveService::purge_expired`] (default 30 d).
    pub trash_retention_ms: i64,
    /// Change events older than this are pruned; older cursors get `cursor_expired` (90 d).
    pub change_retention_ms: i64,
    /// Stored idempotent responses older than this are pruned (24 h).
    pub idempotency_retention_ms: i64,
    /// Nodes per user (`quota.max_nodes`).
    pub max_nodes: i64,
    /// Maximum node depth below the root (`limits.max_depth`).
    pub max_depth: i64,
    /// Nodes deleted per purge transaction (trash purge/empty/retention run in bounded batches).
    pub purge_batch: usize,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            trash_retention_ms: 30 * DAY_MS,
            change_retention_ms: 90 * DAY_MS,
            idempotency_retention_ms: DAY_MS,
            max_nodes: 1_000_000,
            max_depth: 256,
            purge_batch: 500,
        }
    }
}

impl ServiceConfig {
    pub fn from_config(config: &Config) -> Self {
        let days = i64::try_from(config.trash.retention_days).unwrap_or(i64::MAX / DAY_MS);
        Self {
            trash_retention_ms: days.saturating_mul(DAY_MS),
            max_nodes: i64::try_from(config.quota.max_nodes).unwrap_or(i64::MAX),
            max_depth: i64::from(config.limits.max_depth),
            ..Self::default()
        }
    }
}

/// Receives the ids of users whose change feed advanced, after the commit.
pub trait ChangeNotifier: Send + Sync {
    fn notify_user(&self, user_id: &str);
}

impl ChangeNotifier for NotifyRegistry {
    fn notify_user(&self, user_id: &str) {
        NotifyRegistry::notify_user(self, user_id);
    }
}

/// The authenticated principal of a request plus its client id (`X-TagDrive-Client-Id`), which is
/// recorded as `origin` on every change event the request causes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub user: UserId,
    pub origin: Option<String>,
}

impl Caller {
    pub fn new(user: UserId) -> Self {
        Self { user, origin: None }
    }

    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    pub(crate) fn user_id(&self) -> String {
        self.user.to_string()
    }

    pub(crate) fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }
}

/// One page of a keyset-paged listing; `next` is an opaque cursor (None = last page).
pub use tagdrive_core::api::Page;

/// The drive service. Cheap to clone.
#[derive(Clone)]
pub struct DriveService {
    db: Db,
    clock: Arc<dyn Clock>,
    config: ServiceConfig,
    notifier: Option<Arc<dyn ChangeNotifier>>,
}

impl DriveService {
    pub fn new(db: Db, clock: Arc<dyn Clock>, config: ServiceConfig) -> Self {
        Self {
            db,
            clock,
            config,
            notifier: None,
        }
    }

    /// Wake change-feed waiters through `notifier` after each committed mutation.
    pub fn with_notifier(mut self, notifier: Arc<dyn ChangeNotifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    pub(crate) fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Commit `tx`, then notify `user_id`.
    pub(crate) async fn commit(&self, tx: WriteTx, user_id: &str) -> ServiceResult<()> {
        tx.commit().await?;
        self.notify(user_id);
        Ok(())
    }

    pub(crate) fn notify(&self, user_id: &str) {
        if let Some(n) = &self.notifier {
            n.notify_user(user_id);
        }
    }
}

impl std::fmt::Debug for DriveService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriveService")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Parse an id stored in the database (corruption → internal error).
pub(crate) fn parse_id<T: FromStr>(s: &str) -> ServiceResult<T> {
    s.parse()
        .map_err(|_| ServiceError::Internal(format!("malformed id in database: {s:?}")))
}

pub(crate) fn opt_id<T: FromStr>(s: Option<&str>) -> ServiceResult<Option<T>> {
    s.map(parse_id).transpose()
}

/// Full snapshot of `n` including its label ids.
pub(crate) async fn node_snapshot(
    conn: &mut SqliteConnection,
    n: &Node,
) -> ServiceResult<NodeSnapshot> {
    let labels = tagdrive_db::labels::for_node(conn, &n.id).await?;
    Ok(NodeSnapshot {
        id: parse_id(&n.id)?,
        parent_id: opt_id(n.parent_id.as_deref())?,
        kind: NodeKind::parse(&n.kind)
            .ok_or_else(|| ServiceError::Internal(format!("bad node kind {:?}", n.kind)))?,
        name: n.name.clone(),
        size: u64::try_from(n.size).unwrap_or(0),
        current_revision_id: opt_id(n.current_revision_id.as_deref())?,
        version: n.version,
        created_at: n.created_at,
        updated_at: n.updated_at,
        trashed_at: n.trashed_at,
        trash_root_id: opt_id(n.trash_root_id.as_deref())?,
        original_parent_id: opt_id(n.original_parent_id.as_deref())?,
        labels: labels
            .iter()
            .map(|l| parse_id(&l.id))
            .collect::<ServiceResult<_>>()?,
    })
}

pub(crate) async fn node_snapshots(
    conn: &mut SqliteConnection,
    nodes: &[Node],
) -> ServiceResult<Vec<NodeSnapshot>> {
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        out.push(node_snapshot(&mut *conn, n).await?);
    }
    Ok(out)
}

/// Clamp a requested page size to `1..=MAX_PAGE`.
pub(crate) fn clamp_limit(limit: u32) -> i64 {
    i64::from(limit.clamp(1, MAX_PAGE))
}

/// Encode an opaque paging token (base64url of JSON).
pub(crate) fn encode_token<T: Serialize>(v: &T) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).expect("token serialization cannot fail"))
}

/// Decode a token from [`encode_token`]; garbage → `invalid_cursor`.
pub(crate) fn decode_token<T: DeserializeOwned>(s: &str) -> ServiceResult<T> {
    let bytes = URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| ServiceError::InvalidCursor)?;
    serde_json::from_slice(&bytes).map_err(|_| ServiceError::InvalidCursor)
}

/// Take `limit + 1` fetched rows, returning the page rows and whether more exist.
pub(crate) fn split_page<T>(mut rows: Vec<T>, limit: i64) -> (Vec<T>, bool) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = rows.len() > limit;
    rows.truncate(limit);
    (rows, more)
}
