//! Service-level change feed (AC19) and idempotency tests.

mod svc_support;

use std::collections::BTreeMap;

use svc_support::{assert_code, env, Env, TestUser, DAY};
use tagdrive_core::api::{
    ChangeKind, CreateFolder, CreateLabel, NodeSnapshot, OnConflict, UpdateLabel, UpdateNode,
};
use tagdrive_core::NodeId;
use tagdrive_server::service::changes::encode_cursor;
use tagdrive_server::service::IdempotencyKey;

use ChangeKind::*;

fn folder_req(parent: NodeId, name: &str) -> CreateFolder {
    CreateFolder {
        parent_id: parent,
        name: name.into(),
        on_conflict: OnConflict::Reject,
    }
}

#[tokio::test]
async fn ac19_change_feed_all_kinds() {
    let e = env().await;
    let u = e.user("alice").await;
    let start = e.svc.cursor(u.id).await.unwrap();
    let svc = &e.svc;
    let c = &u.caller;

    let a = e.folder(&u, u.root.id, "a").await;
    let b = e.folder(&u, a.id, "b").await;
    svc.update_node(
        c,
        a.id,
        &UpdateNode {
            name: Some("a2".into()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    svc.update_node(
        c,
        b.id,
        &UpdateNode {
            parent_id: Some(u.root.id),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let l = svc
        .create_label(
            c,
            &CreateLabel {
                name: "l".into(),
                color: None,
            },
        )
        .await
        .unwrap();
    svc.update_label(
        c,
        l.id,
        &UpdateLabel {
            name: Some("l2".into()),
            color: None,
        },
    )
    .await
    .unwrap();
    svc.assign_label(c, b.id, l.id).await.unwrap();
    svc.unassign_label(c, b.id, l.id).await.unwrap();
    svc.delete_label(c, l.id).await.unwrap();
    svc.update_node(
        c,
        b.id,
        &UpdateNode {
            parent_id: Some(a.id),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    svc.trash_node(c, a.id, None).await.unwrap();
    svc.restore(c, a.id, None).await.unwrap();
    svc.trash_node(c, a.id, None).await.unwrap();
    svc.purge(c, a.id).await.unwrap();

    let page = svc.list_changes(u.id, &start, 1000).await.unwrap();
    assert!(!page.has_more);
    let got: Vec<(ChangeKind, String)> = page
        .events
        .iter()
        .map(|ev| {
            (
                ev.kind,
                ev.node
                    .as_ref()
                    .map(|n| n.name.clone())
                    .or(ev.label.as_ref().map(|l| l.name.clone()))
                    .unwrap(),
            )
        })
        .collect();
    let s = |k, n: &str| (k, n.to_owned());
    assert_eq!(
        got,
        [
            s(NodeCreated, "a"),
            s(NodeCreated, "b"),
            s(NodeUpdated, "a2"),
            s(NodeUpdated, "b"),
            s(LabelCreated, "l"),
            s(LabelUpdated, "l2"),
            s(NodeLabels, "b"),
            s(NodeLabels, "b"),
            s(LabelDeleted, "l2"),
            s(NodeUpdated, "b"),
            s(NodeTrashed, "a2"),
            s(NodeTrashed, "b"),
            s(NodeRestored, "a2"),
            s(NodeRestored, "b"),
            s(NodeTrashed, "a2"),
            s(NodeTrashed, "b"),
            s(NodeDeleted, "b"),
            s(NodeDeleted, "a2"),
        ]
    );
    // Strictly increasing seqs, origin recorded, full snapshots.
    assert!(page.events.windows(2).all(|w| w[0].seq + 1 == w[1].seq));
    assert!(page
        .events
        .iter()
        .all(|ev| ev.origin.as_deref() == Some("client-alice")));
    let labeled = &page.events[6];
    assert_eq!(labeled.node.as_ref().unwrap().labels, [l.id]);
    let trashed = &page.events[11];
    assert_eq!(trashed.node.as_ref().unwrap().trash_root_id, Some(a.id));
    // Cursor after the page is at the end.
    let rest = svc.list_changes(u.id, &page.cursor, 10).await.unwrap();
    assert!(rest.events.is_empty() && !rest.has_more);
    assert_eq!(rest.cursor, page.cursor);
    assert_eq!(svc.cursor(u.id).await.unwrap(), page.cursor);
    // The wire form uses the documented kind spellings.
    let json = serde_json::to_value(&page.events[0]).unwrap();
    assert_eq!(json["kind"], "node.created");
    assert_eq!(json["node"]["name"], "a");
}

#[tokio::test]
async fn ac19_feed_isolated_per_user() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;
    let cu = e.svc.cursor(u.id).await.unwrap();
    let cv = e.svc.cursor(v.id).await.unwrap();
    e.notified.0.lock().unwrap().clear();
    e.folder(&u, u.root.id, "x").await;
    e.folder(&u, u.root.id, "y").await;
    e.folder(&v, v.root.id, "z").await;
    assert_eq!(
        e.kinds_since(&u, &cu).await,
        [(NodeCreated, "x".into()), (NodeCreated, "y".into())]
    );
    assert_eq!(e.kinds_since(&v, &cv).await, [(NodeCreated, "z".into())]);
    // Per-user seqs: bob's feed is not affected by alice's activity.
    let bob = e.svc.list_changes(v.id, &cv, 10).await.unwrap();
    assert_eq!(bob.events[0].seq, 2, "bob: root created (1), z (2)");
    let n = e.notified.0.lock().unwrap().clone();
    assert_eq!(n, [u.id.to_string(), u.id.to_string(), v.id.to_string()]);
    // A cursor of another user that is "in the future" for this user is invalid.
    let ahead = e.svc.cursor(u.id).await.unwrap();
    assert_code(e.svc.list_changes(v.id, &ahead, 10).await, "invalid_cursor");
}

#[tokio::test]
async fn ac19_cursor_pagination_and_expiry() {
    let e = env().await;
    let u = e.user("alice").await;
    for i in 0..9 {
        e.folder(&u, u.root.id, &format!("f{i}")).await;
    }
    // 10 events (root + 9), paged by 4.
    let mut cursor = encode_cursor(0);
    let mut seqs = Vec::new();
    let mut pages = 0;
    loop {
        let p = e.svc.list_changes(u.id, &cursor, 4).await.unwrap();
        pages += 1;
        seqs.extend(p.events.iter().map(|ev| ev.seq));
        cursor = p.cursor;
        if !p.has_more {
            break;
        }
    }
    assert_eq!(seqs, (1..=10).collect::<Vec<_>>());
    assert_eq!(pages, 3);
    assert_code(
        e.svc.list_changes(u.id, "not-a-cursor", 4).await,
        "invalid_cursor",
    );

    // Retention: events older than 90 days are pruned; cursors before them expire.
    e.clock.advance_ms(91 * DAY);
    e.folder(&u, u.root.id, "late").await;
    let pruned = e.svc.prune_changes(e.clock_now()).await.unwrap();
    assert_eq!(pruned, 10);
    assert_code(
        e.svc.list_changes(u.id, &encode_cursor(0), 4).await,
        "cursor_expired",
    );
    assert_code(
        e.svc.list_changes(u.id, &encode_cursor(9), 4).await,
        "cursor_expired",
    );
    let ok = e.svc.list_changes(u.id, &cursor, 4).await.unwrap();
    assert_eq!(ok.events.len(), 1);
    assert_eq!(ok.events[0].node.as_ref().unwrap().name, "late");
    // All events pruned: only the head cursor stays valid.
    e.clock.advance_ms(91 * DAY);
    e.svc.prune_changes(e.clock_now()).await.unwrap();
    assert_code(e.svc.list_changes(u.id, &cursor, 4).await, "cursor_expired");
    let head = e.svc.cursor(u.id).await.unwrap();
    assert!(e
        .svc
        .list_changes(u.id, &head, 4)
        .await
        .unwrap()
        .events
        .is_empty());
}

/// Live tree plus trash roots (what a resyncing client lists), keyed by id.
async fn tree(e: &Env, u: &TestUser) -> BTreeMap<NodeId, NodeSnapshot> {
    let mut out = BTreeMap::new();
    let mut stack = vec![e.svc.get_node(u.id, u.root.id).await.unwrap()];
    for t in e.svc.list_trash(u.id, None, 1000).await.unwrap().items {
        stack.push(t);
    }
    while let Some(n) = stack.pop() {
        if n.kind == tagdrive_core::api::NodeKind::Folder && n.trashed_at.is_none() {
            stack.extend(e.svc.children(u.id, n.id, None, 1000).await.unwrap().items);
        }
        out.insert(n.id, n);
    }
    out
}

#[tokio::test]
async fn ac19_resync_converges() {
    let e = env().await;
    let u = e.user("alice").await;
    let a = e.folder(&u, u.root.id, "a").await;
    e.folder(&u, a.id, "keep").await;
    // Resync: cursor first, then list, then replay.
    let cursor = e.svc.cursor(u.id).await.unwrap();
    let mut mirror = tree(&e, &u).await;
    let b = e.folder(&u, a.id, "b").await;
    e.svc
        .update_node(
            &u.caller,
            b.id,
            &UpdateNode {
                parent_id: Some(u.root.id),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let c = e.folder(&u, u.root.id, "c").await;
    e.svc.trash_node(&u.caller, c.id, None).await.unwrap();
    e.svc.purge(&u.caller, c.id).await.unwrap();
    e.svc
        .update_node(
            &u.caller,
            a.id,
            &UpdateNode {
                name: Some("A!".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let page = e.svc.list_changes(u.id, &cursor, 1000).await.unwrap();
    for ev in page.events {
        let n = ev.node.expect("node events only");
        if ev.kind == NodeDeleted {
            mirror.remove(&n.id);
        } else {
            mirror.insert(n.id, n);
        }
    }
    assert_eq!(mirror, tree(&e, &u).await);
}

#[tokio::test]
async fn idempotent_create_folder_replay_and_reuse() {
    let e = env().await;
    let u = e.user("alice").await;
    let req = folder_req(u.root.id, "once");
    let key = IdempotencyKey::for_request("k-1", &req).unwrap();
    let first = e
        .svc
        .create_folder(&u.caller, &req, Some(&key))
        .await
        .unwrap();
    let cursor = e.svc.cursor(u.id).await.unwrap();
    let again = e
        .svc
        .create_folder(&u.caller, &req, Some(&key))
        .await
        .unwrap();
    assert_eq!(first, again, "replay returns the stored response");
    assert_eq!(e.children_names(&u, u.root.id).await, ["once"]);
    assert!(
        e.kinds_since(&u, &cursor).await.is_empty(),
        "replay emits no events"
    );

    let other = folder_req(u.root.id, "other");
    let reused = IdempotencyKey::for_request("k-1", &other).unwrap();
    assert_code(
        e.svc.create_folder(&u.caller, &other, Some(&reused)).await,
        "idempotency_key_reused",
    );
    // Keys are per user.
    let v = e.user("bob").await;
    let req_v = folder_req(v.root.id, "once");
    let key_v = IdempotencyKey::for_request("k-1", &req_v).unwrap();
    e.svc
        .create_folder(&v.caller, &req_v, Some(&key_v))
        .await
        .unwrap();
    // A failed request stores nothing: retrying after fixing the cause re-executes.
    let bad = folder_req(u.root.id, "once");
    let k2 = IdempotencyKey::for_request("k-2", &bad).unwrap();
    assert_code(
        e.svc.create_folder(&u.caller, &bad, Some(&k2)).await,
        "name_conflict",
    );
    e.svc.trash_node(&u.caller, first.id, None).await.unwrap();
    let created = e
        .svc
        .create_folder(&u.caller, &bad, Some(&k2))
        .await
        .unwrap();
    assert_ne!(created.id, first.id);
    // Same key on another route → reused.
    assert_code(
        e.svc.restore(&u.caller, first.id, Some(&k2)).await,
        "idempotency_key_reused",
    );
    // Retention prune removes old records.
    e.clock.advance_ms(DAY + 1);
    assert_eq!(e.svc.prune_idempotency(e.clock_now()).await.unwrap(), 3);
}

#[tokio::test]
async fn idempotent_restore_replay() {
    let e = env().await;
    let u = e.user("alice").await;
    let d = e.folder(&u, u.root.id, "d").await;
    e.svc.trash_node(&u.caller, d.id, None).await.unwrap();
    let key = IdempotencyKey::new("r-1", vec![1, 2, 3]).unwrap();
    let r1 = e.svc.restore(&u.caller, d.id, Some(&key)).await.unwrap();
    let r2 = e.svc.restore(&u.caller, d.id, Some(&key)).await.unwrap();
    assert_eq!(r1, r2);
    assert_code(
        e.svc.restore(&u.caller, d.id, None).await,
        "node_not_trashed",
    );
}
