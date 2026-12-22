//! Shared application state handed to every handler.
//!
//! Later milestones add fields here (block store, hash locks, permits).

use std::sync::Arc;

use dashmap::DashMap;
use tagdrive_core::Clock;
use tagdrive_db::Db;
use tokio::sync::{watch, Notify};

use crate::auth::oidc::Oidc;
use crate::config::Config;
use crate::service::{ChangeNotifier, DriveService, ServiceConfig};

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
    shutdown: watch::Receiver<bool>,
}

impl AppState {
    /// Builds the state. No network IO: OIDC discovery runs separately ([`Oidc::discover_with_retry`]).
    pub fn new(
        config: Config,
        db: Db,
        clock: Arc<dyn Clock>,
        shutdown: watch::Receiver<bool>,
    ) -> anyhow::Result<Self> {
        let oidc = Oidc::new(&config)?;
        let notify = Arc::new(NotifyRegistry::default());
        let drive = DriveService::new(
            db.clone(),
            Arc::clone(&clock),
            ServiceConfig::from_config(&config),
        )
        .with_notifier(Arc::clone(&notify) as Arc<dyn ChangeNotifier>);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                db,
                clock,
                oidc,
                notify,
                drive,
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
