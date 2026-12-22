//! Security review M3/L5 at the service layer: per-user node cap, maximum depth (create, move, restore), purge in
//! bounded batches (usage, GC candidates and events stay exact per batch) and the batched auto-rename search.

mod svc_support;

use svc_support::{assert_code, env_with};
use tagdrive_core::api::{ChangeKind, CreateFolder, OnConflict, UpdateNode};
use tagdrive_core::NodeId;
use tagdrive_server::service::ServiceConfig;

fn cfg(f: impl FnOnce(&mut ServiceConfig)) -> ServiceConfig {
    let mut c = ServiceConfig::default();
    f(&mut c);
    c
}

fn mkdir(parent: NodeId, name: &str, on_conflict: OnConflict) -> CreateFolder {
    CreateFolder {
        parent_id: parent,
        name: name.into(),
        on_conflict,
    }
}

#[tokio::test]
async fn node_cap_counts_every_node_and_frees_on_purge() {
    let e = env_with(cfg(|c| c.max_nodes = 4)).await;
    let u = e.user("alice").await; // root = 1
    let a = e.folder(&u, u.root.id, "a").await;
    e.folder(&u, a.id, "b").await;
    e.folder(&u, u.root.id, "c").await; // 4 nodes
    let r = e
        .svc
        .create_folder(&u.caller, &mkdir(u.root.id, "d", OnConflict::Reject), None)
        .await;
    assert_code(r, "node_limit_exceeded");
    // Trashed nodes still count; purging frees them.
    e.svc.trash_node(&u.caller, a.id, None).await.unwrap();
    let r = e
        .svc
        .create_folder(&u.caller, &mkdir(u.root.id, "d", OnConflict::Reject), None)
        .await;
    assert_code(r, "node_limit_exceeded");
    assert_eq!(e.svc.purge(&u.caller, a.id).await.unwrap(), 2);
    e.folder(&u, u.root.id, "d").await;
    // Another user has their own budget.
    let v = e.user("bob").await;
    e.folder(&v, v.root.id, "x").await;
}

#[tokio::test]
async fn max_depth_enforced_on_create_move_and_restore() {
    let e = env_with(cfg(|c| c.max_depth = 3)).await;
    let u = e.user("alice").await;
    let a = e.folder(&u, u.root.id, "a").await; // depth 1
    let b = e.folder(&u, a.id, "b").await; // 2
    let c = e.folder(&u, b.id, "c").await; // 3
    let r = e
        .svc
        .create_folder(&u.caller, &mkdir(c.id, "d", OnConflict::Reject), None)
        .await;
    assert_code(r, "max_depth_exceeded");
    // Moving x (height 1: x/y) under b would put y at depth 4.
    let x = e.folder(&u, u.root.id, "x").await;
    let y = e.folder(&u, x.id, "y").await;
    let mv = |parent: NodeId| UpdateNode {
        name: None,
        parent_id: Some(parent),
        on_conflict: OnConflict::Reject,
    };
    assert_code(
        e.svc.update_node(&u.caller, x.id, &mv(b.id), None).await,
        "max_depth_exceeded",
    );
    // Under a it fits (y at depth 3).
    e.svc
        .update_node(&u.caller, x.id, &mv(a.id), None)
        .await
        .unwrap();
    // Trashed descendants stay in place and count for moves: with y trashed, x (height 1) still cannot go under b.
    e.svc.trash_node(&u.caller, y.id, None).await.unwrap();
    assert_code(
        e.svc.update_node(&u.caller, x.id, &mv(b.id), None).await,
        "max_depth_exceeded",
    );
    // Restore when the limit was lowered meanwhile (y would land at depth 3 > 2): re-hung under the root.
    let lowered = tagdrive_server::service::DriveService::new(
        e.db.clone(),
        std::sync::Arc::new(e.clock.clone()),
        cfg(|c| c.max_depth = 2),
    );
    let restored = lowered.restore(&u.caller, y.id, None).await.unwrap();
    assert_eq!(restored.parent_id, Some(u.root.id));
    // path() is bounded by max_depth.
    assert_eq!(e.svc.path(u.id, c.id).await.unwrap().len(), 4);
}

