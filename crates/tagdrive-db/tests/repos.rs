//! Repository tests against a real on-disk SQLite database (temp dir).

use tagdrive_db::changes::{self, NewChange};
use tagdrive_db::idempotency::{self, IdempotencyRecord};
use tagdrive_db::labels::{self, Label, ViewMode};
use tagdrive_db::leases::{self, DirectLease};
use tagdrive_db::nodes::{self, Node, KIND_FILE, KIND_FOLDER};
use tagdrive_db::revisions::{self, NewBlock, Revision};
use tagdrive_db::uploads::{self, status, UploadSession};
use tagdrive_db::users::{self, UpsertUser};
use tagdrive_db::{
    blocks, gc, is_foreign_key_violation, is_unique_violation, meta, oidc, sessions, tokens, Db,
    SqliteConnection,
};

struct TestDb {
    db: Db,
    _dir: tempfile::TempDir,
}

async fn open() -> TestDb {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("meta.db")).await.unwrap();
    TestDb { db, _dir: dir }
}

fn h(b: u8) -> Vec<u8> {
    vec![b; 32]
}

async fn mk_user(c: &mut SqliteConnection, id: &str, quota: i64) -> users::User {
    users::upsert_oidc(
        c,
        &UpsertUser {
            id,
            issuer: "https://idp",
            subject: id,
            email: None,
            display_name: None,
            is_admin: false,
            quota_bytes: quota,
            now: 1,
        },
    )
    .await
    .unwrap()
}

fn node(id: &str, owner: &str, parent: Option<&str>, kind: &str, name: &str) -> Node {
    Node {
        id: id.into(),
        owner_id: owner.into(),
        parent_id: parent.map(Into::into),
        kind: kind.into(),
        name: name.into(),
        name_key: name.to_lowercase(),
        current_revision_id: None,
        size: 0,
        version: 1,
        created_at: 1,
        updated_at: 1,
        trashed_at: None,
        trash_root_id: None,
        original_parent_id: None,
    }
}

async fn mk_node(c: &mut SqliteConnection, id: &str, parent: Option<&str>, kind: &str, name: &str) {
    nodes::insert(c, &node(id, "u1", parent, kind, name))
        .await
        .unwrap();
}

/// u1 with root "r".
async fn setup(t: &TestDb) {
    let mut tx = t.db.begin_write().await.unwrap();
    mk_user(&mut tx, "u1", 1000).await;
    mk_node(&mut tx, "r", None, KIND_FOLDER, "").await;
    tx.commit().await.unwrap();
}

fn revision(id: &str, node_id: &str, size: i64, blocks: i64) -> Revision {
    Revision {
        id: id.into(),
        node_id: node_id.into(),
        owner_id: "u1".into(),
        base_revision_id: None,
        size,
        block_count: blocks,
        chunker: "fastcdc-2020-v1".into(),
        client_mtime: None,
        origin: None,
        created_at: 1,
        superseded_at: None,
    }
}

#[tokio::test]
async fn migrations_apply_and_pragmas_set() {
    let t = open().await;
    for pool in [&t.db.writer, &t.db.readers] {
        let mut c = pool.acquire().await.unwrap();
        let q = |p: &'static str| sqlx::query_scalar::<_, String>(p);
        assert_eq!(
            q("SELECT CAST(journal_mode AS TEXT) FROM pragma_journal_mode")
                .fetch_one(&mut *c)
                .await
                .unwrap(),
            "wal"
        );
        let n = |p: &'static str| sqlx::query_scalar::<_, i64>(p);
        assert_eq!(n("PRAGMA synchronous").fetch_one(&mut *c).await.unwrap(), 2); // FULL
        assert_eq!(
            n("PRAGMA foreign_keys").fetch_one(&mut *c).await.unwrap(),
            1
        );
        assert_eq!(
            n("PRAGMA busy_timeout").fetch_one(&mut *c).await.unwrap(),
            5000
        );
        assert_eq!(
            n("PRAGMA cache_size").fetch_one(&mut *c).await.unwrap(),
            -2048
        );
        assert_eq!(n("PRAGMA mmap_size").fetch_one(&mut *c).await.unwrap(), 0);
        assert_eq!(n("PRAGMA temp_store").fetch_one(&mut *c).await.unwrap(), 1);
        // FILE
    }
    let mut r = t.db.read().await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\'
         AND name NOT LIKE 'sqlite%' ORDER BY name",
    )
    .fetch_all(&mut *r)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "api_tokens",
            "block_leases",
            "blocks",
            "changes",
            "gc_candidates",
            "idempotency_keys",
            "labels",
            "node_labels",
            "nodes",
            "oidc_logins",
            "revision_blocks",
            "revisions",
            "schema_meta",
            "sessions",
            "upload_sessions",
            "users"
        ]
    );
    // Readers are query_only.
    assert!(sqlx::query("INSERT INTO schema_meta VALUES ('x','y')")
        .execute(&mut *r)
        .await
        .is_err());
}

#[tokio::test]
async fn reopen_is_idempotent_and_meta_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    {
        let db = Db::open(&path).await.unwrap();
        let mut tx = db.begin_write().await.unwrap();
        assert!(
            meta::set_if_absent(&mut tx, meta::CHUNKER, "fastcdc-2020-v1")
                .await
                .unwrap()
        );
        assert!(!meta::set_if_absent(&mut tx, meta::CHUNKER, "other")
            .await
            .unwrap());
        meta::set(&mut tx, meta::NAME_KEY_VERSION, "16.0.0")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.close().await;
    }
    let db = Db::open(&path).await.unwrap();
    let mut c = db.read().await.unwrap();
    assert_eq!(
        meta::get(&mut c, meta::CHUNKER).await.unwrap().as_deref(),
        Some("fastcdc-2020-v1")
    );
    assert_eq!(
        meta::get(&mut c, meta::NAME_KEY_VERSION)
            .await
            .unwrap()
            .as_deref(),
        Some("16.0.0")
    );
    assert_eq!(meta::get(&mut c, "nope").await.unwrap(), None);
}

