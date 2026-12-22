//! AC19 over HTTP: every mutation kind in order with `origin`, per-user isolation, pagination, cursor expiry
//! (410), long-poll (wake within 1 s, timeout → empty, no lost wake-up between query and wait, early exit on
//! shutdown) and the resync procedure (cursor → tree → replay) converging under concurrent mutations.

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use common::{expect_error, TestServer, DAY_MS};
use reqwest::{Method, StatusCode};
use tagdrive_core::api::{
    ChangeEvent, ChangeKind, LabelSnapshot, NodeSnapshot, OnConflict, UpdateLabel,
};
use tagdrive_core::{LabelId, NodeId};
use tagdrive_testkit::{DriveClient, Target};

/// All events after `cursor` (following `has_more`), plus the final cursor.
async fn drain(api: &DriveClient, cursor: &str) -> (Vec<ChangeEvent>, String) {
    let mut out = Vec::new();
    let mut c = cursor.to_owned();
    loop {
        let p = api.changes(&c, Some(1000), 0).await.unwrap();
        out.extend(p.events);
        c = p.cursor;
        if !p.has_more {
            return (out, c);
        }
    }
}

fn kinds(events: &[ChangeEvent]) -> Vec<&'static str> {
    events.iter().map(|e| e.kind.as_str()).collect()
}

#[tokio::test]
async fn ac19_change_feed_all_kinds() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let r = a
        .api
        .request(Method::GET, "/changes/cursor")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let cursor = r.json::<serde_json::Value>().await.unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        a.api
            .changes(&cursor, None, 0)
            .await
            .unwrap()
            .events
            .is_empty(),
        "cursor is positioned at the latest event"
    );
    let dir = tagdrive_testkit::temp_dir();
    let d = a.mkdir(a.root.id, "d").await; // node.created
    let f = a.upload(d.id, "f", 1000, 1).await; // node.created
    let p = common::drive::random_file(dir.path(), "v2", 2000, 2);
    a.api
        .upload_file(
            &Target::Revision {
                node: f.id,
                base: f.current_revision_id,
            },
            &p,
        )
        .await
        .unwrap(); // node.revision
    a.api.rename(d.id, "dir").await.unwrap(); // node.updated
    a.api.move_node(f.id, a.root.id).await.unwrap(); // node.updated
    let l = a.api.create_label("L", None).await.unwrap(); // label.created
    a.api.assign_label(f.id, l.id).await.unwrap(); // node.labels
    a.api.unassign_label(f.id, l.id).await.unwrap(); // node.labels
    a.api
        .update_label(
            l.id,
            &UpdateLabel {
                name: Some("L2".into()),
                color: None,
            },
        )
        .await
        .unwrap(); // label.updated
    a.api.assign_label(f.id, l.id).await.unwrap(); // node.labels
    a.api.delete_label(l.id).await.unwrap(); // label.deleted
    a.api.move_node(f.id, d.id).await.unwrap(); // node.updated
    a.api.trash_node(d.id).await.unwrap(); // node.trashed ×2
    a.api.restore(d.id).await.unwrap(); // node.restored ×2
    a.api.trash_node(d.id).await.unwrap(); // node.trashed ×2
    a.api.purge(d.id).await.unwrap(); // node.deleted ×2
    let noop = a.mkdir(a.root.id, "noop").await; // node.created
                                                 // No-op mutations emit nothing.
    let (_, end) = drain(&a.api, &cursor).await;
    a.api.rename(noop.id, "noop").await.unwrap();
    a.api.move_node(noop.id, a.root.id).await.unwrap();
    assert!(a
        .api
        .changes(&end, None, 0)
        .await
        .unwrap()
        .events
        .is_empty());

    let (events, _) = drain(&a.api, &cursor).await;
    assert_eq!(
        kinds(&events),
        [
            "node.created",
            "node.created",
            "node.revision",
            "node.updated",
            "node.updated",
            "label.created",
            "node.labels",
            "node.labels",
            "label.updated",
            "node.labels",
            "label.deleted",
            "node.updated",
            "node.trashed",
            "node.trashed",
            "node.restored",
            "node.restored",
            "node.trashed",
            "node.trashed",
            "node.deleted",
            "node.deleted",
            "node.created",
        ]
    );
    assert!(
        events.windows(2).all(|w| w[0].seq < w[1].seq),
        "strictly increasing seq"
    );
    assert!(
        events
            .iter()
            .all(|e| e.origin.as_deref() == Some("client-alice")),
        "origin = X-TagDrive-Client-Id"
    );
    // Snapshots: node events carry nodes, label events labels.
    for e in &events {
        let is_label = e.kind.as_str().starts_with("label.");
        assert_eq!(e.label.is_some(), is_label, "{e:?}");
        assert_eq!(e.node.is_some(), !is_label, "{e:?}");
    }
    assert_eq!(events[1].node.as_ref().unwrap().id, f.id);
    assert_eq!(events[3].node.as_ref().unwrap().name, "dir");
    assert_eq!(events[6].node.as_ref().unwrap().labels, [l.id]);
    assert_eq!(events[8].label.as_ref().unwrap().name, "L2");
    // Folder trash/restore: root first; purge: bottom-up.
    let ids = |r: std::ops::Range<usize>| -> Vec<NodeId> {
        events[r]
            .iter()
            .map(|e| e.node.as_ref().unwrap().id)
            .collect()
    };
    assert_eq!(ids(12..14), [d.id, f.id]);
    assert_eq!(ids(14..16), [d.id, f.id]);
    assert_eq!(ids(18..20), [f.id, d.id]);
    // Without a client id there is no origin.
    let anon = DriveClient::new(srv.base(), &a.token);
    let c = anon.changes_cursor().await.unwrap();
    anon.create_folder(a.root.id, "anon", OnConflict::Reject)
        .await
        .unwrap();
    let e = anon.changes(&c, None, 0).await.unwrap().events;
    assert_eq!((e.len(), e[0].origin.as_deref()), (1, None));
    srv.finish();
}

