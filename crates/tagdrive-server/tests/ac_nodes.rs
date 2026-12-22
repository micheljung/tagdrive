//! AC7 (folder/file CRUD over HTTP, single parent, cycles, trashed parents), AC11 (name conflicts, invalid names)
//! and AC20 (412 on stale `If-Match`).

mod common;

use common::{expect_error, Bind, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tagdrive_core::api::{
    CreateFolder, CreateUpload, NodeKind, NodeSnapshot, OnConflict, UpdateNode,
};
use tagdrive_testkit::Target;

fn etag(r: &reqwest::Response) -> String {
    r.headers()
        .get("etag")
        .expect("ETag header")
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn ac07_folder_file_crud_single_parent() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    assert_eq!(a.root.parent_id, None);
    assert_eq!(a.root.kind, NodeKind::Folder);
    assert_eq!(a.api.root().await.unwrap().id, a.root.id, "root is stable");

    // Create (201 + ETag) and read back.
    let r = a
        .api
        .create_folder_raw(
            &CreateFolder {
                parent_id: a.root.id,
                name: "Docs".into(),
                on_conflict: OnConflict::Reject,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let tag = etag(&r);
    let docs: NodeSnapshot = r.json().await.unwrap();
    assert_eq!(tag, format!("\"{}\"", docs.version));
    assert_eq!(docs.parent_id, Some(a.root.id));
    let photos = a.mkdir(a.root.id, "Photos").await;
    let f = a.upload(docs.id, "a.txt", 1000, 1).await;
    assert_eq!(f.kind, NodeKind::File);
    let r = a
        .api
        .request(Method::GET, &format!("/nodes/{}", f.id))
        .send()
        .await
        .unwrap();
    assert_eq!(etag(&r), format!("\"{}\"", f.version));

    // Rename, move, rename + move.
    let r = a.api.rename(docs.id, "Documents").await.unwrap();
    assert_eq!(
        (r.name.as_str(), r.version),
        ("Documents", docs.version + 1)
    );
    let moved = a.api.move_node(f.id, photos.id).await.unwrap();
    assert_eq!(moved.parent_id, Some(photos.id));
    assert!(a.names(docs.id).await.is_empty());
    assert_eq!(a.names(photos.id).await, ["a.txt"]);
    let path: Vec<String> = a
        .api
        .path(f.id)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(path, ["", "Photos", "a.txt"]);
    let both = a
        .api
        .update_node(
            docs.id,
            &UpdateNode {
                name: Some("Archive".into()),
                parent_id: Some(photos.id),
                on_conflict: OnConflict::Reject,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        (both.name.as_str(), both.parent_id),
        ("Archive", Some(photos.id))
    );
    // Children are paged by name key.
    for n in ["c", "B", "a", "d"] {
        a.mkdir(a.root.id, n).await;
    }
    let p1 = a.api.children_page(a.root.id, None, Some(3)).await.unwrap();
    let names: Vec<_> = p1.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["a", "B", "c"]);
    let p2 = a
        .api
        .children_page(a.root.id, p1.next.as_deref(), Some(3))
        .await
        .unwrap();
    let names: Vec<_> = p2.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["d", "Photos"]);
    assert_eq!(p2.next, None);
    // Children of a file → 409 not_a_folder; garbage cursor → 400.
    let r = a
        .api
        .request(Method::GET, &format!("/nodes/{}/children", f.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "not_a_folder").await;
    let r = a
        .api
        .request(
            Method::GET,
            &format!("/nodes/{}/children?cursor=!!", a.root.id),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_cursor").await;

    // Trash: hidden from children, still addressable, listed in /tree.
    let t = a.api.trash_node(photos.id).await.unwrap();
    assert_eq!(t.trash_root_id, Some(photos.id));
    assert!(!a.names(a.root.id).await.contains(&"Photos".to_owned()));
    let inner = a.api.node(f.id).await.unwrap();
    assert_eq!(inner.trash_root_id, Some(photos.id));
    let tree = a.api.tree().await.unwrap();
    assert_eq!(tree.len(), 8, "root, Photos, Archive, a.txt, a, B, c, d");
    assert!(tree.windows(2).all(|w| w[0].id < w[1].id), "ordered by id");
    assert!(tree.iter().any(|n| n.id == f.id && n.trashed_at.is_some()));
    // /tree paging returns the same set.
    let mut paged = Vec::new();
    let mut cur: Option<String> = None;
    loop {
        let p = a.api.tree_page(cur.as_deref(), Some(2)).await.unwrap();
        paged.extend(p.items);
        match p.next {
            Some(n) => cur = Some(n),
            None => break,
        }
    }
    assert_eq!(paged, tree);

    // Root is immovable and undeletable.
    let r = a
        .api
        .update_node_raw(
            a.root.id,
            &UpdateNode {
                name: Some("x".into()),
                ..UpdateNode::default()
            },
            None,
        )
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "root_immutable").await;
    let r = a
        .api
        .request(Method::DELETE, &format!("/nodes/{}", a.root.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "root_immutable").await;

    // Exactly one root (parent_id NULL) per user; every other node has a parent.
    assert_eq!(
        srv.scalar_i64(
            "SELECT COUNT(*) FROM nodes WHERE owner_id = ? AND parent_id IS NULL",
            &[Bind::S(&a.id)]
        )
        .await,
        1
    );
    srv.finish();
}

#[tokio::test]
async fn ac07_create_folder_idempotent() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let req = CreateFolder {
        parent_id: a.root.id,
        name: "Once".into(),
        on_conflict: OnConflict::Reject,
    };
    let r1 = a.api.create_folder_raw(&req, Some("key-1")).await.unwrap();
    assert_eq!(r1.status(), StatusCode::CREATED);
    let n1: NodeSnapshot = r1.json().await.unwrap();
    let r2 = a.api.create_folder_raw(&req, Some("key-1")).await.unwrap();
    assert_eq!(r2.status(), StatusCode::CREATED, "replay");
    let n2: NodeSnapshot = r2.json().await.unwrap();
    assert_eq!(n1, n2);
    assert_eq!(a.names(a.root.id).await, ["Once"]);
    let other = CreateFolder {
        name: "Other".into(),
        ..req.clone()
    };
    let r = a
        .api
        .create_folder_raw(&other, Some("key-1"))
        .await
        .unwrap();
    expect_error(
        r,
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
    )
    .await;
    srv.finish();
}

#[tokio::test]
async fn ac07_move_cycle_rejected() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let x = a.mkdir(a.root.id, "x").await;
    let y = a.mkdir(x.id, "y").await;
    let z = a.mkdir(y.id, "z").await;
    for target in [x.id, y.id, z.id] {
        let r = a
            .api
            .update_node_raw(
                x.id,
                &UpdateNode {
                    parent_id: Some(target),
                    ..UpdateNode::default()
                },
                None,
            )
            .await
            .unwrap();
        expect_error(r, StatusCode::CONFLICT, "cycle").await;
    }
    // Moving into a file → not_a_folder.
    let f = a.upload(a.root.id, "f", 10, 2).await;
    let r = a
        .api
        .update_node_raw(
            z.id,
            &UpdateNode {
                parent_id: Some(f.id),
                ..UpdateNode::default()
            },
            None,
        )
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "not_a_folder").await;
    // The tree is unchanged.
    assert_eq!(a.api.node(x.id).await.unwrap().parent_id, Some(a.root.id));
    // A legal move up works.
    assert_eq!(
        a.api.move_node(z.id, a.root.id).await.unwrap().parent_id,
        Some(a.root.id)
    );
    srv.finish();
}

#[tokio::test]
async fn ac07_trashed_parent_rejected() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let t = a.mkdir(a.root.id, "t").await;
    let sub = a.mkdir(t.id, "sub").await;
    let live = a.mkdir(a.root.id, "live").await;
    a.api.trash_node(t.id).await.unwrap();
    for parent in [t.id, sub.id] {
        let r = a
            .api
            .create_folder_raw(
                &CreateFolder {
                    parent_id: parent,
                    name: "n".into(),
                    on_conflict: OnConflict::Reject,
                },
                None,
            )
            .await
            .unwrap();
        expect_error(r, StatusCode::CONFLICT, "parent_trashed").await;
        let r = a
            .api
            .update_node_raw(
                live.id,
                &UpdateNode {
                    parent_id: Some(parent),
                    ..UpdateNode::default()
                },
                None,
            )
            .await
            .unwrap();
        expect_error(r, StatusCode::CONFLICT, "parent_trashed").await;
        let dir = tagdrive_testkit::temp_dir();
        let p = common::drive::random_file(dir.path(), "f", 100, 3);
        let err = a
            .api
            .upload_file(&Target::new_file(parent, "f"), &p)
            .await
            .unwrap_err();
        assert_eq!(
            (err.status, err.code.as_deref()),
            (Some(409), Some("parent_trashed"))
        );
        let r = a
            .api
            .request(Method::POST, "/uploads")
            .json(&CreateUpload {
                parent_id: Some(parent),
                name: Some("u".into()),
                size: 1,
                on_conflict: OnConflict::Reject,
                target_node_id: None,
                base_revision_id: None,
                client_mtime: None,
            })
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::CONFLICT, "parent_trashed").await;
    }
    // Renaming a trashed node → node_trashed; deleting it again → node_trashed.
    let r = a
        .api
        .update_node_raw(
            sub.id,
            &UpdateNode {
                name: Some("x".into()),
                ..UpdateNode::default()
            },
            None,
        )
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "node_trashed").await;
    let r = a
        .api
        .request(Method::DELETE, &format!("/nodes/{}", t.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "node_trashed").await;
    srv.finish();
}