#[tokio::test]
async fn user_upsert_by_issuer_subject() {
    let t = open().await;
    let mut tx = t.db.begin_write().await.unwrap();
    let a = mk_user(&mut tx, "u1", 1000).await;
    assert_eq!(a.last_login_at, Some(1));
    let b = users::upsert_oidc(
        &mut tx,
        &UpsertUser {
            id: "ignored",
            issuer: "https://idp",
            subject: "u1",
            email: Some("a@b"),
            display_name: Some("A"),
            is_admin: true,
            quota_bytes: 5,
            now: 9,
        },
    )
    .await
    .unwrap();
    assert_eq!(b.id, "u1");
    assert_eq!(b.quota_bytes, 1000, "quota is kept on re-login");
    assert!(b.is_admin);
    assert_eq!(b.email.as_deref(), Some("a@b"));
    assert_eq!(b.last_login_at, Some(9));
    assert_eq!(b.created_at, 1);
    let got = users::get_by_subject(&mut tx, "https://idp", "u1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, b);
    assert!(users::set_quota(&mut tx, "u1", 10).await.unwrap());
    assert!(users::set_disabled(&mut tx, "u1", true).await.unwrap());
    let u = users::get(&mut tx, "u1").await.unwrap().unwrap();
    assert!(u.disabled);
    assert_eq!(u.quota_bytes, 10);
    assert_eq!(users::list(&mut tx, None, 10).await.unwrap().len(), 1);
    assert_eq!(users::list(&mut tx, Some("u1"), 10).await.unwrap().len(), 0);
}

#[tokio::test]
async fn sibling_name_key_unique_among_live_nodes_and_trash_frees_name() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    mk_node(&mut tx, "a", Some("r"), KIND_FILE, "Doc").await;
    let err = nodes::insert(&mut tx, &node("b", "u1", Some("r"), KIND_FILE, "DOC"))
        .await
        .unwrap_err();
    assert!(is_unique_violation(&err));
    // A second root for the same owner is rejected too.
    let err = nodes::insert(&mut tx, &node("r2", "u1", None, KIND_FOLDER, ""))
        .await
        .unwrap_err();
    assert!(is_unique_violation(&err));

    assert_eq!(
        nodes::find_live_child(&mut tx, "r", "doc")
            .await
            .unwrap()
            .unwrap()
            .id,
        "a"
    );
    let trashed = nodes::trash_subtree(&mut tx, "a", 50).await.unwrap();
    assert_eq!(trashed.len(), 1);
    assert_eq!(trashed[0].trash_root_id.as_deref(), Some("a"));
    assert_eq!(trashed[0].original_parent_id.as_deref(), Some("r"));
    assert!(nodes::find_live_child(&mut tx, "r", "doc")
        .await
        .unwrap()
        .is_none());
    nodes::insert(&mut tx, &node("b", "u1", Some("r"), KIND_FILE, "DOC"))
        .await
        .unwrap();
    // Restoring under a taken name violates the index; the service auto-suffixes.
    let err = nodes::restore(&mut tx, "a", "r", "Doc", "doc", 60)
        .await
        .unwrap_err();
    assert!(is_unique_violation(&err));
    let restored = nodes::restore(&mut tx, "a", "r", "Doc (1)", "doc (1)", 60)
        .await
        .unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].trashed_at, None);
    assert_eq!(restored[0].name, "Doc (1)");
}

#[tokio::test]
async fn parent_fk_restrict_prevents_deleting_non_empty_folder() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    mk_node(&mut tx, "f", Some("r"), KIND_FOLDER, "f").await;
    mk_node(&mut tx, "x", Some("f"), KIND_FILE, "x").await;
    let err = nodes::delete(&mut tx, "f").await.unwrap_err();
    assert!(is_foreign_key_violation(&err), "{err:?}");
    assert!(nodes::delete(&mut tx, "x").await.unwrap());
    assert!(nodes::delete(&mut tx, "f").await.unwrap());
}

