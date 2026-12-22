//! Fault/pause injection points (`CommitHooks`, plan M4a).
//!
//! Hook points are compiled into every build but are inert unless a registry is installed, which only the
//! `tagdrive-test-server` binary does (feature `test-hooks`, see [`crate::test_hooks`]). Without the feature,
//! [`CommitHooks::hit`] is an empty function.

use crate::service::ServiceResult;

/// Named injection points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPoint {
    /// Block PUT: body staged and verified, before `HashLocks` + promote (crash ⇒ block must not be present).
    PutAfterStage,
    /// Block PUT: block promoted under `HashLocks`, before the lease tx (the detached finishing task must complete
    /// even if the client disconnects here).
    PutAfterPromote,
    /// Commit tx: after the new revision and its manifest rows were inserted (fault ⇒ full rollback).
    CommitAfterRevisionInsert,
    /// Upload completion: all blocks ingested, before the commit tx.
    CompletionBeforeCommit,
    /// Upload completion: commit tx done, before staging-file/lease cleanup.
    CompletionAfterCommit,
    /// Change-feed long-poll: the query found no events, before awaiting the (already enabled) notification.
    ChangesBeforeWait,
    /// Upload `PATCH`: session lock held and offset validated, before the body is read.
    PatchLocked,
}

impl HookPoint {
    pub const ALL: [Self; 7] = [
        Self::PutAfterStage,
        Self::PutAfterPromote,
        Self::CommitAfterRevisionInsert,
        Self::CompletionBeforeCommit,
        Self::CompletionAfterCommit,
        Self::ChangesBeforeWait,
        Self::PatchLocked,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PutAfterStage => "put_after_stage",
            Self::PutAfterPromote => "put_after_promote",
            Self::CommitAfterRevisionInsert => "commit_after_revision_insert",
            Self::CompletionBeforeCommit => "completion_before_commit",
            Self::CompletionAfterCommit => "completion_after_commit",
            Self::ChangesBeforeWait => "changes_before_wait",
            Self::PatchLocked => "patch_locked",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// Handle to the (optional) hook registry. Cheap to clone; `Default` is inert.
#[derive(Clone, Default)]
pub struct CommitHooks {
    #[cfg(feature = "test-hooks")]
    registry: Option<std::sync::Arc<crate::test_hooks::Registry>>,
}

impl CommitHooks {
    /// Hooks backed by `registry` (test server only).
    #[cfg(feature = "test-hooks")]
    pub fn with_registry(registry: std::sync::Arc<crate::test_hooks::Registry>) -> Self {
        Self {
            registry: Some(registry),
        }
    }

    /// Passes through unless a test registry injects a pause, a fault (`Err`) or a panic at `point`.
    #[cfg_attr(not(feature = "test-hooks"), allow(clippy::unused_async))]
    pub async fn hit(&self, point: HookPoint) -> ServiceResult<()> {
        #[cfg(feature = "test-hooks")]
        if let Some(r) = &self.registry {
            return r.hit(point).await;
        }
        let _ = point;
        Ok(())
    }
}

impl std::fmt::Debug for CommitHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitHooks").finish_non_exhaustive()
    }
}
