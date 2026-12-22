//! Shared application state handed to every handler: config, database, clock, OIDC, drive and storage services,
//! request-body permits and the change-notification registry.

use std::sync::Arc;

use dashmap::DashMap;
use tagdrive_core::Clock;
use tagdrive_db::Db;
use tokio::sync::{watch, Notify};

use crate::auth::oidc::Oidc;
use crate::config::Config;
use crate::hooks::CommitHooks;
use crate::limits::Limits;
use crate::service::{ChangeNotifier, DriveService, ServiceConfig, StorageService};

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    db: Db,
    clock: Arc<dyn Clock>,
    oidc: Oidc,
    notify: Arc<NotifyRegistry>,
    drive: DriveService,
    storage: StorageService,
    limits: Limits,
    shutdown: watch::Receiver<bool>,
}

impl AppState {
    /// Builds the state and opens the block store under the data dir (clearing `blocks/.tmp`). The caller holds the
    /// data-dir lock. No network IO: OIDC discovery runs separately ([`Oidc::discover_with_retry`]).
    pub async fn new(
        config: Config,
        db: Db,
        clock: Arc<dyn Clock>,
        shutdown: watch::Receiver<bool>,
        hooks: CommitHooks,
    ) -> anyhow::Result<Self> {
        let oidc = Oidc::new(&config)?;
        let notify = Arc::new(NotifyRegistry::default());
        let drive = DriveService::new(
            db.clone(),
            Arc::clone(&clock),
            ServiceConfig::from_config(&config),
        )
        .with_notifier(Arc::clone(&notify) as Arc<dyn ChangeNotifier>);
        let storage = StorageService::open(
            &config,
            db.clone(),
            Arc::clone(&clock),
            drive.clone(),
            hooks,
        )
        .await
        .map_err(|e| anyhow::anyhow!("open block store: {e}"))?;
        let limits = Limits::new(&config.limits);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                db,
                clock,
                oidc,
                notify,
                drive,
                storage,
                limits,
                shutdown,
            }),
        })
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    /// Injectable wall clock (unix ms).
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// OIDC relying party (discovery state, token validation).
    pub fn oidc(&self) -> &Oidc {
        &self.inner.oidc
    }

    /// Drive service layer (nodes, labels, trash, change feed).
    pub fn drive(&self) -> &DriveService {
        &self.inner.drive
    }

    /// Block store, commits, upload sessions, downloads, GC.
    pub fn storage(&self) -> &StorageService {
        &self.inner.storage
    }

    /// Request-body permits.
    pub fn limits(&self) -> &Limits {
        &self.inner.limits
    }

    /// Per-user change notifications (change-feed long-poll wake-ups).
    pub fn notify(&self) -> &NotifyRegistry {
        &self.inner.notify
    }

    /// Shared handle to the registry (e.g. as the service layer's `Arc<dyn ChangeNotifier>`).
    pub fn notify_arc(&self) -> Arc<NotifyRegistry> {
        Arc::clone(&self.inner.notify)
    }

    /// Flips to `true` when graceful shutdown starts; long-running handlers (long-poll) should return early.
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.inner.shutdown.clone()
    }
}

/// Map `user id → Notify`. Waiters call [`NotifyRegistry::subscribe`] and create/enable their `Notified` future
/// *before* querying, writers call [`NotifyRegistry::notify_user`] after commit (no lost wake-ups).
#[derive(Default)]
pub struct NotifyRegistry {
    map: DashMap<String, Arc<Notify>>,
}

impl NotifyRegistry {
    pub fn subscribe(&self, user_id: &str) -> Arc<Notify> {
        Arc::clone(
            self.map
                .entry(user_id.to_owned())
                .or_insert_with(|| Arc::new(Notify::new()))
                .value(),
        )
    }

    /// Wakes all current waiters of `user_id` (no-op if nobody is waiting).
    pub fn notify_user(&self, user_id: &str) {
        if let Some(n) = self.map.get(user_id) {
            n.notify_waiters();
        }
    }

    /// Drops entries nobody holds any more (call periodically).
    pub fn prune(&self) {
        self.map.retain(|_, n| Arc::strong_count(n) > 1);
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn notify_wakes_subscribed_waiter_and_prunes() {
        let reg = NotifyRegistry::default();
        let n = reg.subscribe("u1");
        {
            let notified = n.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            reg.notify_user("u1");
            tokio::time::timeout(Duration::from_secs(1), notified)
                .await
                .unwrap();
        }
        reg.notify_user("nobody");
        assert_eq!(reg.len(), 1);
        drop(n);
        reg.prune();
        assert!(reg.is_empty());
    }
}