#[tokio::test]
async fn trash_restore_and_bottom_up_purge_with_nested_trash_root() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    // r/A/B/C/file1, r/A/f2, label on file1, revision on file1.
    mk_node(&mut tx, "A", Some("r"), KIND_FOLDER, "A").await;
    mk_node(&mut tx, "B", Some("A"), KIND_FOLDER, "B").await;
    mk_node(&mut tx, "C", Some("B"), KIND_FOLDER, "C").await;
    mk_node(&mut tx, "file1", Some("C"), KIND_FILE, "file1").await;
    mk_node(&mut tx, "f2", Some("A"), KIND_FILE, "f2").await;
    revisions::insert(&mut tx, &revision("rev1", "file1", 10, 1))
        .await
        .unwrap();
    revisions::insert_blocks(
        &mut tx,
        "rev1",
        "u1",
        &[NewBlock {
            hash: &h(1),
            offset: 0,
            size: 10,
        }],
    )
    .await
    .unwrap();
    labels::insert(
        &mut tx,
        &Label {
            id: "L".into(),
            owner_id: "u1".into(),
            name: "Red".into(),
            name_key: "red".into(),
            color: None,
            created_at: 1,
        },
    )
    .await
    .unwrap();
    assert!(labels::attach(&mut tx, "file1", "L", 1).await.unwrap());

    // Trash B first (nested root), then A.
    let tb = nodes::trash_subtree(&mut tx, "B", 10).await.unwrap();
    let ids: Vec<_> = tb.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["B", "C", "file1"]);
    let ta = nodes::trash_subtree(&mut tx, "A", 20).await.unwrap();
    let mut ids: Vec<_> = ta.iter().map(|n| n.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["A", "f2"], "already-trashed nested root untouched");
    assert!(nodes::trash_subtree(&mut tx, "A", 21)
        .await
        .unwrap()
        .is_empty());
    let roots = nodes::list_trash_roots(&mut tx, "u1", None, 10)
        .await
        .unwrap();
    let ids: Vec<_> = roots.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["B", "A"]);
    let page2 = nodes::list_trash_roots(&mut tx, "u1", Some((10, "B")), 10)
        .await
        .unwrap();
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].id, "A");
    assert_eq!(
        nodes::trash_roots_before(&mut tx, 15, 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // Restore A: only nodes with trash_root_id = A come back; B stays trashed.
    let restored = nodes::restore(&mut tx, "A", "r", "A", "a", 30)
        .await
        .unwrap();
    let mut ids: Vec<_> = restored.iter().map(|n| n.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["A", "f2"]);
    let b = nodes::get(&mut tx, "B").await.unwrap().unwrap();
    assert_eq!(b.trash_root_id.as_deref(), Some("B"));
    assert_eq!(
        labels::for_node(&mut tx, "file1").await.unwrap()[0].id,
        "L",
        "labels retained"
    );

    // Trash A again and purge it: whole subtree incl. nested root B, bottom-up.
    nodes::trash_subtree(&mut tx, "A", 40).await.unwrap();
    let sub = nodes::subtree_bottom_up(&mut tx, "A").await.unwrap();
    let depths: Vec<_> = sub.iter().map(|s| s.depth).collect();
    assert!(depths.windows(2).all(|w| w[0] >= w[1]), "{depths:?}");
    assert_eq!(sub.len(), 5);
    assert_eq!(sub[0].node.id, "file1");
    for s in &sub {
        gc::enqueue_node(&mut tx, &s.node.id, 50).await.unwrap();
    }
    let deleted = nodes::delete_subtree(&mut tx, "A").await.unwrap();
    assert_eq!(deleted.len(), 5);
    assert_eq!(deleted.last().unwrap().id, "A");
    assert!(nodes::get(&mut tx, "file1").await.unwrap().is_none());
    assert!(revisions::get(&mut tx, "rev1").await.unwrap().is_none());
    assert!(labels::node_ids(&mut tx, "L").await.unwrap().is_empty());
    assert_eq!(gc::get(&mut tx, &h(1)).await.unwrap(), Some(50));
    assert!(nodes::list_trash_roots(&mut tx, "u1", None, 10)
        .await
        .unwrap()
        .is_empty());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn cycle_check_path_and_move() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    mk_node(&mut tx, "a", Some("r"), KIND_FOLDER, "a").await;
    mk_node(&mut tx, "b", Some("a"), KIND_FOLDER, "b").await;
    mk_node(&mut tx, "c", Some("b"), KIND_FOLDER, "c").await;
    mk_node(&mut tx, "d", Some("r"), KIND_FOLDER, "d").await;
    assert!(nodes::is_self_or_descendant(&mut tx, "a", "c")
        .await
        .unwrap());
    assert!(nodes::is_self_or_descendant(&mut tx, "a", "a")
        .await
        .unwrap());
    assert!(!nodes::is_self_or_descendant(&mut tx, "c", "a")
        .await
        .unwrap());
    assert!(!nodes::is_self_or_descendant(&mut tx, "a", "d")
        .await
        .unwrap());

    let p: Vec<_> = nodes::path(&mut tx, "c", 256)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(p, ["r", "a", "b", "c"]);

    // Move b under d with If-Match.
    assert_eq!(
        nodes::update_meta(&mut tx, "b", "d", "b", "b", Some(7), 5)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        nodes::update_meta(&mut tx, "b", "d", "B2", "b2", Some(1), 5)
            .await
            .unwrap(),
        Some(2)
    );
    let p: Vec<_> = nodes::path(&mut tx, "c", 256)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(p, ["r", "d", "b", "c"]);
    assert_eq!(nodes::touch(&mut tx, "b", 6).await.unwrap(), Some(3));
}

#[tokio::test]
async fn children_paging_and_tree_page() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    for n in ["c", "a", "b", "d"] {
        mk_node(&mut tx, n, Some("r"), KIND_FILE, n).await;
    }
    nodes::trash_subtree(&mut tx, "d", 3).await.unwrap();
    let p1 = nodes::list_children(&mut tx, "r", None, 2).await.unwrap();
    let ids: Vec<_> = p1.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    let p2 = nodes::list_children(&mut tx, "r", Some("b"), 2)
        .await
        .unwrap();
    let ids: Vec<_> = p2.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["c"]);
    let all = nodes::list_owner_page(&mut tx, "u1", None, 100)
        .await
        .unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(
        nodes::list_owner_page(&mut tx, "u1", Some("c"), 100)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        nodes::get_root(&mut tx, "u1").await.unwrap().unwrap().id,
        "r"
    );
}

#[tokio::test]
async fn conditional_pending_reservation_enforces_cap() {
    let t = open().await;
    setup(&t).await; // quota 1000
    let mut tx = t.db.begin_write().await.unwrap();
    assert!(users::try_reserve_pending(&mut tx, "u1", 600, 0)
        .await
        .unwrap());
    assert!(!users::try_reserve_pending(&mut tx, "u1", 401, 0)
        .await
        .unwrap());
    assert!(users::try_reserve_pending(&mut tx, "u1", 401, 1)
        .await
        .unwrap());
    users::refund_pending(&mut tx, "u1", 401).await.unwrap();
    assert_eq!(users::adjust_used(&mut tx, "u1", 300).await.unwrap(), 300);
    assert!(!users::try_reserve_pending(&mut tx, "u1", 101, 0)
        .await
        .unwrap());
    assert!(users::try_reserve_pending(&mut tx, "u1", 100, 0)
        .await
        .unwrap());
    let u = users::get(&mut tx, "u1").await.unwrap().unwrap();
    assert_eq!((u.used_bytes, u.pending_bytes), (300, 700));
    // Refunding more than reserved is an accounting bug: clamped at 0 (warning) instead of failing the tx.
    users::refund_pending(&mut tx, "u1", 701).await.unwrap();
    let u = users::get(&mut tx, "u1").await.unwrap().unwrap();
    assert_eq!(u.pending_bytes, 0);
}