#[tokio::test]
async fn ac11_name_conflict_policy() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let create = |name: &str, on_conflict| CreateFolder {
        parent_id: a.root.id,
        name: name.into(),
        on_conflict,
    };
    let docs = a.mkdir(a.root.id, "Docs").await;
    // Case-insensitive (default case fold) conflict → 409 with the existing id.
    let r = a
        .api
        .create_folder_raw(&create("DOCS", OnConflict::Reject), None)
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::CONFLICT, "name_conflict").await;
    assert_eq!(body["details"]["existing_id"], json!(docs.id));
    // on_conflict=rename → numbered suffixes.
    for want in ["docs (1)", "docs (2)"] {
        let r = a
            .api
            .create_folder_raw(&create("docs", OnConflict::Rename), None)
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
        let n: NodeSnapshot = r.json().await.unwrap();
        assert_eq!(n.name, want);
    }
    // Files: suffix before the extension; dotfiles keep the whole name as stem.
    a.upload(a.root.id, "report.pdf", 10, 4).await;
    let dir = tagdrive_testkit::temp_dir();
    let p = common::drive::random_file(dir.path(), "f", 10, 5);
    let err = a
        .api
        .upload_file(&Target::new_file(a.root.id, "Report.PDF"), &p)
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("name_conflict"));
    let (r, _) = a
        .api
        .upload_file(
            &Target::New {
                parent: a.root.id,
                name: "report.pdf".into(),
                on_conflict: OnConflict::Rename,
            },
            &p,
        )
        .await
        .unwrap();
    assert_eq!(r.node.name, "report (1).pdf");
    a.mkdir(a.root.id, ".bashrc").await;
    let n: NodeSnapshot = a
        .api
        .create_folder_raw(&create(".bashrc", OnConflict::Rename), None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(n.name, ".bashrc (1)");
    // NFC: decomposed input is stored composed and conflicts with the composed form.
    let cafe = a.mkdir(a.root.id, "cafe\u{301}").await;
    assert_eq!(cafe.name, "caf\u{e9}");
    let r = a
        .api
        .create_folder_raw(&create("CAF\u{c9}", OnConflict::Reject), None)
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "name_conflict").await;
    // Rename and move into a taken name → 409; with rename policy → suffix.
    let other = a.mkdir(a.root.id, "other").await;
    let r = a
        .api
        .update_node_raw(
            other.id,
            &UpdateNode {
                name: Some("docs".into()),
                ..UpdateNode::default()
            },
            None,
        )
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "name_conflict").await;
    let renamed = a
        .api
        .update_node(
            other.id,
            &UpdateNode {
                name: Some("docs".into()),
                parent_id: None,
                on_conflict: OnConflict::Rename,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "docs (3)");
    // Case-only rename of the node itself is allowed.
    assert_eq!(a.api.rename(docs.id, "DOCS").await.unwrap().name, "DOCS");
    let inner = a.mkdir(other.id, "x").await;
    let sibling = a.mkdir(a.root.id, "X").await;
    let r = a
        .api
        .update_node_raw(
            sibling.id,
            &UpdateNode {
                parent_id: Some(other.id),
                ..UpdateNode::default()
            },
            None,
        )
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::CONFLICT, "name_conflict").await;
    assert_eq!(body["details"]["existing_id"], json!(inner.id));
    // A trashed sibling does not block the name.
    a.api.trash_node(inner.id).await.unwrap();
    assert_eq!(
        a.api.move_node(sibling.id, other.id).await.unwrap().name,
        "X"
    );
    srv.finish();
}