#[tokio::test]
async fn ac19_feed_isolated_per_user() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let ca = a.api.changes_cursor().await.unwrap();
    let cb = b.api.changes_cursor().await.unwrap();
    for i in 0..5 {
        a.mkdir(a.root.id, &format!("a{i}")).await;
    }
    a.api.create_label("secret", None).await.unwrap();
    b.mkdir(b.root.id, "b").await;
    let (ea, _) = drain(&a.api, &ca).await;
    let (eb, _) = drain(&b.api, &cb).await;
    assert_eq!(ea.len(), 6);
    assert_eq!(kinds(&eb), ["node.created"]);
    assert_eq!(eb[0].node.as_ref().unwrap().name, "b");
    // Bob's seq is per-user: Alice's (later) cursor is beyond Bob's feed → invalid for him.
    let (_, alice_end) = drain(&a.api, &ca).await;
    let r = b.api.changes_raw(&alice_end, None, 0).await.unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_cursor").await;
    srv.finish();
}

#[tokio::test]
async fn ac19_cursor_pagination_and_expiry() {
    // The clock jumps 91 days: keep the PAT valid (lifetime and offline window).
    let srv = TestServer::start_hooked(&[
        ("AUTH__MAX_OFFLINE_DAYS", "365"),
        ("AUTH__PAT_DEFAULT_DAYS", "365"),
    ])
    .await;
    let a = srv.user("alice").await;
    let start = a.api.changes_cursor().await.unwrap();
    for i in 0..5 {
        a.mkdir(a.root.id, &format!("n{i}")).await;
    }
    // limit=2 → 2 + 2 + 1, has_more on the first two pages.
    let p1 = a.api.changes(&start, Some(2), 0).await.unwrap();
    assert_eq!((p1.events.len(), p1.has_more), (2, true));
    let p2 = a.api.changes(&p1.cursor, Some(2), 0).await.unwrap();
    assert_eq!((p2.events.len(), p2.has_more), (2, true));
    let p3 = a.api.changes(&p2.cursor, Some(2), 0).await.unwrap();
    assert_eq!((p3.events.len(), p3.has_more), (1, false));
    let p4 = a.api.changes(&p3.cursor, Some(2), 0).await.unwrap();
    assert_eq!((p4.events.len(), p4.has_more), (0, false));
    assert_eq!(p4.cursor, p3.cursor, "empty page keeps the cursor");
    let seqs: Vec<i64> = [&p1, &p2, &p3]
        .iter()
        .flat_map(|p| p.events.iter().map(|e| e.seq))
        .collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    // limit above 1000 is clamped, not rejected.
    let big = a.api.changes(&start, Some(5000), 0).await.unwrap();
    assert_eq!(big.events.len(), 5);
    // Malformed / missing cursor → 400.
    for q in ["/changes?cursor=garbage", "/changes"] {
        let r = a.api.request(Method::GET, q).send().await.unwrap();
        expect_error(r, StatusCode::BAD_REQUEST, "invalid_cursor").await;
    }
    // Retention (90 d): old events pruned → the old cursor is gone (410), a fresh one works.
    srv.advance_clock(91 * DAY_MS).await;
    srv.maintenance().await;
    let r = a.api.changes_raw(&start, None, 0).await.unwrap();
    expect_error(r, StatusCode::GONE, "cursor_expired").await;
    let fresh = a.api.changes_cursor().await.unwrap();
    let r = a.api.changes_raw(&fresh, None, 0).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    a.mkdir(a.root.id, "later").await;
    assert_eq!(
        a.api.changes(&fresh, None, 0).await.unwrap().events.len(),
        1
    );
    srv.finish();
}