#[tokio::test]
async fn lease_charged_and_refund_semantics() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    // First PUT of h1: reserve, new direct lease charged.
    assert!(users::try_reserve_pending(&mut tx, "u1", 10, 0)
        .await
        .unwrap());
    blocks::insert_or_ignore(&mut tx, &h(1), 10, 1)
        .await
        .unwrap();
    assert!(!blocks::insert_or_ignore(&mut tx, &h(1), 10, 1)
        .await
        .unwrap());
    assert_eq!(
        leases::upsert_direct(&mut tx, "l1", "u1", &h(1), 10, 100)
            .await
            .unwrap(),
        DirectLease::Charged
    );
    // Retry PUT of h1: lease exists → NotCharged, caller refunds, expiry extended.
    assert!(users::try_reserve_pending(&mut tx, "u1", 10, 0)
        .await
        .unwrap());
    assert_eq!(
        leases::upsert_direct(&mut tx, "l1b", "u1", &h(1), 10, 200)
            .await
            .unwrap(),
        DirectLease::NotCharged
    );
    users::refund_pending(&mut tx, "u1", 10).await.unwrap();
    let l = leases::get(&mut tx, "u1", &h(1), leases::HOLDER_DIRECT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((l.id.as_str(), l.charged, l.expires_at), ("l1", true, 200));
    assert_eq!(users::compute_pending(&mut tx, "u1").await.unwrap(), 10);

    // Upload-holder lease on h2 is never charged.
    leases::upsert_holder(&mut tx, "l2", "u1", &h(2), "up1", 5, 100)
        .await
        .unwrap();
    leases::upsert_holder(&mut tx, "l2b", "u1", &h(2), "up1", 5, 150)
        .await
        .unwrap();
    assert!(blocks::user_possesses(&mut tx, "u1", &h(2)).await.unwrap());
    assert!(!blocks::user_possesses(&mut tx, "u2", &h(2)).await.unwrap());

    // Commit h1 + h2 for upload up1: refund = charged sizes only.
    let refund = leases::delete_for_commit(&mut tx, "u1", Some("up1"), &[&h(1), &h(2)])
        .await
        .unwrap();
    assert_eq!(refund, 10);
    users::refund_pending(&mut tx, "u1", refund).await.unwrap();
    assert!(leases::list_for_user(&mut tx, "u1")
        .await
        .unwrap()
        .is_empty());

    // The user now references h1 through a manifest: a later PUT of h1 is not charged.
    mk_node(&mut tx, "f", Some("r"), KIND_FILE, "f").await;
    revisions::insert(&mut tx, &revision("rv", "f", 10, 1))
        .await
        .unwrap();
    revisions::insert_blocks(
        &mut tx,
        "rv",
        "u1",
        &[NewBlock {
            hash: &h(1),
            offset: 0,
            size: 10,
        }],
    )
    .await
    .unwrap();
    assert_eq!(
        leases::upsert_direct(&mut tx, "l3", "u1", &h(1), 10, 300)
            .await
            .unwrap(),
        DirectLease::NotCharged
    );
    let l = leases::get(&mut tx, "u1", &h(1), "direct")
        .await
        .unwrap()
        .unwrap();
    assert!(!l.charged);

    // Expired reaping refunds charged leases and enqueues hashes.
    assert!(users::try_reserve_pending(&mut tx, "u1", 7, 0)
        .await
        .unwrap());
    assert_eq!(
        leases::upsert_direct(&mut tx, "l4", "u1", &h(4), 7, 50)
            .await
            .unwrap(),
        DirectLease::Charged
    );
    leases::upsert_holder(&mut tx, "l5", "u1", &h(5), "up2", 3, 1000)
        .await
        .unwrap();
    let reaped = leases::reap_expired(&mut tx, 60, 100).await.unwrap();
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].id, "l4");
    assert_eq!(gc::get(&mut tx, &h(4)).await.unwrap(), Some(60));
    assert_eq!(
        users::get(&mut tx, "u1")
            .await
            .unwrap()
            .unwrap()
            .pending_bytes,
        0
    );
    let released = leases::release_holder(&mut tx, "up2", 70).await.unwrap();
    assert_eq!(released.len(), 1);
    assert_eq!(gc::get(&mut tx, &h(5)).await.unwrap(), Some(70));
    let rest = leases::list_for_user(&mut tx, "u1").await.unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].id, "l3");
}

#[tokio::test]
async fn gc_enqueue_resets_enqueued_at_and_sweep_is_conditional() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    blocks::insert_or_ignore(&mut tx, &h(1), 4, 1)
        .await
        .unwrap();
    blocks::insert_or_ignore(&mut tx, &h(2), 4, 1)
        .await
        .unwrap();
    gc::enqueue(&mut tx, &h(1), 10).await.unwrap();
    gc::enqueue(&mut tx, &h(2), 10).await.unwrap();
    gc::enqueue(&mut tx, &h(1), 500).await.unwrap();
    assert_eq!(gc::get(&mut tx, &h(1)).await.unwrap(), Some(500));
    assert_eq!(gc::due(&mut tx, 100, 10).await.unwrap(), vec![h(2)]);
    assert_eq!(gc::due(&mut tx, 501, 10).await.unwrap(), vec![h(2), h(1)]);

    // h2 gets leased: not deletable.
    leases::upsert_holder(&mut tx, "l", "u1", &h(2), "up", 4, 9)
        .await
        .unwrap();
    assert!(blocks::is_referenced(&mut tx, &h(2)).await.unwrap());
    assert!(!gc::delete_block_if_unreferenced(&mut tx, &h(2))
        .await
        .unwrap());
    assert!(gc::delete_block_if_unreferenced(&mut tx, &h(1))
        .await
        .unwrap());
    assert!(gc::remove(&mut tx, &h(1)).await.unwrap());
    assert!(blocks::get(&mut tx, &h(1)).await.unwrap().is_none());
    assert_eq!(blocks::get(&mut tx, &h(2)).await.unwrap().unwrap().size, 4);

    // fsck: unreferenced, unqueued rows get enqueued.
    blocks::insert_or_ignore(&mut tx, &h(3), 4, 1)
        .await
        .unwrap();
    assert_eq!(
        gc::enqueue_unreferenced_unqueued(&mut tx, 7).await.unwrap(),
        1
    );
    assert_eq!(gc::get(&mut tx, &h(3)).await.unwrap(), Some(7));
    let page = blocks::list_page(&mut tx, None, 1).await.unwrap();
    assert_eq!(page[0].hash, h(2));
    let page = blocks::list_page(&mut tx, Some(&h(2)), 10).await.unwrap();
    assert_eq!(page.len(), 1);
}