#[tokio::test]
async fn ac11_invalid_names() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let folder = a.mkdir(a.root.id, "ok").await;
    let long = "a".repeat(256);
    let long_utf8 = "\u{e9}".repeat(128); // 256 bytes
    let invalid: Vec<&str> = vec![
        "",
        ".",
        "..",
        "a/b",
        "/",
        "nul\u{0}",
        "tab\t",
        "nl\n",
        "\u{1f}",
        "del\u{7f}",
        &long,
        &long_utf8,
    ];
    for name in &invalid {
        let r = a
            .api
            .request(Method::POST, "/folders")
            .json(&json!({"parent_id": a.root.id, "name": name}))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").await;
        let r = a
            .api
            .request(Method::PATCH, &format!("/nodes/{}", folder.id))
            .json(&json!({ "name": name }))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").await;
        let r = a
            .api
            .request(Method::POST, "/files")
            .json(&json!({"parent_id": a.root.id, "name": name, "blocks": []}))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").await;
    }
    // 255 bytes is fine.
    let max = "b".repeat(255);
    assert_eq!(a.mkdir(a.root.id, &max).await.name, max);
    // Nothing invalid was stored.
    let names = a.names(a.root.id).await;
    assert_eq!(names.len(), 2, "{names:?}");
    // Malformed JSON / wrong types → 422 invalid_request; unknown node id → 404.
    let r = a
        .api
        .request(Method::POST, "/folders")
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_request").await;
    let r = a
        .api
        .request(Method::PATCH, "/nodes/not-a-uuid")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    srv.finish();
}

