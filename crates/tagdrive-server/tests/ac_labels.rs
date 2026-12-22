//! AC8 (label CRUD + assignment) and AC9 (label view semantics) over HTTP.

mod common;

use std::collections::BTreeSet;

use common::{expect_error, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::json;
use tagdrive_core::api::{LabelSnapshot, LabelViewMode, NodeSnapshot, Page, UpdateLabel};
use tagdrive_core::{LabelId, NodeId};
use tagdrive_testkit::DriveClient;

fn ids(nodes: &[NodeSnapshot]) -> BTreeSet<NodeId> {
    nodes.iter().map(|n| n.id).collect()
}

#[tokio::test]
async fn ac08_label_crud_and_assignment() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    // Create (201), list ordered by name, unique per user by name key.
    let r = a
        .api
        .request(Method::POST, "/labels")
        .json(&json!({"name": "Work", "color": "#FF0000"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let work: LabelSnapshot = r.json().await.unwrap();
    assert_eq!(work.color.as_deref(), Some("#ff0000"));
    let urgent = a.api.create_label("urgent", None).await.unwrap();
    let r = a
        .api
        .request(Method::POST, "/labels")
        .json(&json!({"name": "WORK"}))
        .send()
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::CONFLICT, "name_conflict").await;
    assert_eq!(body["details"]["existing_id"], json!(work.id));
    let r = a
        .api
        .request(Method::POST, "/labels")
        .json(&json!({"name": "x", "color": "red"}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_request").await;
    let r = a
        .api
        .request(Method::POST, "/labels")
        .json(&json!({"name": "a/b"}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").await;
    let names: Vec<_> = a
        .api
        .labels()
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.name)
        .collect();
    assert_eq!(names, ["urgent", "Work"]);
    // Another user may use the same name.
    let b = srv.user("bob").await;
    b.api.create_label("work", None).await.unwrap();

    // Rename / recolor / clear color.
    let w = a
        .api
        .update_label(
            work.id,
            &UpdateLabel {
                name: Some("Job".into()),
                color: Some(None),
            },
        )
        .await
        .unwrap();
    assert_eq!((w.name.as_str(), w.color.as_deref()), ("Job", None));
    let r = a
        .api
        .request(Method::PATCH, &format!("/labels/{}", urgent.id))
        .json(&json!({"name": "job"}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "name_conflict").await;

    // Assign to files and folders; several labels per node.
    let docs = a.mkdir(a.root.id, "docs").await;
    let f = a.upload(docs.id, "f.txt", 100, 1).await;
    let r = a
        .api
        .request(Method::POST, &format!("/nodes/{}/labels/{}", f.id, work.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers().contains_key("etag"));
    let n: NodeSnapshot = r.json().await.unwrap();
    assert_eq!(n.labels, [work.id]);
    assert_eq!(n.version, f.version + 1);
    let n = a.api.assign_label(f.id, urgent.id).await.unwrap();
    assert_eq!(n.labels.len(), 2);
    // Assigning again changes nothing (no version bump).
    let again = a.api.assign_label(f.id, urgent.id).await.unwrap();
    assert_eq!(again.version, n.version);
    let d = a
        .api
        .set_labels(docs.id, &[urgent.id, work.id, urgent.id])
        .await
        .unwrap();
    assert_eq!(d.labels.len(), 2);
    let d = a.api.set_labels(docs.id, &[work.id]).await.unwrap();
    assert_eq!(d.labels, [work.id]);
    let n = a.api.unassign_label(f.id, work.id).await.unwrap();
    assert_eq!(n.labels, [urgent.id]);
    // Foreign / unknown labels → 404 (no leak), and nothing changes.
    let foreign = b.api.create_label("secret", None).await.unwrap();
    let r = a
        .api
        .request(
            Method::POST,
            &format!("/nodes/{}/labels/{}", f.id, foreign.id),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let r = a
        .api
        .request(Method::PUT, &format!("/nodes/{}/labels", f.id))
        .json(&json!({"labels": [work.id, foreign.id]}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    assert_eq!(a.api.node(f.id).await.unwrap().labels, [urgent.id]);
    // Trashed nodes cannot be relabelled.
    let tmp = a.mkdir(a.root.id, "tmp").await;
    a.api.trash_node(tmp.id).await.unwrap();
    let r = a
        .api
        .request(
            Method::POST,
            &format!("/nodes/{}/labels/{}", tmp.id, work.id),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "node_trashed").await;

    // Deleting a label removes its assignments only (204).
    a.api.assign_label(f.id, work.id).await.unwrap();
    let r = a
        .api
        .request(Method::DELETE, &format!("/labels/{}", work.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(a.api.node(f.id).await.unwrap().labels, [urgent.id]);
    assert!(a.api.node(docs.id).await.unwrap().labels.is_empty());
    assert_eq!(a.names(docs.id).await, ["f.txt"]);
    let r = a
        .api
        .request(Method::DELETE, &format!("/labels/{}", work.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    assert_eq!(a.api.labels().await.unwrap().len(), 1);
    srv.finish();
}

/// Tree: root/{x (L1,L2), d1/{y (L1), d2/{z (L1,L2), w (L2)}}, t (L1,L2, trashed)}.
async fn fixture(a: &common::drive::User) -> (LabelId, LabelId, [NodeId; 4]) {
    let l1 = a.api.create_label("L1", None).await.unwrap().id;
    let l2 = a.api.create_label("L2", None).await.unwrap().id;
    let x = a.upload(a.root.id, "x", 10, 1).await.id;
    let d1 = a.mkdir(a.root.id, "d1").await.id;
    let y = a.upload(d1, "y", 10, 2).await.id;
    let d2 = a.mkdir(d1, "d2").await.id;
    let z = a.mkdir(d2, "z").await.id;
    let w = a.upload(d2, "w", 10, 3).await.id;
    let t = a.upload(a.root.id, "t", 10, 4).await.id;
    a.api.set_labels(x, &[l1, l2]).await.unwrap();
    a.api.set_labels(y, &[l1]).await.unwrap();
    a.api.set_labels(z, &[l1, l2]).await.unwrap();
    a.api.set_labels(w, &[l2]).await.unwrap();
    a.api.set_labels(t, &[l1, l2]).await.unwrap();
    a.api.trash_node(t).await.unwrap();
    (l1, l2, [x, y, z, w])
}

#[tokio::test]
async fn ac09_label_view_and_semantics() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let (l1, l2, [x, y, z, w]) = fixture(&a).await;
    let all = a
        .api
        .label_view(&[l1, l2], LabelViewMode::All)
        .await
        .unwrap();
    assert_eq!(
        ids(&all),
        BTreeSet::from([x, z]),
        "both labels, nested, live only"
    );
    assert!(all.windows(2).all(|p| p[0].id < p[1].id), "ordered by id");
    // Default mode is `all`.
    let p: Page<NodeSnapshot> = a
        .api
        .request(Method::GET, &format!("/labels/view?labels={l1},{l2}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ids(&p.items), BTreeSet::from([x, z]));
    let one = a.api.label_view(&[l1], LabelViewMode::All).await.unwrap();
    assert_eq!(ids(&one), BTreeSet::from([x, y, z]));
    // Paging.
    let p1: Page<NodeSnapshot> = a
        .api
        .request(Method::GET, &format!("/labels/view?labels={l1}&limit=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p1.items.len(), 2);
    let next = p1.next.expect("second page");
    let p2: Page<NodeSnapshot> = a
        .api
        .request(
            Method::GET,
            &format!("/labels/view?labels={l1}&limit=2&cursor={next}"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.next, None);
    let mut seen = ids(&p1.items);
    seen.extend(ids(&p2.items));
    assert_eq!(seen, BTreeSet::from([x, y, z]));
    // Trashing a folder hides its labelled descendants; restoring brings them back.
    let d1 = a.api.node(y).await.unwrap().parent_id.unwrap();
    a.api.trash_node(d1).await.unwrap();
    assert_eq!(
        ids(&a
            .api
            .label_view(&[l1, l2], LabelViewMode::All)
            .await
            .unwrap()),
        BTreeSet::from([x])
    );
    a.api.restore(d1).await.unwrap();
    assert_eq!(
        ids(&a
            .api
            .label_view(&[l1, l2], LabelViewMode::All)
            .await
            .unwrap()),
        BTreeSet::from([x, z])
    );
    let _ = w;
    // Foreign or unknown labels → 404; malformed → 404; empty → 422; bad mode → 400.
    let b = srv.user("bob").await;
    let foreign = b.api.create_label("L1", None).await.unwrap().id;
    for q in [
        format!("labels={l1},{foreign}"),
        format!("labels={}", LabelId::new()),
        "labels=nope".to_owned(),
    ] {
        let r = a
            .api
            .request(Method::GET, &format!("/labels/view?{q}"))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    }
    let r = a
        .api
        .request(Method::GET, "/labels/view?labels=")
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_request").await;
    let r = a
        .api
        .request(Method::GET, &format!("/labels/view?labels={l1}&mode=xor"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_query").await;
    // Bob's view of his own label is empty.
    assert!(b
        .api
        .label_view(&[foreign], LabelViewMode::Any)
        .await
        .unwrap()
        .is_empty());
    srv.finish();
}

#[tokio::test]
async fn ac09_label_view_or_mode() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let (l1, l2, [x, y, z, w]) = fixture(&a).await;
    let any = a
        .api
        .label_view(&[l1, l2], LabelViewMode::Any)
        .await
        .unwrap();
    assert_eq!(
        ids(&any),
        BTreeSet::from([x, y, z, w]),
        "union, trashed excluded"
    );
    assert_eq!(any.len(), 4, "no duplicates");
    let path = DriveClient::label_view_path(&[l2], LabelViewMode::Any);
    let p: Page<NodeSnapshot> = a
        .api
        .request(Method::GET, &path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ids(&p.items), BTreeSet::from([x, z, w]));
    // Unassigning updates the view immediately.
    a.api.unassign_label(w, l2).await.unwrap();
    assert_eq!(
        ids(&a
            .api
            .label_view(&[l1, l2], LabelViewMode::Any)
            .await
            .unwrap()),
        BTreeSet::from([x, y, z])
    );
    srv.finish();
}