#[tokio::test]
async fn revisions_supersede_reap_and_manifest_pages() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    mk_node(&mut tx, "f", Some("r"), KIND_FILE, "f").await;
    revisions::insert(&mut tx, &revision("r1", "f", 30, 3))
        .await
        .unwrap();
    let hs = [h(1), h(2), h(1)];
    let entries: Vec<_> = hs
        .iter()
        .enumerate()
        .map(|(i, x)| NewBlock {
            hash: x,
            offset: i as i64 * 10,
            size: 10,
        })
        .collect();
    revisions::insert_blocks(&mut tx, "r1", "u1", &entries)
        .await
        .unwrap();
    assert_eq!(
        nodes::set_current_revision(&mut tx, "f", Some("zz"), "r1", 30, 2)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        nodes::set_current_revision(&mut tx, "f", None, "r1", 30, 2)
            .await
            .unwrap(),
        Some(2)
    );
    let page = revisions::blocks_page(&mut tx, "r1", 1, 16).await.unwrap();
    assert_eq!(page.iter().map(|b| b.idx).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(page[0].offset, 10);
    let b = revisions::block_at_offset(&mut tx, "r1", 25)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((b.idx, b.offset), (2, 20));
    assert!(revisions::block_at_offset(&mut tx, "r1", 30)
        .await
        .unwrap()
        .is_none());
    assert!(revisions::owner_references(&mut tx, "u1", &h(2))
        .await
        .unwrap());
    assert!(!revisions::owner_references(&mut tx, "u1", &h(3))
        .await
        .unwrap());

    // New revision r2 → supersede r1; used_bytes model counts the current revision only.
    revisions::insert(&mut tx, &revision("r2", "f", 5, 1))
        .await
        .unwrap();
    revisions::insert_blocks(
        &mut tx,
        "r2",
        "u1",
        &[NewBlock {
            hash: &h(3),
            offset: 0,
            size: 5,
        }],
    )
    .await
    .unwrap();
    nodes::set_current_revision(&mut tx, "f", Some("r1"), "r2", 5, 3)
        .await
        .unwrap()
        .unwrap();
    assert!(revisions::supersede(&mut tx, "r1", 100).await.unwrap());
    assert!(!revisions::supersede(&mut tx, "r1", 101).await.unwrap());
    assert_eq!(users::recompute_used(&mut tx, "u1").await.unwrap(), 5);
    assert_eq!(users::recompute_used_all(&mut tx).await.unwrap(), 1);
    assert_eq!(
        revisions::list_for_node(&mut tx, "f").await.unwrap().len(),
        2
    );

    assert_eq!(
        revisions::reap_superseded_before(&mut tx, 100, 10, 200)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        revisions::reap_superseded_before(&mut tx, 101, 10, 200)
            .await
            .unwrap(),
        1
    );
    assert!(revisions::get(&mut tx, "r1").await.unwrap().is_none());
    assert!(revisions::blocks_page(&mut tx, "r1", 0, 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(gc::get(&mut tx, &h(1)).await.unwrap(), Some(200));
    assert_eq!(gc::get(&mut tx, &h(2)).await.unwrap(), Some(200));
    assert_eq!(gc::get(&mut tx, &h(3)).await.unwrap(), None);
    assert_eq!(
        revisions::get(&mut tx, "r2").await.unwrap().unwrap().size,
        5
    );
}

#[tokio::test]
async fn changes_seq_monotonic_per_user_without_gaps() {
    let t = open().await;
    setup(&t).await;
    {
        let mut tx = t.db.begin_write().await.unwrap();
        mk_user(&mut tx, "u2", 1).await;
        tx.commit().await.unwrap();
    }
    for i in 0..5 {
        for user in ["u1", "u2"] {
            if user == "u2" && i % 2 == 1 {
                continue;
            }
            let mut tx = t.db.begin_write().await.unwrap();
            changes::append(
                &mut tx,
                &NewChange {
                    user_id: user,
                    kind: "node.created",
                    node_id: Some("r"),
                    label_id: None,
                    origin: Some("cli-1"),
                    payload: r#"{"x":1}"#,
                    now: i,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
    }
    // A rolled-back tx leaves no gap.
    {
        let mut tx = t.db.begin_write().await.unwrap();
        let s = changes::append(
            &mut tx,
            &NewChange {
                user_id: "u1",
                kind: "node.created",
                node_id: None,
                label_id: None,
                origin: None,
                payload: "{}",
                now: 9,
            },
        )
        .await
        .unwrap();
        assert_eq!(s, 6);
        tx.rollback().await.unwrap();
    }
    let mut c = t.db.read().await.unwrap();
    let seqs: Vec<_> = changes::list_since(&mut c, "u1", 0, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.seq)
        .collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5]);
    let seqs: Vec<_> = changes::list_since(&mut c, "u2", 0, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.seq)
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
    let after = changes::list_since(&mut c, "u1", 3, 1).await.unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].seq, 4);
    assert_eq!(after[0].payload, r#"{"x":1}"#);
    assert_eq!(after[0].origin.as_deref(), Some("cli-1"));
    drop(c);

    let mut tx = t.db.begin_write().await.unwrap();
    assert_eq!(changes::oldest_seq(&mut tx, "u1").await.unwrap(), Some(1));
    // created_at < 2: u1 events at t=0,1 and u2 event at t=0.
    assert_eq!(changes::delete_before(&mut tx, 2).await.unwrap(), 3);
    assert_eq!(changes::oldest_seq(&mut tx, "u1").await.unwrap(), Some(3));
    assert_eq!(changes::oldest_seq(&mut tx, "nobody").await.unwrap(), None);
    // Invalid JSON payload is rejected by the schema.
    assert!(changes::append(
        &mut tx,
        &NewChange {
            user_id: "u1",
            kind: "x",
            node_id: None,
            label_id: None,
            origin: None,
            payload: "{not json",
            now: 1,
        },
    )
    .await
    .is_err());
}

#[tokio::test]
async fn idempotency_round_trip_and_retention() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    let rec = IdempotencyRecord {
        user_id: "u1".into(),
        key: "k1".into(),
        route: "POST /folders".into(),
        request_hash: vec![7; 32],
        status: 201,
        body: br#"{"id":"n"}"#.to_vec(),
        created_at: 100,
    };
    idempotency::put(&mut tx, &rec).await.unwrap();
    assert_eq!(
        idempotency::get(&mut tx, "u1", "k1").await.unwrap(),
        Some(rec.clone())
    );
    assert!(is_unique_violation(
        &idempotency::put(&mut tx, &rec).await.unwrap_err()
    ));
    assert_eq!(idempotency::get(&mut tx, "u1", "k2").await.unwrap(), None);
    assert_eq!(idempotency::delete_before(&mut tx, 100).await.unwrap(), 0);
    assert_eq!(idempotency::delete_before(&mut tx, 101).await.unwrap(), 1);
    assert_eq!(idempotency::get(&mut tx, "u1", "k1").await.unwrap(), None);
}

fn upload(id: &str, reserved: i64, declared: i64) -> UploadSession {
    UploadSession {
        id: id.into(),
        user_id: "u1".into(),
        parent_id: "r".into(),
        name: "f.bin".into(),
        on_conflict: "rename".into(),
        target_node_id: None,
        base_revision_id: None,
        declared_size: declared,
        reserved_bytes: reserved,
        received_bytes: 0,
        status: status::RECEIVING.into(),
        result_node_id: None,
        result_revision_id: None,
        error: None,
        client_mtime: Some(5),
        last_activity_at: 1,
        expires_at: 1000,
    }
}

#[tokio::test]
async fn pending_recompute_follows_model_formula() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    // Charged direct lease 10, uncharged direct 20, upload-holder 40 (never counted),
    // sessions: receiving 100 + processing 200 counted; committed/failed 400/800 not.
    leases::upsert_direct(&mut tx, "a", "u1", &h(1), 10, 9)
        .await
        .unwrap();
    sqlx::query("INSERT INTO block_leases VALUES ('b','u1',?,'direct',20,0,9)")
        .bind(h(2))
        .execute(&mut *tx)
        .await
        .unwrap();
    leases::upsert_holder(&mut tx, "c", "u1", &h(3), "s1", 40, 9)
        .await
        .unwrap();
    uploads::insert(&mut tx, &upload("s1", 100, 100))
        .await
        .unwrap();
    uploads::insert(&mut tx, &upload("s2", 200, 200))
        .await
        .unwrap();
    uploads::insert(&mut tx, &upload("s3", 400, 400))
        .await
        .unwrap();
    uploads::insert(&mut tx, &upload("s4", 800, 800))
        .await
        .unwrap();
    assert!(
        uploads::cas_status(&mut tx, "s2", status::RECEIVING, status::PROCESSING, 2)
            .await
            .unwrap()
    );
    assert!(
        uploads::cas_status(&mut tx, "s3", status::RECEIVING, status::PROCESSING, 2)
            .await
            .unwrap()
    );
    assert!(uploads::mark_committed(&mut tx, "s3", "n", "rv", 3)
        .await
        .unwrap());
    let before = uploads::finish(&mut tx, "s4", status::FAILED, Some("boom"), 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.status, status::RECEIVING);
    assert!(uploads::finish(&mut tx, "s4", status::ABORTED, None, 4)
        .await
        .unwrap()
        .is_none());

    assert_eq!(users::compute_pending(&mut tx, "u1").await.unwrap(), 310);
    assert_eq!(
        users::recompute_pending(&mut tx, "u1", 5).await.unwrap(),
        315
    );
    assert_eq!(users::recompute_pending_all(&mut tx).await.unwrap(), 1);
    assert_eq!(
        users::get(&mut tx, "u1")
            .await
            .unwrap()
            .unwrap()
            .pending_bytes,
        310
    );
}

