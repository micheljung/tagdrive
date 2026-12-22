//! Service-level node tests: AC7 (tree CRUD, single parent, cycles, trashed parents) and AC11
//! (name conflicts, invalid names). HTTP-level variants live in `ac_nodes.rs` (M4b).

mod svc_support;

use svc_support::{assert_code, env};
use tagdrive_core::api::{CreateFolder, NodeKind, OnConflict, UpdateNode};
use tagdrive_core::NodeId;

fn mv(parent: NodeId) -> UpdateNode {
    UpdateNode {
        parent_id: Some(parent),
        ..UpdateNode::default()
    }
}

fn rename(name: &str) -> UpdateNode {
    UpdateNode {
        name: Some(name.into()),
        ..UpdateNode::default()
    }
}

#[tokio::test]
async fn ac07_folder_file_crud_single_parent() {
    let e = env().await;
    let u = e.user("alice").await;
    assert_eq!(u.root.parent_id, None);
    assert_eq!(
        e.svc.ensure_root(u.id).await.unwrap().id,
        u.root.id,
        "root is stable"
    );

    let docs = e.folder(&u, u.root.id, "Docs").await;
    let photos = e.folder(&u, u.root.id, "Photos").await;
    assert_eq!(docs.parent_id, Some(u.root.id));
    assert_eq!(docs.kind, NodeKind::Folder);
    let f = e.file(&u, docs.id, "a.txt", 10, 1).await;

    // Rename, then move; each node always has exactly one parent.
    let r = e
        .svc
        .update_node(&u.caller, docs.id, &rename("Documents"), None)
        .await
        .unwrap();
    assert_eq!(r.name, "Documents");
    assert_eq!(r.version, docs.version + 1);
    let moved = e
        .svc
        .update_node(&u.caller, f, &mv(photos.id), None)
        .await
        .unwrap();
    assert_eq!(moved.parent_id, Some(photos.id));
    assert!(e.children_names(&u, docs.id).await.is_empty());
    assert_eq!(e.children_names(&u, photos.id).await, ["a.txt"]);
    let path: Vec<_> = e
        .svc
        .path(u.id, f)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(path, ["", "Photos", "a.txt"]);

    // Rename + move in one call.
    let both = UpdateNode {
        name: Some("Archive".into()),
        parent_id: Some(photos.id),
        on_conflict: OnConflict::Reject,
    };
    let a = e
        .svc
        .update_node(&u.caller, docs.id, &both, None)
        .await
        .unwrap();
    assert_eq!((a.name.as_str(), a.parent_id), ("Archive", Some(photos.id)));

    // Trash hides the node from listings.
    e.svc.trash_node(&u.caller, f, None).await.unwrap();
    assert_eq!(e.children_names(&u, photos.id).await, ["Archive"]);

    // Root is immovable/undeletable/unrenamable.
    assert_code(
        e.svc.trash_node(&u.caller, u.root.id, None).await,
        "root_immutable",
    );
    assert_code(
        e.svc
            .update_node(&u.caller, u.root.id, &rename("x"), None)
            .await,
        "root_immutable",
    );
    assert_code(
        e.svc
            .update_node(&u.caller, u.root.id, &mv(photos.id), None)
            .await,
        "root_immutable",
    );

    // Cannot create below a file.
    let f2 = e.file(&u, u.root.id, "b.txt", 1, 2).await;
    let req = CreateFolder {
        parent_id: f2,
        name: "x".into(),
        on_conflict: OnConflict::Reject,
    };
    assert_code(
        e.svc.create_folder(&u.caller, &req, None).await,
        "not_a_folder",
    );
}

