//! Shared application state handed to every handler.
//!
//! Later milestones add fields here (DB pool, block store, hash locks, permits, OIDC client, clock).

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{watch, Notify};

use crate::config::Config;

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    notify: NotifyRegistry,
    shutdown: watch::Receiver<bool>,
}

impl AppState {
    pub fn new(config: Config, shutdown: watch::Receiver<bool>) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                notify: NotifyRegistry::default(),
                shutdown,
            }),
        }
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Per-user change notifications (change-feed long-poll wake-ups).
    pub fn notify(&self) -> &NotifyRegistry {
        &self.inner.notify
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