#[tokio::test]
async fn upload_session_crud_and_status_cas() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    uploads::insert(&mut tx, &upload("s1", 10, 10))
        .await
        .unwrap();
    uploads::insert(&mut tx, &upload("s2", 10, 10))
        .await
        .unwrap();
    assert_eq!(uploads::count_active(&mut tx, "u1").await.unwrap(), 2);
    assert!(uploads::set_received(&mut tx, "s1", 8, 5, 2000)
        .await
        .unwrap());
    assert!(
        uploads::set_received(&mut tx, "s1", 11, 5, 2000)
            .await
            .is_err(),
        "beyond declared"
    );
    let s = uploads::get(&mut tx, "s1").await.unwrap().unwrap();
    assert_eq!(
        (s.received_bytes, s.expires_at, s.client_mtime),
        (8, 2000, Some(5))
    );
    assert!(!uploads::mark_committed(&mut tx, "s1", "n", "r", 6)
        .await
        .unwrap());
    assert!(
        uploads::cas_status(&mut tx, "s1", "receiving", "processing", 6)
            .await
            .unwrap()
    );
    assert!(
        !uploads::cas_status(&mut tx, "s1", "receiving", "processing", 6)
            .await
            .unwrap()
    );
    assert!(!uploads::set_received(&mut tx, "s1", 9, 7, 2000)
        .await
        .unwrap());
    assert!(uploads::mark_committed(&mut tx, "s1", "n", "r", 7)
        .await
        .unwrap());
    let s = uploads::get(&mut tx, "s1").await.unwrap().unwrap();
    assert_eq!(s.result_revision_id.as_deref(), Some("r"));
    assert_eq!(
        uploads::list_by_status(&mut tx, status::COMMITTED)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        uploads::expired_receiving(&mut tx, 1000, 10).await.unwrap()[0].id,
        "s2"
    );
    assert!(uploads::expired_receiving(&mut tx, 999, 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(uploads::count_active(&mut tx, "u1").await.unwrap(), 1);
    assert!(uploads::delete(&mut tx, "s1").await.unwrap());
}

#[tokio::test]
async fn labels_crud_and_view_modes() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    for (id, key) in [("L1", "red"), ("L2", "blue")] {
        labels::insert(
            &mut tx,
            &Label {
                id: id.into(),
                owner_id: "u1".into(),
                name: key.to_uppercase(),
                name_key: key.into(),
                color: Some("#f00".into()),
                created_at: 1,
            },
        )
        .await
        .unwrap();
    }
    let dup = Label {
        id: "L3".into(),
        owner_id: "u1".into(),
        name: "Red".into(),
        name_key: "red".into(),
        color: None,
        created_at: 1,
    };
    assert!(is_unique_violation(
        &labels::insert(&mut tx, &dup).await.unwrap_err()
    ));
    assert_eq!(
        labels::find_by_name_key(&mut tx, "u1", "blue")
            .await
            .unwrap()
            .unwrap()
            .id,
        "L2"
    );
    assert!(labels::update(&mut tx, "L2", "Navy", "navy", None)
        .await
        .unwrap());
    assert_eq!(
        labels::get(&mut tx, "L2").await.unwrap().unwrap().color,
        None
    );
    let names: Vec<_> = labels::list(&mut tx, "u1")
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.name_key)
        .collect();
    assert_eq!(names, ["navy", "red"]);

    for n in ["a", "b", "c", "d"] {
        mk_node(&mut tx, n, Some("r"), KIND_FILE, n).await;
    }
    labels::set_for_node(&mut tx, "a", &["L1".into(), "L2".into()], 2)
        .await
        .unwrap();
    labels::attach(&mut tx, "b", "L1", 2).await.unwrap();
    labels::attach(&mut tx, "c", "L2", 2).await.unwrap();
    labels::set_for_node(&mut tx, "d", &["L1".into(), "L2".into()], 2)
        .await
        .unwrap();
    nodes::trash_subtree(&mut tx, "d", 3).await.unwrap();
    assert!(!labels::attach(&mut tx, "b", "L1", 2).await.unwrap());

    let ids = |v: Vec<Node>| v.into_iter().map(|n| n.id).collect::<Vec<_>>();
    let both = ["L1".to_string(), "L2".to_string(), "L1".to_string()];
    assert_eq!(
        ids(labels::view(&mut tx, "u1", &both, ViewMode::All, None, 10)
            .await
            .unwrap()),
        ["a"]
    );
    assert_eq!(
        ids(labels::view(&mut tx, "u1", &both, ViewMode::Any, None, 10)
            .await
            .unwrap()),
        ["a", "b", "c"]
    );
    assert_eq!(
        ids(
            labels::view(&mut tx, "u1", &both, ViewMode::Any, Some("a"), 1)
                .await
                .unwrap()
        ),
        ["b"]
    );
    assert!(labels::view(&mut tx, "u1", &[], ViewMode::Any, None, 10)
        .await
        .unwrap()
        .is_empty());

    // Replace label set, detach, delete label cascades.
    labels::set_for_node(&mut tx, "a", &["L2".into()], 5)
        .await
        .unwrap();
    assert_eq!(labels::for_node(&mut tx, "a").await.unwrap().len(), 1);
    assert!(labels::detach(&mut tx, "c", "L2").await.unwrap());
    assert!(!labels::detach(&mut tx, "c", "L2").await.unwrap());
    assert_eq!(labels::node_ids(&mut tx, "L1").await.unwrap(), ["b", "d"]);
    assert!(labels::delete(&mut tx, "L1").await.unwrap());
    assert!(labels::for_node(&mut tx, "b").await.unwrap().is_empty());
}