#[tokio::test]
async fn ac20_if_match_412() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let n = a.mkdir(a.root.id, "n").await;
    let rename = |name: &str| UpdateNode {
        name: Some(name.into()),
        ..UpdateNode::default()
    };
    // Matching version → 200 with the new ETag.
    let r = a
        .api
        .update_node_raw(n.id, &rename("n1"), Some(n.version))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let tag = etag(&r);
    let n1: NodeSnapshot = r.json().await.unwrap();
    assert_eq!(n1.version, n.version + 1);
    assert_eq!(tag, format!("\"{}\"", n1.version));
    // Stale version → 412 with the current version; nothing changes.
    let r = a
        .api
        .update_node_raw(n.id, &rename("n2"), Some(n.version))
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::PRECONDITION_FAILED, "precondition_failed").await;
    assert_eq!(body["details"]["current_version"], json!(n1.version));
    assert_eq!(a.api.node(n.id).await.unwrap().name, "n1");
    // The ETag value is accepted verbatim; unquoted and `*` too.
    let r = a
        .api
        .request(Method::PATCH, &format!("/nodes/{}", n.id))
        .header("if-match", &tag)
        .json(&rename("n2"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    let r = a
        .api
        .request(Method::PATCH, &format!("/nodes/{}", n.id))
        .header("if-match", v["version"].to_string())
        .json(&rename("n3"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = a
        .api
        .request(Method::PATCH, &format!("/nodes/{}", n.id))
        .header("if-match", "*")
        .json(&rename("n4"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = a
        .api
        .request(Method::PATCH, &format!("/nodes/{}", n.id))
        .header("if-match", "\"abc\"")
        .json(&rename("n5"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_if_match").await;
    // Without If-Match: last writer wins.
    assert_eq!(a.api.rename(n.id, "n6").await.unwrap().name, "n6");
    // DELETE honours If-Match as well.
    let r = a
        .api
        .request(Method::DELETE, &format!("/nodes/{}", n.id))
        .header("if-match", "\"1\"")
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::PRECONDITION_FAILED, "precondition_failed").await;
    let cur = a.api.node(n.id).await.unwrap();
    let r = a
        .api
        .request(Method::DELETE, &format!("/nodes/{}", n.id))
        .header("if-match", format!("\"{}\"", cur.version))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    srv.finish();
}
