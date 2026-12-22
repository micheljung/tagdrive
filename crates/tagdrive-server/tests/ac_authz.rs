//! `ac_authz_matrix` (M4a part): block, file, upload-session and node routes — another user's resource → 404
//! (indistinguishable from missing), unauthenticated → 401, cookie without CSRF headers → 403.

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

    // Unauthenticated → 401 on every route.
    let mut all: Vec<(Method, String)> = foreign
        .iter()
        .map(|(m, p, _, _)| (m.clone(), p.clone()))
        .collect();
    all.extend([
        (Method::GET, "/nodes/root".to_owned()),
        (Method::POST, "/blocks/check".to_owned()),
        (Method::PUT, format!("/blocks/{lh}")),
    ]);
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