#[tokio::test]
async fn auth_tables_round_trip() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    let s = sessions::Session {
        id_hash: vec![1; 32],
        user_id: "u1".into(),
        created_at: 0,
        last_seen_at: 0,
        idle_expires_at: 100,
        abs_expires_at: 150,
        user_agent: Some("ua".into()),
    };
    sessions::insert(&mut tx, &s).await.unwrap();
    assert_eq!(
        sessions::get_valid(&mut tx, &s.id_hash, 99).await.unwrap(),
        Some(s.clone())
    );
    assert!(sessions::get_valid(&mut tx, &s.id_hash, 100)
        .await
        .unwrap()
        .is_none());
    assert!(sessions::touch(&mut tx, &s.id_hash, 90, 500).await.unwrap());
    let got = sessions::get_valid(&mut tx, &s.id_hash, 120)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.idle_expires_at, 150, "idle capped by absolute");
    assert_eq!(sessions::delete_expired(&mut tx, 149).await.unwrap(), 0);
    assert_eq!(sessions::delete_expired(&mut tx, 150).await.unwrap(), 1);
    sessions::insert(&mut tx, &s).await.unwrap();
    assert_eq!(sessions::delete_for_user(&mut tx, "u1").await.unwrap(), 1);
    sessions::insert(&mut tx, &s).await.unwrap();
    assert!(sessions::delete(&mut tx, &s.id_hash).await.unwrap());

    let tok = tokens::ApiToken {
        id: "t1".into(),
        user_id: "u1".into(),
        name: "laptop".into(),
        token_hash: vec![2; 32],
        prefix: "tdp_abcd".into(),
        created_at: 1,
        last_used_at: None,
        expires_at: Some(1000),
        revoked_at: None,
    };
    tokens::insert(&mut tx, &tok).await.unwrap();
    assert_eq!(
        tokens::get_by_hash(&mut tx, &tok.token_hash).await.unwrap(),
        Some(tok.clone())
    );
    tokens::touch_last_used(&mut tx, "t1", 5).await.unwrap();
    assert!(!tokens::revoke(&mut tx, "u2", "t1", 6).await.unwrap());
    assert!(tokens::revoke(&mut tx, "u1", "t1", 6).await.unwrap());
    assert!(!tokens::revoke(&mut tx, "u1", "t1", 7).await.unwrap());
    let l = tokens::list_for_user(&mut tx, "u1").await.unwrap();
    assert_eq!((l[0].last_used_at, l[0].revoked_at), (Some(5), Some(6)));

    let login = oidc::OidcLogin {
        state: "st".into(),
        binding_hash: vec![3; 32],
        pkce_verifier: "v".into(),
        nonce: "n".into(),
        return_to: "/".into(),
        expires_at: 600,
    };
    oidc::insert(&mut tx, &login).await.unwrap();
    assert_eq!(
        oidc::take(&mut tx, "st").await.unwrap(),
        Some(login.clone())
    );
    assert_eq!(oidc::take(&mut tx, "st").await.unwrap(), None, "single use");
    oidc::insert(&mut tx, &login).await.unwrap();
    assert_eq!(oidc::delete_expired(&mut tx, 600).await.unwrap(), 1);
    assert_eq!(users::all_ids(&mut tx).await.unwrap(), ["u1"]);
}

