//! AC10 end-to-end over HTTP: trash, list, restore (auto-suffix, parent gone, labels kept), purge incl. nested
//! trash roots (usage, GC, one `node.deleted` each), empty trash, retention purge with the test clock. Every test
//! ends with `fsck`.

mod common;

use std::collections::BTreeSet;

use common::{expect_error, Bind, TestServer, DAY_MS, HOUR_MS};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tagdrive_core::api::{ChangeKind, Deleted, NodeSnapshot, Page};
use tagdrive_core::NodeId;

#[tokio::test]
async fn ac10_trash_list_restore_empty() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let d = a.mkdir(a.root.id, "d").await;
    let sub = a.mkdir(d.id, "sub").await;
    let f = a.upload(sub.id, "f", 1000, 1).await;
    let g = a.upload(a.root.id, "g", 1000, 2).await;

    // DELETE /nodes/{id} → trashed root snapshot; subtree hidden from listings.
    let r = a
        .api
        .request(Method::DELETE, &format!("/nodes/{}", d.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let t: NodeSnapshot = r.json().await.unwrap();
    assert_eq!(t.trash_root_id, Some(d.id));
    assert_eq!(t.original_parent_id, Some(a.root.id));
    assert!(t.trashed_at.is_some());
    assert_eq!(a.names(a.root.id).await, ["g"]);
    // The name is free again while trashed.
    let d2 = a.mkdir(a.root.id, "d").await;
    // Descendants are trashed with the root (not listed as trash roots).
    assert_eq!(a.api.node(f.id).await.unwrap().trash_root_id, Some(d.id));
    a.api.trash_node(g.id).await.unwrap();
    let trash = a.api.trash().await.unwrap();
    let ids: Vec<NodeId> = trash.iter().map(|n| n.id).collect();
    assert_eq!(ids, [d.id, g.id], "trash roots ordered by trash time");
    let p: Page<NodeSnapshot> = a
        .api
        .request(Method::GET, "/trash?limit=1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p.items.len(), 1);
    assert!(p.next.is_some());

    // Restoring a non-root → 409 not_trash_root (+ root id); a live node → 409 node_not_trashed.
    let r = a.api.restore_raw(sub.id, None).await.unwrap();
    let body = expect_error(r, StatusCode::CONFLICT, "not_trash_root").await;
    assert_eq!(body["details"]["trash_root_id"], d.id.to_string());
    let r = a.api.restore_raw(d2.id, None).await.unwrap();
    expect_error(r, StatusCode::CONFLICT, "node_not_trashed").await;
    let r = a
        .api
        .request(Method::DELETE, &format!("/trash/{}", d2.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "node_not_trashed").await;

    // Idempotent restore: replay returns the same body, no second restore.
    let r1 = a.api.restore_raw(g.id, Some("restore-g")).await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let g1: NodeSnapshot = r1.json().await.unwrap();
    assert_eq!((g1.parent_id, g1.trashed_at), (Some(a.root.id), None));
    let r2 = a.api.restore_raw(g.id, Some("restore-g")).await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.json::<NodeSnapshot>().await.unwrap(), g1);
    let r = a.api.restore_raw(d.id, Some("restore-g")).await.unwrap();
    expect_error(
        r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
    )
    .await;

    // Empty trash → {"deleted": n} counts every node of the subtree.
    let r = a
        .api
        .request(Method::DELETE, "/trash")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let del: Deleted = r.json().await.unwrap();
    assert_eq!(del.deleted, 3, "d, sub, f");
    assert!(a.api.trash().await.unwrap().is_empty());
    let r = a
        .api
        .request(Method::GET, &format!("/nodes/{}", f.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let mut names = a.names(a.root.id).await;
    names.sort();
    assert_eq!(names, ["d", "g"]);
    srv.finish();
}

#[tokio::test]
async fn ac10_restore_conflict_autosuffix() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let f = a.upload(a.root.id, "report.pdf", 100, 1).await;
    a.api.trash_node(f.id).await.unwrap();
    a.upload(a.root.id, "Report.pdf", 100, 2).await;
    let r = a.api.restore(f.id).await.unwrap();
    assert_eq!(r.name, "report (1).pdf");
    assert_eq!(r.parent_id, Some(a.root.id));
    srv.finish();
}

#[tokio::test]
async fn ac10_restore_parent_gone_goes_to_root() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let p = a.mkdir(a.root.id, "p").await;
    let child = a.mkdir(p.id, "child").await;
    let q = a.mkdir(p.id, "q").await;
    // child trashed first, then its parent: child stays its own trash root.
    a.api.trash_node(child.id).await.unwrap();
    a.api.trash_node(p.id).await.unwrap();
    // Parent trashed → restore goes to root.
    let r = a.api.restore(child.id).await.unwrap();
    assert_eq!(r.parent_id, Some(a.root.id));
    assert_eq!(r.trashed_at, None);
    let r = a.api.restore(p.id).await.unwrap();
    assert_eq!(r.parent_id, Some(a.root.id));
    assert_eq!(
        a.api.node(child.id).await.unwrap().parent_id,
        Some(a.root.id),
        "already restored child untouched"
    );
    // Parent gone (purged): q trashed under p, re-hung under root in the DB so purging p leaves it.
    a.api.trash_node(q.id).await.unwrap();
    srv.exec(
        "UPDATE nodes SET parent_id = ? WHERE id = ?",
        &[Bind::S(&a.root.id.to_string()), Bind::S(&q.id.to_string())],
    )
    .await;
    a.api.trash_node(p.id).await.unwrap();
    assert_eq!(a.api.purge(p.id).await.unwrap(), 1);
    let r = a.api.restore(q.id).await.unwrap();
    assert_eq!(
        (r.parent_id, r.original_parent_id, r.trashed_at),
        (Some(a.root.id), None, None),
        "parent gone"
    );
    srv.finish();
}

#[tokio::test]
async fn ac10_restore_keeps_labels() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let l = a.api.create_label("keep", None).await.unwrap();
    let d = a.mkdir(a.root.id, "d").await;
    let f = a.upload(d.id, "f", 100, 1).await;
    a.api.assign_label(d.id, l.id).await.unwrap();
    a.api.assign_label(f.id, l.id).await.unwrap();
    a.api.trash_node(d.id).await.unwrap();
    // Labels are kept while trashed but the view hides the nodes.
    assert_eq!(a.api.node(f.id).await.unwrap().labels, [l.id]);
    assert!(a
        .api
        .label_view(&[l.id], tagdrive_core::api::LabelViewMode::All)
        .await
        .unwrap()
        .is_empty());
    let r = a.api.restore(d.id).await.unwrap();
    assert_eq!(r.labels, [l.id]);
    assert_eq!(a.api.node(f.id).await.unwrap().labels, [l.id]);
    let view: BTreeSet<NodeId> = a
        .api
        .label_view(&[l.id], tagdrive_core::api::LabelViewMode::All)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(view, BTreeSet::from([d.id, f.id]));
    srv.finish();
}

#[tokio::test]
async fn ac10_purge_parent_with_nested_trash_root() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let p = a.mkdir(a.root.id, "p").await;
    let f1 = a.upload(p.id, "f1", 300_000, 1).await;
    let nested = a.mkdir(p.id, "nested").await;
    let f2 = a.upload(nested.id, "f2", 300_000, 2).await;
    let keep = a.upload(a.root.id, "keep", 300_000, 3).await;
    let before = a.api.me().await.unwrap().used_bytes;
    assert_eq!(before, 900_000);
    a.api.trash_node(nested.id).await.unwrap();
    a.api.trash_node(p.id).await.unwrap();
    let roots: Vec<NodeId> = a.api.trash().await.unwrap().iter().map(|n| n.id).collect();
    assert_eq!(roots, [nested.id, p.id], "nested root stays listed");
    assert_eq!(
        a.api.me().await.unwrap().used_bytes,
        before,
        "trash still counts"
    );
    let cursor = a.api.changes_cursor().await.unwrap();

    let r = a
        .api
        .request(Method::DELETE, &format!("/trash/{}", p.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let del: Deleted = r.json().await.unwrap();
    assert_eq!(del.deleted, 4, "p, f1, nested, f2");
    assert!(a.api.trash().await.unwrap().is_empty());
    assert_eq!(a.api.me().await.unwrap().used_bytes, 300_000);
    let events = a.api.changes(&cursor, None, 0).await.unwrap().events;
    assert!(events.iter().all(|e| e.kind == ChangeKind::NodeDeleted));
    let deleted: BTreeSet<NodeId> = events.iter().map(|e| e.node.as_ref().unwrap().id).collect();
    assert_eq!(events.len(), 4, "one node.deleted per node");
    assert_eq!(deleted, BTreeSet::from([p.id, f1.id, nested.id, f2.id]));
    // After the GC grace (and upload leases) the purged files' blocks are gone; the kept file still downloads.
    srv.advance_clock(7 * HOUR_MS).await;
    srv.maintenance().await;
    assert_eq!(
        srv.scalar_i64(
            "SELECT COUNT(*) FROM revisions WHERE node_id IN (?, ?)",
            &[Bind::S(&f1.id.to_string()), Bind::S(&f2.id.to_string())]
        )
        .await,
        0
    );
    let referenced = srv
        .count("SELECT COUNT(DISTINCT block_hash) FROM revision_blocks")
        .await;
    assert_eq!(srv.block_files() as i64, referenced);
    let (_, n) = a.api.download(keep.id, None).await.unwrap();
    assert_eq!(n, 300_000);
    srv.finish();
}

#[tokio::test]
async fn ac10_retention_purge() {
    // Tokens of users who were offline longer than auth.max_offline_days need a web login; keep them valid.
    let srv = TestServer::start_hooked(&[("AUTH__MAX_OFFLINE_DAYS", "365")]).await;
    let a = srv.user("alice").await;
    let old = a.upload(a.root.id, "old", 1000, 1).await;
    a.api.trash_node(old.id).await.unwrap();
    srv.advance_clock(20 * DAY_MS).await;
    let young = a.mkdir(a.root.id, "young").await;
    a.api.trash_node(young.id).await.unwrap();
    // 29 days after the first trash: nothing purged yet.
    srv.advance_clock(9 * DAY_MS).await;
    let rep: Value = srv.maintenance().await;
    assert_eq!(a.api.trash().await.unwrap().len(), 2, "{rep}");
    // Past 30 days (default retention): only the old root is purged.
    srv.advance_clock(DAY_MS + HOUR_MS).await;
    srv.maintenance().await;
    let left: Vec<NodeId> = a.api.trash().await.unwrap().iter().map(|n| n.id).collect();
    assert_eq!(left, [young.id]);
    assert_eq!(a.api.me().await.unwrap().used_bytes, 0);
    let r = a
        .api
        .request(Method::GET, &format!("/nodes/{}", old.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    srv.finish();
}
