//! Service-level trash tests (AC10): trash/list/restore/purge/empty/retention, plus the purge
//! side effects (GC candidates, usage).

mod svc_support;

use svc_support::{assert_code, env, DAY};
use tagdrive_core::api::{ChangeKind, CreateLabel};

#[tokio::test]
async fn ac10_trash_list_restore_empty() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;
    let d = e.folder(&u, u.root.id, "d").await;
    let sub = e.folder(&u, d.id, "sub").await;
    let f = e.file(&u, sub.id, "f.bin", 100, 1).await;
    let g = e.file(&u, u.root.id, "g.bin", 50, 2).await;

    let t = e.svc.trash_node(&u.caller, d.id, None).await.unwrap();
    assert_eq!(t.trash_root_id, Some(d.id));
    assert_eq!(t.original_parent_id, Some(u.root.id));
    let inner = e.svc.get_node(u.id, f).await.unwrap();
    assert_eq!(inner.trash_root_id, Some(d.id));
    assert!(inner.trashed_at.is_some());
    e.svc.trash_node(&u.caller, g, None).await.unwrap();
    assert!(e.children_names(&u, u.root.id).await.is_empty());
    assert_eq!(e.used(&u).await, 150, "trash does not change usage");

    let trash: Vec<_> = e
        .svc
        .list_trash(u.id, None, 100)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(trash, ["d", "g.bin"]);
    assert!(e
        .svc
        .list_trash(v.id, None, 100)
        .await
        .unwrap()
        .items
        .is_empty());
    // Paging.
    let p1 = e.svc.list_trash(u.id, None, 1).await.unwrap();
    let p2 = e.svc.list_trash(u.id, p1.next.as_deref(), 1).await.unwrap();
    assert_eq!(
        (p1.items[0].name.as_str(), p2.items[0].name.as_str()),
        ("d", "g.bin")
    );
    assert!(p2.next.is_none());

    // Restore only trash roots; foreign → not_found; live → node_not_trashed.
    assert_code(
        e.svc.restore(&u.caller, sub.id, None).await,
        "not_trash_root",
    );
    assert_code(e.svc.restore(&v.caller, d.id, None).await, "not_found");
    assert_code(e.svc.purge(&v.caller, d.id).await, "not_found");
    let r = e.svc.restore(&u.caller, d.id, None).await.unwrap();
    assert_eq!(
        (r.parent_id, r.trashed_at, r.trash_root_id),
        (Some(u.root.id), None, None)
    );
    assert_eq!(e.svc.get_node(u.id, f).await.unwrap().trashed_at, None);
    assert_code(
        e.svc.restore(&u.caller, d.id, None).await,
        "node_not_trashed",
    );
    assert_code(e.svc.purge(&u.caller, d.id).await, "node_not_trashed");

    // Empty trash purges g.bin: usage drops, its block becomes a GC candidate.
    let n = e.svc.empty_trash(&u.caller).await.unwrap();
    assert_eq!(n, 1);
    assert_code(e.svc.get_node(u.id, g).await, "not_found");
    assert!(e
        .svc
        .list_trash(u.id, None, 10)
        .await
        .unwrap()
        .items
        .is_empty());
    assert_eq!(e.used(&u).await, 100);
    let mut c = e.db.read().await.unwrap();
    assert!(tagdrive_db::gc::get(&mut c, &[2u8; 32])
        .await
        .unwrap()
        .is_some());
    assert!(tagdrive_db::gc::get(&mut c, &[1u8; 32])
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn ac10_restore_conflict_autosuffix() {
    let e = env().await;
    let u = e.user("alice").await;
    let a = e.file(&u, u.root.id, "report.pdf", 1, 1).await;
    e.svc.trash_node(&u.caller, a, None).await.unwrap();
    e.file(&u, u.root.id, "Report.PDF", 1, 2).await;
    let r = e.svc.restore(&u.caller, a, None).await.unwrap();
    assert_eq!(r.name, "report (1).pdf");
    let mut names = e.children_names(&u, u.root.id).await;
    names.sort();
    assert_eq!(names, ["Report.PDF", "report (1).pdf"]);
}

#[tokio::test]
async fn ac10_restore_parent_gone_goes_to_root() {
    let e = env().await;
    let u = e.user("alice").await;
    let p = e.folder(&u, u.root.id, "p").await;
    let child = e.folder(&u, p.id, "child").await;
    let x = e.file(&u, child.id, "x", 1, 1).await;
    // Nested root first, then its parent: both are listed as trash roots.
    e.svc.trash_node(&u.caller, child.id, None).await.unwrap();
    e.clock.advance_ms(1);
    e.svc.trash_node(&u.caller, p.id, None).await.unwrap();
    let roots: Vec<_> = e
        .svc
        .list_trash(u.id, None, 10)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(roots, ["child", "p"], "nested trash roots stay listed");
    // Original parent trashed → restore to the user's root, with the nodes it trashed.
    let r = e.svc.restore(&u.caller, child.id, None).await.unwrap();
    assert_eq!(r.parent_id, Some(u.root.id));
    assert_eq!(e.svc.get_node(u.id, x).await.unwrap().trashed_at, None);
    // Restoring p does not touch the already restored child.
    let r = e.svc.restore(&u.caller, p.id, None).await.unwrap();
    assert_eq!(r.parent_id, Some(u.root.id));
    assert_eq!(
        e.svc.get_node(u.id, child.id).await.unwrap().parent_id,
        Some(u.root.id)
    );

    // Original parent gone (purged): `original_parent_id` points at a missing node.
    let q = e.folder(&u, p.id, "q").await;
    e.svc.trash_node(&u.caller, q.id, None).await.unwrap();
    {
        // Re-hang the trashed q under the root so that purging p does not take it along.
        let mut tx = e.db.begin_write().await.unwrap();
        let n = tagdrive_db::nodes::get(&mut tx, &q.id.to_string())
            .await
            .unwrap()
            .unwrap();
        tagdrive_db::nodes::update_meta(
            &mut tx,
            &n.id,
            &u.root.id.to_string(),
            &n.name,
            &n.name_key,
            None,
            n.updated_at,
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
    }
    e.svc.trash_node(&u.caller, p.id, None).await.unwrap();
    e.svc.purge(&u.caller, p.id).await.unwrap();
    assert_code(e.svc.get_node(u.id, p.id).await, "not_found");
    let r = e.svc.restore(&u.caller, q.id, None).await.unwrap();
    assert_eq!((r.parent_id, r.original_parent_id), (Some(u.root.id), None));
}

#[tokio::test]
async fn ac10_restore_keeps_labels() {
    let e = env().await;
    let u = e.user("alice").await;
    let l = e
        .svc
        .create_label(
            &u.caller,
            &CreateLabel {
                name: "keep".into(),
                color: None,
            },
        )
        .await
        .unwrap();
    let d = e.folder(&u, u.root.id, "d").await;
    let f = e.file(&u, d.id, "f", 1, 1).await;
    e.svc.assign_label(&u.caller, d.id, l.id).await.unwrap();
    e.svc.assign_label(&u.caller, f, l.id).await.unwrap();
    e.svc.trash_node(&u.caller, d.id, None).await.unwrap();
    assert_eq!(
        e.svc.get_node(u.id, f).await.unwrap().labels,
        [l.id],
        "labels kept in trash"
    );
    let view = e
        .svc
        .label_view(u.id, &[l.id], Default::default(), None, 10)
        .await
        .unwrap();
    assert!(
        view.items.is_empty(),
        "trashed nodes are excluded from views"
    );
    let r = e.svc.restore(&u.caller, d.id, None).await.unwrap();
    assert_eq!(r.labels, [l.id]);
    assert_eq!(e.svc.get_node(u.id, f).await.unwrap().labels, [l.id]);
    let view = e
        .svc
        .label_view(u.id, &[l.id], Default::default(), None, 10)
        .await
        .unwrap();
    assert_eq!(view.items.len(), 2);
}

#[tokio::test]
async fn ac10_purge_parent_with_nested_trash_root() {
    let e = env().await;
    let u = e.user("alice").await;
    let p = e.folder(&u, u.root.id, "p").await;
    let a = e.file(&u, p.id, "a", 10, 1).await;
    let nested = e.folder(&u, p.id, "nested").await;
    let b = e.file(&u, nested.id, "b", 20, 2).await;
    let keep = e.file(&u, u.root.id, "keep", 5, 2).await; // shares block 2 with b
    e.svc.trash_node(&u.caller, nested.id, None).await.unwrap();
    e.svc.trash_node(&u.caller, p.id, None).await.unwrap();
    assert_eq!(
        e.svc.list_trash(u.id, None, 10).await.unwrap().items.len(),
        2
    );
    assert_eq!(e.used(&u).await, 35);
    let cursor = e.svc.cursor(u.id).await.unwrap();

    let n = e.svc.purge(&u.caller, p.id).await.unwrap();
    assert_eq!(n, 4, "p, a, nested, b");
    for id in [p.id, a, nested.id, b] {
        assert_code(e.svc.get_node(u.id, id).await, "not_found");
    }
    assert!(e
        .svc
        .list_trash(u.id, None, 10)
        .await
        .unwrap()
        .items
        .is_empty());
    assert_eq!(e.used(&u).await, 5);
    assert!(e.svc.get_node(u.id, keep).await.is_ok());
    let kinds = e.kinds_since(&u, &cursor).await;
    assert_eq!(kinds.len(), 4);
    assert!(kinds.iter().all(|(k, _)| *k == ChangeKind::NodeDeleted));
    let names: std::collections::BTreeSet<_> = kinds.into_iter().map(|(_, n)| n).collect();
    assert_eq!(
        names,
        ["a", "b", "nested", "p"]
            .map(String::from)
            .into_iter()
            .collect()
    );
    let mut c = e.db.read().await.unwrap();
    for h in [1u8, 2] {
        assert!(tagdrive_db::gc::get(&mut c, &[h; 32])
            .await
            .unwrap()
            .is_some());
    }
    assert_eq!(
        tagdrive_db::users::compute_used(&mut c, &u.id.to_string())
            .await
            .unwrap(),
        5
    );
}

#[tokio::test]
async fn ac10_retention_purge() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;
    let old = e.file(&u, u.root.id, "old", 7, 1).await;
    let bob_old = e.folder(&v, v.root.id, "bob-old").await;
    e.svc.trash_node(&u.caller, old, None).await.unwrap();
    e.svc.trash_node(&v.caller, bob_old.id, None).await.unwrap();
    e.clock.advance_ms(20 * DAY);
    let young = e.folder(&u, u.root.id, "young").await;
    e.svc.trash_node(&u.caller, young.id, None).await.unwrap();

    let now = e.clock_now();
    assert_eq!(
        e.svc.purge_expired(now).await.unwrap(),
        0,
        "nothing older than 30 days yet"
    );
    e.clock.advance_ms(10 * DAY + 1);
    e.notified.0.lock().unwrap().clear();
    assert_eq!(e.svc.purge_expired(e.clock_now()).await.unwrap(), 2);
    assert_code(e.svc.get_node(u.id, old).await, "not_found");
    assert_code(e.svc.get_node(v.id, bob_old.id).await, "not_found");
    assert!(e.svc.get_node(u.id, young.id).await.is_ok());
    assert_eq!(e.used(&u).await, 0);
    let notified = e.notified.0.lock().unwrap().clone();
    assert!(notified.contains(&u.id.to_string()) && notified.contains(&v.id.to_string()));
    let ev = e.feed(&u).await;
    let last = ev.last().unwrap();
    assert_eq!(
        (last.kind, last.origin.as_deref()),
        (ChangeKind::NodeDeleted, None)
    );
    e.clock.advance_ms(20 * DAY);
    assert_eq!(e.svc.purge_expired(e.clock_now()).await.unwrap(), 1);
}