#[tokio::test]
async fn ac19_longpoll_wakes_and_times_out() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let cursor = a.api.changes_cursor().await.unwrap();
    // Timeout: empty page, same cursor, after ~wait.
    let t = Instant::now();
    let p = a.api.changes(&cursor, None, 1).await.unwrap();
    let waited = t.elapsed();
    assert!(p.events.is_empty());
    assert_eq!(p.cursor, cursor);
    assert!(
        waited >= Duration::from_millis(950) && waited < Duration::from_secs(5),
        "{waited:?}"
    );
    // Pending events return immediately even with wait.
    a.mkdir(a.root.id, "first").await;
    let t = Instant::now();
    let p = a.api.changes(&cursor, None, 30).await.unwrap();
    assert_eq!(p.events.len(), 1);
    assert!(t.elapsed() < Duration::from_secs(1));
    // Wake on a change committed while waiting: within 1 s of the commit.
    let cursor = p.cursor;
    let api = a.api.clone();
    let c = cursor.clone();
    let poll = tokio::spawn(async move {
        let p = api.changes(&c, None, 30).await.unwrap();
        (p, Instant::now())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!poll.is_finished(), "long-poll waits");
    let committed = Instant::now();
    a.mkdir(a.root.id, "second").await;
    let (p, woke) = poll.await.unwrap();
    assert_eq!(kinds(&p.events), ["node.created"]);
    assert!(woke.duration_since(committed) < Duration::from_secs(1));
    // Another user's change does not wake the poll.
    let b = srv.user("bob").await;
    let api = a.api.clone();
    let c = p.cursor.clone();
    let poll = tokio::spawn(async move { api.changes(&c, None, 1).await.unwrap() });
    b.mkdir(b.root.id, "bob's").await;
    assert!(poll.await.unwrap().events.is_empty());
    // wait above 30 is clamped (not rejected): returns as soon as an event exists.
    a.mkdir(a.root.id, "third").await;
    let p = a.api.changes(&p.cursor, None, 3600).await.unwrap();
    assert_eq!(p.events.len(), 1);
    srv.finish();
}