#[tokio::test]
async fn ac07_move_cycle_rejected() {
    let e = env().await;
    let u = e.user("alice").await;
    let a = e.folder(&u, u.root.id, "a").await;
    let b = e.folder(&u, a.id, "b").await;
    let c = e.folder(&u, b.id, "c").await;
    assert_code(
        e.svc.update_node(&u.caller, a.id, &mv(c.id), None).await,
        "cycle",
    );
    assert_code(
        e.svc.update_node(&u.caller, a.id, &mv(b.id), None).await,
        "cycle",
    );
    assert_code(
        e.svc.update_node(&u.caller, a.id, &mv(a.id), None).await,
        "cycle",
    );
    // Moving the descendant up is fine.
    e.svc
        .update_node(&u.caller, c.id, &mv(u.root.id), None)
        .await
        .unwrap();
    e.svc
        .update_node(&u.caller, a.id, &mv(c.id), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn ac07_trashed_parent_rejected() {
    let e = env().await;
    let u = e.user("alice").await;
    let t = e.folder(&u, u.root.id, "t").await;
    let inner = e.folder(&u, t.id, "inner").await;
    let x = e.folder(&u, u.root.id, "x").await;
    e.svc.trash_node(&u.caller, t.id, None).await.unwrap();

    let req = CreateFolder {
        parent_id: t.id,
        name: "n".into(),
        on_conflict: OnConflict::Reject,
    };
    assert_code(
        e.svc.create_folder(&u.caller, &req, None).await,
        "parent_trashed",
    );
    let req = CreateFolder {
        parent_id: inner.id,
        name: "n".into(),
        on_conflict: OnConflict::Reject,
    };
    assert_code(
        e.svc.create_folder(&u.caller, &req, None).await,
        "parent_trashed",
    );
    assert_code(
        e.svc.update_node(&u.caller, x.id, &mv(t.id), None).await,
        "parent_trashed",
    );
    assert_code(
        e.svc
            .update_node(&u.caller, x.id, &mv(inner.id), None)
            .await,
        "parent_trashed",
    );
    // A trashed node itself cannot be renamed/moved/trashed again.
    assert_code(
        e.svc
            .update_node(&u.caller, inner.id, &rename("y"), None)
            .await,
        "node_trashed",
    );
    assert_code(
        e.svc.trash_node(&u.caller, t.id, None).await,
        "node_trashed",
    );
}

#[tokio::test]
async fn ac07_if_match_and_foreign_nodes() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;
    let a = e.folder(&u, u.root.id, "a").await;
    assert_code(
        e.svc
            .update_node(&u.caller, a.id, &rename("b"), Some(a.version + 5))
            .await,
        "precondition_failed",
    );
    let ok = e
        .svc
        .update_node(&u.caller, a.id, &rename("b"), Some(a.version))
        .await
        .unwrap();
    assert_code(
        e.svc.trash_node(&u.caller, a.id, Some(a.version)).await,
        "precondition_failed",
    );

    // Bob sees Alice's nodes as missing, everywhere.
    assert_code(e.svc.get_node(v.id, a.id).await, "not_found");
    assert_code(e.svc.children(v.id, u.root.id, None, 10).await, "not_found");
    assert_code(e.svc.path(v.id, a.id).await, "not_found");
    assert_code(
        e.svc.update_node(&v.caller, a.id, &rename("z"), None).await,
        "not_found",
    );
    assert_code(
        e.svc
            .update_node(&v.caller, v.root.id, &mv(a.id), None)
            .await,
        "root_immutable",
    );
    let own = e.folder(&v, v.root.id, "own").await;
    assert_code(
        e.svc.update_node(&v.caller, own.id, &mv(a.id), None).await,
        "not_found",
    );
    let req = CreateFolder {
        parent_id: u.root.id,
        name: "n".into(),
        on_conflict: OnConflict::Reject,
    };
    assert_code(
        e.svc.create_folder(&v.caller, &req, None).await,
        "not_found",
    );
    assert_code(e.svc.trash_node(&v.caller, a.id, None).await, "not_found");
    assert_code(e.svc.get_node(u.id, NodeId::new()).await, "not_found");
    assert_eq!(e.svc.get_node(u.id, a.id).await.unwrap(), ok);
}

#[tokio::test]
async fn ac07_children_paging() {
    let e = env().await;
    let u = e.user("alice").await;
    for i in 0..7 {
        e.folder(&u, u.root.id, &format!("f{i}")).await;
    }
    let mut names = Vec::new();
    let mut after = None;
    loop {
        let p = e
            .svc
            .children(u.id, u.root.id, after.as_deref(), 3)
            .await
            .unwrap();
        assert!(p.items.len() <= 3);
        names.extend(p.items.into_iter().map(|n| n.name));
        match p.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(names, ["f0", "f1", "f2", "f3", "f4", "f5", "f6"]);
    assert_code(
        e.svc.children(u.id, u.root.id, Some("garbage!"), 3).await,
        "invalid_cursor",
    );
}

#[tokio::test]
async fn ac11_name_conflict_policy() {
    let e = env().await;
    let u = e.user("alice").await;
    let mk = |name: &str, on_conflict| CreateFolder {
        parent_id: u.root.id,
        name: name.into(),
        on_conflict,
    };
    let first = e.folder(&u, u.root.id, "Straße.d").await;
    // Case-fold collisions (ß → ss) are conflicts.
    let err = e
        .svc
        .create_folder(&u.caller, &mk("STRASSE.d", OnConflict::Reject), None)
        .await;
    match err {
        Err(tagdrive_server::service::ServiceError::NameConflict { existing_id }) => {
            assert_eq!(existing_id, Some(first.id.to_string()));
        }
        other => panic!("expected name_conflict, got {other:?}"),
    }
    let r1 = e
        .svc
        .create_folder(&u.caller, &mk("strasse.d", OnConflict::Rename), None)
        .await
        .unwrap();
    assert_eq!(r1.name, "strasse (1).d");
    let r2 = e
        .svc
        .create_folder(&u.caller, &mk("Straße.d", OnConflict::Rename), None)
        .await
        .unwrap();
    assert_eq!(r2.name, "Straße (2).d");

    // Stored name is NFC (e + U+0301 → é), and NFC/NFD forms collide.
    let nfd = e.folder(&u, u.root.id, "Cafe\u{301}").await;
    assert_eq!(nfd.name, "Caf\u{e9}");
    assert_code(
        e.svc
            .create_folder(&u.caller, &mk("caf\u{e9}", OnConflict::Reject), None)
            .await,
        "name_conflict",
    );

    // Rename / move into a taken name.
    let other = e.folder(&u, u.root.id, "other").await;
    let ren = UpdateNode {
        name: Some("OTHER".into()),
        ..UpdateNode::default()
    };
    assert_code(
        e.svc.update_node(&u.caller, first.id, &ren, None).await,
        "name_conflict",
    );
    let ren = UpdateNode {
        name: Some("OTHER".into()),
        on_conflict: OnConflict::Rename,
        ..UpdateNode::default()
    };
    assert_eq!(
        e.svc
            .update_node(&u.caller, first.id, &ren, None)
            .await
            .unwrap()
            .name,
        "OTHER (1)"
    );
    // Case-only rename of a node onto itself is not a conflict.
    let ren = UpdateNode {
        name: Some("Other".into()),
        ..UpdateNode::default()
    };
    assert_eq!(
        e.svc
            .update_node(&u.caller, other.id, &ren, None)
            .await
            .unwrap()
            .name,
        "Other"
    );
    let sub = e.folder(&u, other.id, "x").await;
    e.folder(&u, u.root.id, "x").await;
    assert_code(
        e.svc
            .update_node(&u.caller, sub.id, &mv(u.root.id), None)
            .await,
        "name_conflict",
    );
    let m = UpdateNode {
        parent_id: Some(u.root.id),
        on_conflict: OnConflict::Rename,
        ..UpdateNode::default()
    };
    assert_eq!(
        e.svc
            .update_node(&u.caller, sub.id, &m, None)
            .await
            .unwrap()
            .name,
        "x (1)"
    );

    // Trashed nodes don't take part in name uniqueness.
    let gone = e.folder(&u, u.root.id, "gone").await;
    e.svc.trash_node(&u.caller, gone.id, None).await.unwrap();
    e.folder(&u, u.root.id, "GONE").await;
}

#[tokio::test]
async fn ac11_invalid_names() {
    let e = env().await;
    let u = e.user("alice").await;
    let a = e.folder(&u, u.root.id, "a").await;
    let long = "x".repeat(256);
    for bad in [
        "",
        ".",
        "..",
        "a/b",
        "a\0b",
        "a\u{1}b",
        "a\u{1f}",
        "a\u{7f}",
        long.as_str(),
    ] {
        let req = CreateFolder {
            parent_id: u.root.id,
            name: bad.into(),
            on_conflict: OnConflict::Rename,
        };
        assert_code(
            e.svc.create_folder(&u.caller, &req, None).await,
            "invalid_name",
        );
        assert_code(
            e.svc.update_node(&u.caller, a.id, &rename(bad), None).await,
            "invalid_name",
        );
    }
    let ok = "y".repeat(255);
    e.folder(&u, u.root.id, &ok).await;
    // Suffixing a 255-byte name keeps it within the limit.
    let req = CreateFolder {
        parent_id: u.root.id,
        name: ok.clone(),
        on_conflict: OnConflict::Rename,
    };
    let r = e.svc.create_folder(&u.caller, &req, None).await.unwrap();
    assert!(r.name.len() <= 255 && r.name.ends_with(" (1)"));
}
