//! `ac_authz_matrix` over every `/api/v1` route: another user's resource → 404 (indistinguishable from missing),
//! unauthenticated → 401, session cookie without CSRF headers → 403 on every mutating route, bearer token on
//! session-only routes (tokens, admin) → 403; collection routes (tree, labels, trash, changes) are per-user.

mod common;

use common::drive::random_file;
use common::{plain, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState};
use tagdrive_testkit::{DataGen, Target};

/// (method, path, JSON body, extra headers).
type Route = (
    Method,
    String,
    Option<Value>,
    Vec<(&'static str, &'static str)>,
);

#[tokio::test]
async fn ac_authz_matrix() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 600_000, 100);
    let (f, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let (_, manifest) = a.api.manifest(f.node.id).await.unwrap();
    let h = manifest[0].hash;
    let leased = DataGen::new(101).bytes(1000);
    let lh = tagdrive_core::BlockHash::of(&leased);
    a.api.put_block(&lh, leased.clone()).await.unwrap();
    let up = a
        .api
        .create_upload(&CreateUpload {
            parent_id: Some(a.root.id),
            name: Some("u".into()),
            size: 10,
            on_conflict: OnConflict::Reject,
            target_node_id: None,
            base_revision_id: None,
            client_mtime: None,
        })
        .await
        .unwrap();
    let (root, node, rev, u) = (a.root.id, f.node.id, f.revision_id, up.id);
    let entries = json!([{"hash": h, "size": manifest[0].size}]);
    // M4b resources of A: a folder, a label, a trash root; and one folder of B.
    let folder = a.mkdir(a.root.id, "folder").await;
    let label = a.api.create_label("a-label", None).await.unwrap();
    a.api.assign_label(folder.id, label.id).await.unwrap();
    let trashed = a.mkdir(a.root.id, "trashed").await;
    a.api.trash_node(trashed.id).await.unwrap();
    let own = b.mkdir(b.root.id, "own").await;
    let (dir_id, l, t, own) = (folder.id, label.id, trashed.id, own.id);

    // (method, path, body, extra headers) of routes that address one of A's resources.
    let foreign: Vec<Route> = vec![
        (Method::GET, format!("/nodes/{root}"), None, vec![]),
        (Method::GET, format!("/nodes/{node}"), None, vec![]),
        (Method::GET, format!("/blocks/{h}"), None, vec![]),
        (Method::GET, format!("/blocks/{lh}"), None, vec![]),
        (Method::GET, format!("/files/{node}/manifest"), None, vec![]),
        (Method::GET, format!("/files/{node}/content"), None, vec![]),
        (
            Method::POST,
            format!("/files/{node}/revisions"),
            Some(json!({"base_revision_id": rev, "blocks": []})),
            vec![],
        ),
        (
            Method::POST,
            "/files".into(),
            Some(json!({"parent_id": root, "name": "x", "blocks": []})),
            vec![],
        ),
        (
            Method::POST,
            "/uploads".into(),
            Some(json!({"parent_id": root, "name": "x", "size": 1})),
            vec![],
        ),
        (
            Method::POST,
            "/uploads".into(),
            Some(json!({"target_node_id": node, "size": 1})),
            vec![],
        ),
        (Method::GET, format!("/uploads/{u}"), None, vec![]),
        (Method::HEAD, format!("/uploads/{u}"), None, vec![]),
        (
            Method::PATCH,
            format!("/uploads/{u}"),
            None,
            vec![("upload-offset", "0")],
        ),
        (Method::POST, format!("/uploads/{u}/complete"), None, vec![]),
        (Method::DELETE, format!("/uploads/{u}"), None, vec![]),
        // Nodes.
        (Method::GET, format!("/nodes/{root}/children"), None, vec![]),
        (Method::GET, format!("/nodes/{node}/path"), None, vec![]),
        (
            Method::PATCH,
            format!("/nodes/{dir_id}"),
            Some(json!({"name": "pwned"})),
            vec![],
        ),
        (
            Method::PATCH,
            format!("/nodes/{own}"),
            Some(json!({ "parent_id": root })),
            vec![],
        ),
        (Method::DELETE, format!("/nodes/{dir_id}"), None, vec![]),
        (
            Method::POST,
            "/folders".into(),
            Some(json!({"parent_id": root, "name": "x"})),
            vec![],
        ),
        // Labels.
        (
            Method::PATCH,
            format!("/labels/{l}"),
            Some(json!({"name": "pwned"})),
            vec![],
        ),
        (Method::DELETE, format!("/labels/{l}"), None, vec![]),
        (
            Method::GET,
            format!("/labels/view?labels={l}"),
            None,
            vec![],
        ),
        (
            Method::PUT,
            format!("/nodes/{dir_id}/labels"),
            Some(json!({"labels": []})),
            vec![],
        ),
        (
            Method::PUT,
            format!("/nodes/{own}/labels"),
            Some(json!({ "labels": [l] })),
            vec![],
        ),
        (
            Method::POST,
            format!("/nodes/{dir_id}/labels/{l}"),
            None,
            vec![],
        ),
        (
            Method::DELETE,
            format!("/nodes/{dir_id}/labels/{l}"),
            None,
            vec![],
        ),
        (
            Method::POST,
            format!("/nodes/{own}/labels/{l}"),
            None,
            vec![],
        ),
        // Trash.
        (Method::POST, format!("/trash/{t}/restore"), None, vec![]),
        (Method::DELETE, format!("/trash/{t}"), None, vec![]),
    ];
    for (m, p, body, headers) in &foreign {
        let mut rb = b.api.request(m.clone(), p);
        for (k, v) in headers {
            rb = rb.header(*k, *v);
        }
        rb = match body {
            Some(v) => rb.json(v),
            None if *m == Method::PATCH => rb.body(vec![1u8; 5]),
            None => rb,
        };
        let r = rb.send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{m} {p} as foreign user");
        if *m != Method::HEAD {
            let v: Value = r.json().await.unwrap();
            assert_eq!(v["error"], "not_found", "{m} {p}");
        }
    }
    // B committing A's hash without possession → missing_blocks (B's own root).
    let r = b
        .api
        .request(Method::POST, "/files")
        .json(&json!({"parent_id": b.root.id, "name": "x", "blocks": entries}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    // Nothing of A's changed.
    let s = a.api.upload_status(&u.to_string()).await.unwrap();
    assert_eq!((s.status, s.received_bytes), (UploadState::Receiving, 0));
    assert_eq!(
        a.api.node(node).await.unwrap().current_revision_id,
        Some(rev)
    );
    let fa = a.api.node(dir_id).await.unwrap();
    assert_eq!(
        (fa.name.as_str(), fa.trashed_at, fa.labels.clone()),
        ("folder", None, vec![l])
    );
    assert_eq!(a.api.labels().await.unwrap()[0].name, "a-label");
    assert!(a.api.node(t).await.unwrap().trashed_at.is_some());
    assert!(b.api.node(own).await.unwrap().labels.is_empty());

    // Collection routes are per-user: B sees and empties only his own data.
    let a_ids: std::collections::BTreeSet<_> = a
        .api
        .tree()
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert!(b
        .api
        .tree()
        .await
        .unwrap()
        .iter()
        .all(|n| !a_ids.contains(&n.id)));
    assert!(b.api.labels().await.unwrap().is_empty());
    assert!(b.api.trash().await.unwrap().is_empty());
    assert_eq!(b.api.empty_trash().await.unwrap(), 0);
    assert_eq!(a.api.trash().await.unwrap().len(), 1);
    let bc = b.api.changes_cursor().await.unwrap();
    a.mkdir(a.root.id, "after").await;
    assert!(b.api.changes(&bc, None, 0).await.unwrap().events.is_empty());

    // Unauthenticated → 401 on every route.
    let mut all: Vec<(Method, String)> = foreign
        .iter()
        .map(|(m, p, _, _)| (m.clone(), p.clone()))
        .collect();
    let session_only: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, "/tokens".into(), None),
        (Method::POST, "/tokens".into(), Some(json!({"name": "x"}))),
        (
            Method::DELETE,
            format!("/tokens/{}", tagdrive_core::NodeId::new()),
            None,
        ),
        (Method::GET, "/admin/users".into(), None),
        (
            Method::PATCH,
            format!("/admin/users/{}", a.id),
            Some(json!({"quota_bytes": 1})),
        ),
    ];
    all.extend([
        (Method::GET, "/nodes/root".to_owned()),
        (Method::POST, "/blocks/check".to_owned()),
        (Method::PUT, format!("/blocks/{lh}")),
        (Method::GET, "/me".to_owned()),
        (Method::GET, "/tree".to_owned()),
        (Method::GET, "/search".to_owned()),
        (Method::GET, "/labels".to_owned()),
        (Method::POST, "/labels".to_owned()),
        (Method::GET, "/trash".to_owned()),
        (Method::DELETE, "/trash".to_owned()),
        (Method::GET, "/changes/cursor".to_owned()),
        (Method::GET, "/changes?cursor=x".to_owned()),
    ]);
    all.extend(session_only.iter().map(|(m, p, _)| (m.clone(), p.clone())));
    for (m, p) in &all {
        let r = plain()
            .request(m.clone(), srv.url(&format!("/api/v1{p}")))
            .header("content-length", "0")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::UNAUTHORIZED,
            "{m} {p} unauthenticated"
        );
    }
    // Bearer token on session-only routes → 403 (alice is an admin; still forbidden).
    for (m, p, body) in &session_only {
        let mut rb = a.api.request(m.clone(), p);
        if let Some(v) = body {
            rb = rb.json(v);
        }
        let r = rb.send().await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{m} {p} with bearer");
    }
    // Session cookie without CSRF headers → 403 on every mutating route (before any handler runs).
    for (m, p) in all
        .iter()
        .filter(|(m, _)| !matches!(*m, Method::GET | Method::HEAD))
    {
        let r = b
            .browser
            .client
            .request(m.clone(), srv.url(&format!("/api/v1{p}")))
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "{m} {p} cookie without CSRF"
        );
    }
    // With CSRF headers a cookie session can use the drive routes.
    let r = b
        .browser
        .csrf(&srv, b.browser.client.post(srv.url("/api/v1/folders")))
        .json(&json!({"parent_id": b.root.id, "name": "via-cookie"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    // Session cookie without CSRF headers → 403 on mutating routes; with them it works.
    let r = b
        .browser
        .client
        .put(srv.url(&format!("/api/v1/blocks/{lh}")))
        .body(leased.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = b
        .browser
        .csrf(
            &srv,
            b.browser
                .client
                .put(srv.url(&format!("/api/v1/blocks/{lh}"))),
        )
        .body(leased)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    srv.finish();
}