#[tokio::test]
async fn ac19_longpoll_no_lost_wakeup() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let cursor = a.api.changes_cursor().await.unwrap();
    // Pause the handler after its (empty) query, before it awaits the notification.
    srv.hook("changes_before_wait", "pause").await;
    let api = a.api.clone();
    let c = cursor.clone();
    let poll = tokio::spawn(async move { api.changes(&c, None, 20).await.unwrap() });
    srv.wait_reached("changes_before_wait", 1).await;
    // The change commits (and notifies) exactly in the window between query and wait.
    a.mkdir(a.root.id, "racy").await;
    srv.hook("changes_before_wait", "off").await;
    let t = Instant::now();
    let p = tokio::time::timeout(Duration::from_secs(5), poll)
        .await
        .expect("long-poll must not sleep through the change")
        .unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert_eq!(kinds(&p.events), ["node.created"]);
    assert_eq!(p.events[0].node.as_ref().unwrap().name, "racy");
    srv.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac19_longpoll_ends_on_shutdown() {
    let mut srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let cursor = a.api.changes_cursor().await.unwrap();
    let api = a.api.clone();
    let poll = tokio::spawn(async move { api.changes_raw(&cursor, None, 30).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = Instant::now();
    srv.proc.terminate(Duration::from_secs(20)).unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "graceful shutdown waited for the long-poll: {:?}",
        t.elapsed()
    );
    let r = poll.await.unwrap().unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let p: tagdrive_core::api::ChangesPage = r.json().await.unwrap();
    assert!(p.events.is_empty());
    srv.finish();
}

/// Client-side mirror built by the resync procedure.
#[derive(Default)]
struct Mirror {
    nodes: BTreeMap<NodeId, NodeSnapshot>,
    labels: BTreeMap<LabelId, LabelSnapshot>,
}

impl Mirror {
    fn apply(&mut self, e: &ChangeEvent) {
        match e.kind {
            ChangeKind::NodeDeleted => {
                self.nodes.remove(&e.node.as_ref().unwrap().id);
            }
            ChangeKind::LabelDeleted => {
                let id = e.label.as_ref().unwrap().id;
                self.labels.remove(&id);
                for n in self.nodes.values_mut() {
                    n.labels.retain(|l| *l != id);
                }
            }
            ChangeKind::LabelCreated | ChangeKind::LabelUpdated => {
                let l = e.label.clone().unwrap();
                self.labels.insert(l.id, l);
            }
            _ => {
                let n = e.node.clone().unwrap();
                self.nodes.insert(n.id, n);
            }
        }
    }
}

/// A mix of every mutation kind.
async fn mutate(api: DriveClient, root: NodeId, round: u32) {
    let d = api
        .create_folder(root, &format!("d{round}"), OnConflict::Rename)
        .await
        .unwrap();
    let e = api
        .create_folder(d.id, "e", OnConflict::Rename)
        .await
        .unwrap();
    let l = api.create_label(&format!("l{round}"), None).await.unwrap();
    api.assign_label(e.id, l.id).await.unwrap();
    api.rename(e.id, "e2").await.unwrap();
    if round.is_multiple_of(2) {
        api.delete_label(l.id).await.unwrap();
    }
    if round.is_multiple_of(3) {
        api.trash_node(d.id).await.unwrap();
    }
    if round % 3 == 1 {
        api.trash_node(d.id).await.unwrap();
        api.purge(d.id).await.unwrap();
    }
    if round.is_multiple_of(4) {
        api.move_node(e.id, root).await.ok();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac19_resync_converges() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    for i in 0..10 {
        mutate(a.api.clone(), a.root.id, i).await;
    }
    // Mutations keep running while the client resyncs.
    let bg = {
        let api = a.api.clone();
        let root = a.root.id;
        tokio::spawn(async move {
            for i in 10..30 {
                mutate(api.clone(), root, i).await;
            }
        })
    };
    // 1. cursor first, 2. page /tree (small pages), 3. replay /changes from the cursor.
    let cursor = a.api.changes_cursor().await.unwrap();
    let mut m = Mirror::default();
    let mut page_cursor: Option<String> = None;
    loop {
        let p = a
            .api
            .tree_page(page_cursor.as_deref(), Some(3))
            .await
            .unwrap();
        for n in p.items {
            m.nodes.insert(n.id, n);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        match p.next {
            Some(c) => page_cursor = Some(c),
            None => break,
        }
    }
    for l in a.api.labels().await.unwrap() {
        m.labels.insert(l.id, l);
    }
    let mut c = cursor;
    loop {
        let finished = bg.is_finished();
        let (events, next) = drain(&a.api, &c).await;
        for e in &events {
            m.apply(e);
        }
        c = next;
        if finished {
            break;
        }
        // Keep following the feed with long-polls until the writer is done.
        let p = a.api.changes(&c, None, 1).await.unwrap();
        for e in &p.events {
            m.apply(e);
        }
        c = p.cursor;
    }
    bg.await.unwrap();
    let (events, _) = drain(&a.api, &c).await;
    for e in &events {
        m.apply(e);
    }
    let server: BTreeMap<NodeId, NodeSnapshot> = a
        .api
        .tree()
        .await
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n))
        .collect();
    let labels: BTreeMap<LabelId, LabelSnapshot> = a
        .api
        .labels()
        .await
        .unwrap()
        .into_iter()
        .map(|l| (l.id, l))
        .collect();
    assert!(server.len() > 30, "{}", server.len());
    assert_eq!(m.nodes, server, "mirror equals the server tree");
    assert_eq!(m.labels, labels);
    srv.finish();
}