#[tokio::test]
async fn purge_runs_in_bounded_batches_with_exact_side_effects() {
    let e = env_with(cfg(|c| c.purge_batch = 3)).await;
    let u = e.user("alice").await;
    let keep = e.file(&u, u.root.id, "keep", 7, 200).await;
    // p/{f0..f4, s/{g0..g3, n/{h}}}, with n trashed separately first (nested trash root).
    let p = e.folder(&u, u.root.id, "p").await;
    let mut size = 0;
    for i in 0..5u8 {
        e.file(&u, p.id, &format!("f{i}"), 10 + i64::from(i), i)
            .await;
        size += 10 + i64::from(i);
    }
    let s = e.folder(&u, p.id, "s").await;
    for i in 0..4u8 {
        e.file(&u, s.id, &format!("g{i}"), 100, 10 + i).await;
        size += 100;
    }
    let n = e.folder(&u, s.id, "n").await;
    e.file(&u, n.id, "h", 1000, 50).await;
    size += 1000;
    e.svc.trash_node(&u.caller, n.id, None).await.unwrap();
    e.svc.trash_node(&u.caller, p.id, None).await.unwrap();
    assert_eq!(e.used(&u).await, size + 7);
    let cursor = e.svc.cursor(u.id).await.unwrap();
    let before = e.notified.0.lock().unwrap().len();

    let deleted = e.svc.purge(&u.caller, p.id).await.unwrap();
    let events = e.kinds_since(&u, &cursor).await;
    assert_eq!(deleted, 13, "p, 5 f, s, 4 g, n, h: {events:?}");
    assert_eq!(e.used(&u).await, 7);
    assert_eq!(events.len(), 13);
    assert!(events.iter().all(|(k, _)| *k == ChangeKind::NodeDeleted));
    // Post-order: every folder after its children.
    let pos = |name: &str| events.iter().position(|(_, n)| n == name).unwrap();
    assert!(pos("h") < pos("n") && pos("n") < pos("s") && pos("s") < pos("p"));
    assert!(pos("g0") < pos("s") && pos("f0") < pos("p"));
    let batches = e.notified.0.lock().unwrap().len() - before;
    assert!(
        batches >= 5,
        "13 nodes in batches of 3 → ≥ 5 txs, got {batches}"
    );
    {
        let mut c = e.db.read().await.unwrap();
        for b in [0u8, 4, 10, 13, 50] {
            assert!(
                tagdrive_db::gc::get(&mut c, &[b; 32])
                    .await
                    .unwrap()
                    .is_some(),
                "block {b} enqueued"
            );
        }
        assert_eq!(
            tagdrive_db::users::node_count(&mut c, &u.id.to_string())
                .await
                .unwrap(),
            2,
            "root + keep"
        );
    }
    assert!(e.svc.get_node(u.id, keep).await.is_ok());
    assert!(e
        .svc
        .list_trash(u.id, None, 10)
        .await
        .unwrap()
        .items
        .is_empty());

    // empty_trash and retention purge use the same batched path.
    let q = e.folder(&u, u.root.id, "q").await;
    for i in 0..7 {
        e.folder(&u, q.id, &format!("q{i}")).await;
    }
    e.svc.trash_node(&u.caller, q.id, None).await.unwrap();
    let r = e.folder(&u, u.root.id, "r").await;
    e.svc.trash_node(&u.caller, r.id, None).await.unwrap();
    assert_eq!(e.svc.empty_trash(&u.caller).await.unwrap(), 9);
    let t = e.folder(&u, u.root.id, "t").await;
    for i in 0..4 {
        e.folder(&u, t.id, &format!("t{i}")).await;
    }
    e.svc.trash_node(&u.caller, t.id, None).await.unwrap();
    e.clock.advance_ms(31 * svc_support::DAY);
    assert_eq!(
        e.svc.purge_expired(e.clock_now()).await.unwrap(),
        5,
        "retention"
    );
}

#[tokio::test]
async fn rename_suffix_search_is_batched_and_exact() {
    let e = env_with(ServiceConfig::default()).await;
    let u = e.user("alice").await;
    e.folder(&u, u.root.id, "a.txt").await;
    for n in 1..=40 {
        e.folder(&u, u.root.id, &format!("A ({n}).TXT")).await; // case-insensitive collisions
    }
    let got = e
        .svc
        .create_folder(
            &u.caller,
            &mkdir(u.root.id, "a.txt", OnConflict::Rename),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        got.name, "a (41).txt",
        "first free across the batch boundary"
    );
    // A gap is reused.
    let five = e
        .svc
        .children(u.id, u.root.id, None, 1000)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|n| n.name == "A (5).TXT")
        .unwrap();
    let other = e.folder(&u, u.root.id, "other").await;
    let mv = UpdateNode {
        name: None,
        parent_id: Some(other.id),
        on_conflict: OnConflict::Reject,
    };
    e.svc
        .update_node(&u.caller, five.id, &mv, None)
        .await
        .unwrap();
    let got = e
        .svc
        .create_folder(
            &u.caller,
            &mkdir(u.root.id, "a.txt", OnConflict::Rename),
            None,
        )
        .await
        .unwrap();
    assert_eq!(got.name, "a (5).txt");
    // Renaming a node onto a taken name skips its own current name only.
    let seven = e
        .svc
        .children(u.id, u.root.id, None, 1000)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|n| n.name == "A (7).TXT")
        .unwrap();
    let ren = UpdateNode {
        name: Some("a.txt".into()),
        parent_id: None,
        on_conflict: OnConflict::Rename,
    };
    let r = e
        .svc
        .update_node(&u.caller, seven.id, &ren, None)
        .await
        .unwrap();
    assert_eq!(r.name, "a (7).txt", "its own key is not a conflict");
}