#[tokio::test]
async fn writer_is_serialized_with_begin_immediate() {
    let t = open().await;
    setup(&t).await;
    let tx = t.db.begin_write().await.unwrap();
    // The single writer connection is taken; a second begin_write waits.
    let db = t.db.clone();
    let second = tokio::spawn(async move {
        let mut tx2 = db.begin_write().await.unwrap();
        users::next_change_seq(&mut tx2, "u1").await.unwrap()
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!second.is_finished());
    // Readers still work while the writer tx is open (WAL).
    let mut r = t.db.read().await.unwrap();
    assert!(users::get(&mut r, "u1").await.unwrap().is_some());
    drop(r);
    tx.commit().await.unwrap();
    assert_eq!(second.await.unwrap(), 1);
}

#[tokio::test]
async fn possessed_sizes_filters_by_possession_before_reading_blocks() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    mk_user(&mut tx, "u2", 1000).await;
    for b in 1..=3u8 {
        blocks::insert_or_ignore(&mut tx, &h(b), i64::from(b) * 10, 1)
            .await
            .unwrap();
    }
    // u1 leases h1; u2 leases h2 (foreign); h3 has a row nobody of interest holds; h4 does not exist.
    leases::upsert_direct(&mut tx, "l1", "u1", &h(1), 10, 100)
        .await
        .unwrap();
    leases::upsert_direct(&mut tx, "l2", "u2", &h(2), 20, 100)
        .await
        .unwrap();
    let (h1, h2, h3, h4) = (h(1), h(2), h(3), h(4));
    let req: Vec<&[u8]> = vec![&h1, &h2, &h3, &h4, &h1];
    let got = blocks::possessed_sizes(&mut tx, "u1", &req).await.unwrap();
    assert_eq!(got, vec![(h(1), 10)]);
    assert_eq!(
        blocks::possessed_sizes(&mut tx, "u2", &req).await.unwrap(),
        vec![(h(2), 20)]
    );
    assert!(blocks::possessed_sizes(&mut tx, "u1", &[])
        .await
        .unwrap()
        .is_empty());

    // The plan probes possession (lease / own-manifest indexes) over the request set and reads `blocks` only in
    // the outer join over the possessed set — the `blocks` lookup is never driven by the raw request list.
    let plan = blocks::possessed_sizes_plan(&mut tx).await.unwrap();
    let joined = plan.join("\n");
    let pos = |needle: &str| {
        plan.iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not in plan:\n{joined}"))
    };
    let scan_owned = pos("SCAN o");
    let search_blocks = pos("SEARCH b USING PRIMARY KEY (hash=?)");
    assert!(scan_owned < search_blocks, "plan:\n{joined}");
    assert!(
        joined.contains("block_leases") || joined.contains("sqlite_autoindex_block_leases"),
        "possession uses the lease index:\n{joined}"
    );
    assert!(
        joined.contains("revision_blocks_owner_hash"),
        "possession uses the (owner, hash) index:\n{joined}"
    );
}

#[tokio::test]
async fn node_count_trigger_depth_height_and_taken_keys() {
    let t = open().await;
    setup(&t).await;
    let mut tx = t.db.begin_write().await.unwrap();
    assert_eq!(users::node_count(&mut tx, "u1").await.unwrap(), 1);
    mk_node(&mut tx, "a", Some("r"), KIND_FOLDER, "a").await;
    mk_node(&mut tx, "b", Some("a"), KIND_FOLDER, "b").await;
    mk_node(&mut tx, "f", Some("b"), KIND_FILE, "f").await;
    mk_node(&mut tx, "g", Some("r"), KIND_FILE, "x (1).txt").await;
    assert_eq!(users::node_count(&mut tx, "u1").await.unwrap(), 5);
    assert_eq!(nodes::depth(&mut tx, "r", 256).await.unwrap(), 0);
    assert_eq!(nodes::depth(&mut tx, "f", 256).await.unwrap(), 3);
    assert_eq!(nodes::depth(&mut tx, "f", 2).await.unwrap(), 2, "bounded");
    assert_eq!(nodes::subtree_height(&mut tx, "a", 256).await.unwrap(), 2);
    assert_eq!(nodes::subtree_height(&mut tx, "f", 256).await.unwrap(), 0);
    assert_eq!(nodes::subtree_height(&mut tx, "r", 1).await.unwrap(), 1);
    assert_eq!(nodes::path(&mut tx, "f", 1).await.unwrap().len(), 2);
    assert_eq!(
        nodes::any_children(&mut tx, "r", 10).await.unwrap().len(),
        2
    );
    let taken = nodes::taken_child_keys(&mut tx, "r", r#"["x (1).txt","x (2).txt","a"]"#)
        .await
        .unwrap();
    let mut taken: Vec<String> = taken.into_iter().map(|(k, _)| k).collect();
    taken.sort();
    assert_eq!(taken, ["a", "x (1).txt"]);
    nodes::delete(&mut tx, "f").await.unwrap();
    assert_eq!(users::node_count(&mut tx, "u1").await.unwrap(), 4);
}
