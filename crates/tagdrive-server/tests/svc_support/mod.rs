//! Shared fixtures for service-level tests (`svc_*.rs`): temp DB, mock clock, users, files.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use tagdrive_core::api::{ChangeEvent, ChangeKind, CreateFolder, NodeSnapshot, OnConflict};
use tagdrive_core::{MockClock, NodeId, UserId};
use tagdrive_db::nodes::{Node, KIND_FILE};
use tagdrive_db::revisions::{NewBlock, Revision};
use tagdrive_db::users::UpsertUser;
use tagdrive_db::Db;
use tagdrive_server::service::changes::encode_cursor;
use tagdrive_server::service::{Caller, ChangeNotifier, DriveService, ServiceConfig};

pub const T0: i64 = 1_700_000_000_000;
pub const DAY: i64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
pub struct RecordingNotifier(pub Mutex<Vec<String>>);

impl ChangeNotifier for RecordingNotifier {
    fn notify_user(&self, user_id: &str) {
        self.0.lock().unwrap().push(user_id.to_owned());
    }
}

pub struct Env {
    pub svc: DriveService,
    pub db: Db,
    pub clock: MockClock,
    pub notified: Arc<RecordingNotifier>,
    _dir: tempfile::TempDir,
}

pub async fn env() -> Env {
    env_with(ServiceConfig::default()).await
}

/// [`env`] with a custom service configuration (limits, purge batch size).
pub async fn env_with(config: ServiceConfig) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("meta.db")).await.unwrap();
    let clock = MockClock::new(T0);
    let notified = Arc::new(RecordingNotifier::default());
    let svc = DriveService::new(db.clone(), Arc::new(clock.clone()), config)
        .with_notifier(notified.clone());
    Env {
        svc,
        db,
        clock,
        notified,
        _dir: dir,
    }
}

pub struct TestUser {
    pub id: UserId,
    pub caller: Caller,
    pub root: NodeSnapshot,
}

impl Env {
    /// Create a user (JIT-style row) and its root folder.
    pub async fn user(&self, subject: &str) -> TestUser {
        let id = UserId::new();
        let mut tx = self.db.begin_write().await.unwrap();
        tagdrive_db::users::upsert_oidc(
            &mut tx,
            &UpsertUser {
                id: &id.to_string(),
                issuer: "https://idp",
                subject,
                email: None,
                display_name: None,
                is_admin: false,
                quota_bytes: 1 << 30,
                now: T0,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let root = self.svc.ensure_root(id).await.unwrap();
        TestUser {
            id,
            caller: Caller::new(id).with_origin(format!("client-{subject}")),
            root,
        }
    }

    pub async fn folder(&self, u: &TestUser, parent: NodeId, name: &str) -> NodeSnapshot {
        self.svc
            .create_folder(
                &u.caller,
                &CreateFolder {
                    parent_id: parent,
                    name: name.into(),
                    on_conflict: OnConflict::Reject,
                },
                None,
            )
            .await
            .unwrap()
    }

    /// Insert a committed file directly via the repository layer (the commit path is M4a): node,
    /// one revision with one block `hash_byte`*32 of `size` bytes, usage += size.
    pub async fn file(
        &self,
        u: &TestUser,
        parent: NodeId,
        name: &str,
        size: i64,
        hash_byte: u8,
    ) -> NodeId {
        let id = NodeId::new();
        let rev = tagdrive_core::RevisionId::new().to_string();
        let owner = u.id.to_string();
        let now = self.clock_now();
        let hash = vec![hash_byte; 32];
        let mut tx = self.db.begin_write().await.unwrap();
        tagdrive_db::nodes::insert(
            &mut tx,
            &Node {
                id: id.to_string(),
                owner_id: owner.clone(),
                parent_id: Some(parent.to_string()),
                kind: KIND_FILE.into(),
                name: name.into(),
                name_key: tagdrive_core::name::name_key(name),
                current_revision_id: None,
                size: 0,
                version: 1,
                created_at: now,
                updated_at: now,
                trashed_at: None,
                trash_root_id: None,
                original_parent_id: None,
            },
        )
        .await
        .unwrap();
        tagdrive_db::revisions::insert(
            &mut tx,
            &Revision {
                id: rev.clone(),
                node_id: id.to_string(),
                owner_id: owner.clone(),
                base_revision_id: None,
                size,
                block_count: 1,
                chunker: "fastcdc".into(),
                client_mtime: None,
                origin: None,
                created_at: now,
                superseded_at: None,
            },
        )
        .await
        .unwrap();
        tagdrive_db::blocks::insert_or_ignore(&mut tx, &hash, size, now)
            .await
            .unwrap();
        tagdrive_db::revisions::insert_blocks(
            &mut tx,
            &rev,
            &owner,
            &[NewBlock {
                hash: &hash,
                offset: 0,
                size,
            }],
        )
        .await
        .unwrap();
        tagdrive_db::nodes::set_current_revision(&mut tx, &id.to_string(), None, &rev, size, now)
            .await
            .unwrap();
        tagdrive_db::users::adjust_used(&mut tx, &owner, size)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }

    pub fn clock_now(&self) -> i64 {
        use tagdrive_core::Clock;
        self.clock.now_ms()
    }

    /// All events of the user from the beginning.
    pub async fn feed(&self, u: &TestUser) -> Vec<ChangeEvent> {
        let mut out = Vec::new();
        let mut cursor = encode_cursor(0);
        loop {
            let page = self.svc.list_changes(u.id, &cursor, 1000).await.unwrap();
            out.extend(page.events);
            cursor = page.cursor;
            if !page.has_more {
                return out;
            }
        }
    }

    /// Events after `cursor` (kinds + node names) for compact assertions.
    pub async fn kinds_since(&self, u: &TestUser, cursor: &str) -> Vec<(ChangeKind, String)> {
        let page = self.svc.list_changes(u.id, cursor, 1000).await.unwrap();
        page.events
            .into_iter()
            .map(|e| {
                let name = e
                    .node
                    .map(|n| n.name)
                    .or(e.label.map(|l| l.name))
                    .unwrap_or_default();
                (e.kind, name)
            })
            .collect()
    }

    pub async fn used(&self, u: &TestUser) -> i64 {
        let mut c = self.db.read().await.unwrap();
        tagdrive_db::users::get(&mut c, &u.id.to_string())
            .await
            .unwrap()
            .unwrap()
            .used_bytes
    }

    pub async fn children_names(&self, u: &TestUser, id: NodeId) -> Vec<String> {
        self.svc
            .children(u.id, id, None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|n| n.name)
            .collect()
    }
}

/// Assert `r` is the given service error variant by code.
#[track_caller]
pub fn assert_code<T: std::fmt::Debug>(
    r: Result<T, tagdrive_server::service::ServiceError>,
    code: &str,
) {
    match r {
        Ok(v) => panic!("expected error {code}, got Ok({v:?})"),
        Err(e) => assert_eq!(e.code(), code, "unexpected error: {e:?}"),
    }
}
