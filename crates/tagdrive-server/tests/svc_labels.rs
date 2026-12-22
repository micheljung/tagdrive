//! Service-level label tests: AC8 (CRUD + assignment) and AC9 (label view all/any).

mod svc_support;

use std::collections::BTreeSet;

use svc_support::{assert_code, env};
use tagdrive_core::api::{CreateLabel, LabelViewMode, UpdateLabel};
use tagdrive_core::{LabelId, NodeId};

fn new_label(name: &str) -> CreateLabel {
    CreateLabel {
        name: name.into(),
        color: None,
    }
}

#[tokio::test]
async fn ac08_label_crud_and_assignment() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;

    let work = e
        .svc
        .create_label(
            &u.caller,
            &CreateLabel {
                name: "Work".into(),
                color: Some("#FF0000".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(work.color.as_deref(), Some("#ff0000"));
    let home = e
        .svc
        .create_label(&u.caller, &new_label("home"))
        .await
        .unwrap();
    assert_code(
        e.svc.create_label(&u.caller, &new_label("WORK")).await,
        "name_conflict",
    );
    assert_code(
        e.svc.create_label(&u.caller, &new_label("a/b")).await,
        "invalid_name",
    );
    assert_code(
        e.svc
            .create_label(
                &u.caller,
                &CreateLabel {
                    name: "c".into(),
                    color: Some("red".into()),
                },
            )
            .await,
        "invalid_request",
    );
    // Another user may use the same name.
    e.svc
        .create_label(&v.caller, &new_label("Work"))
        .await
        .unwrap();
    let names: Vec<_> = e
        .svc
        .list_labels(u.id)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.name)
        .collect();
    assert_eq!(names, ["home", "Work"]);

    // Rename / recolor / clear color.
    let upd = UpdateLabel {
        name: Some("Job".into()),
        color: Some(None),
    };
    let job = e.svc.update_label(&u.caller, work.id, &upd).await.unwrap();
    assert_eq!((job.name.as_str(), job.color.as_deref()), ("Job", None));
    let clash = UpdateLabel {
        name: Some("HOME".into()),
        color: None,
    };
    assert_code(
        e.svc.update_label(&u.caller, work.id, &clash).await,
        "name_conflict",
    );
    let case_only = UpdateLabel {
        name: Some("JOB".into()),
        color: None,
    };
    assert_eq!(
        e.svc
            .update_label(&u.caller, work.id, &case_only)
            .await
            .unwrap()
            .name,
        "JOB"
    );

    // Assign several labels to files and folders.
    let folder = e.folder(&u, u.root.id, "folder").await;
    let file = e.file(&u, folder.id, "f.txt", 3, 1).await;
    let n = e
        .svc
        .assign_label(&u.caller, folder.id, work.id)
        .await
        .unwrap();
    assert_eq!(n.labels, [work.id]);
    assert_eq!(n.version, folder.version + 1);
    let again = e
        .svc
        .assign_label(&u.caller, folder.id, work.id)
        .await
        .unwrap();
    assert_eq!(
        again.version, n.version,
        "no-op assignment does not bump the version"
    );
    let n = e
        .svc
        .assign_label(&u.caller, folder.id, home.id)
        .await
        .unwrap();
    assert_eq!(n.labels.len(), 2);
    let f = e
        .svc
        .set_labels(&u.caller, file, &[home.id, work.id, home.id])
        .await
        .unwrap();
    assert_eq!(
        f.labels.iter().collect::<BTreeSet<_>>(),
        [home.id, work.id].iter().collect()
    );
    let f = e
        .svc
        .unassign_label(&u.caller, file, home.id)
        .await
        .unwrap();
    assert_eq!(f.labels, [work.id]);
    let f = e.svc.set_labels(&u.caller, file, &[]).await.unwrap();
    assert!(f.labels.is_empty());

    // Foreign labels / nodes are not found.
    let bob_label = e
        .svc
        .create_label(&v.caller, &new_label("bobs"))
        .await
        .unwrap();
    assert_code(
        e.svc.assign_label(&u.caller, folder.id, bob_label.id).await,
        "not_found",
    );
    assert_code(
        e.svc
            .set_labels(&u.caller, folder.id, &[bob_label.id])
            .await,
        "not_found",
    );
    assert_code(
        e.svc.assign_label(&v.caller, folder.id, bob_label.id).await,
        "not_found",
    );
    assert_code(e.svc.get_label(v.id, work.id).await, "not_found");
    assert_code(
        e.svc.update_label(&v.caller, work.id, &case_only).await,
        "not_found",
    );
    assert_code(e.svc.delete_label(&v.caller, work.id).await, "not_found");
    assert_code(
        e.svc
            .assign_label(&u.caller, folder.id, LabelId::new())
            .await,
        "not_found",
    );
    assert_code(
        e.svc.assign_label(&u.caller, NodeId::new(), work.id).await,
        "not_found",
    );

    // Deleting a label removes assignments only.
    e.svc.delete_label(&u.caller, work.id).await.unwrap();
    let n = e.svc.get_node(u.id, folder.id).await.unwrap();
    assert_eq!(n.labels, [home.id]);
    assert_eq!(e.children_names(&u, u.root.id).await, ["folder"]);
    assert_code(e.svc.get_label(u.id, work.id).await, "not_found");

    // Trashed nodes cannot be relabeled.
    e.svc.trash_node(&u.caller, folder.id, None).await.unwrap();
    assert_code(
        e.svc.assign_label(&u.caller, file, home.id).await,
        "node_trashed",
    );
}

#[tokio::test]
async fn ac09_label_view_and_semantics() {
    let e = env().await;
    let u = e.user("alice").await;
    let v = e.user("bob").await;
    let a = e
        .svc
        .create_label(&u.caller, &new_label("a"))
        .await
        .unwrap();
    let b = e
        .svc
        .create_label(&u.caller, &new_label("b"))
        .await
        .unwrap();
    let deep = e.folder(&u, u.root.id, "x").await;
    let deeper = e.folder(&u, deep.id, "y").await;
    let n_ab1 = e.file(&u, deeper.id, "ab1", 1, 1).await;
    let n_ab2 = deep.id;
    let n_a = e.file(&u, u.root.id, "a-only", 1, 2).await;
    let n_b = e.file(&u, deeper.id, "b-only", 1, 3).await;
    let n_trashed = e.file(&u, deeper.id, "ab-trashed", 1, 4).await;
    for n in [n_ab1, n_ab2, n_trashed] {
        e.svc.set_labels(&u.caller, n, &[a.id, b.id]).await.unwrap();
    }
    e.svc.assign_label(&u.caller, n_a, a.id).await.unwrap();
    e.svc.assign_label(&u.caller, n_b, b.id).await.unwrap();
    e.svc.trash_node(&u.caller, n_trashed, None).await.unwrap();

    let ids = |p: tagdrive_server::service::Page<tagdrive_core::api::NodeSnapshot>| {
        p.items.into_iter().map(|n| n.id).collect::<BTreeSet<_>>()
    };
    let all = e
        .svc
        .label_view(u.id, &[a.id, b.id], LabelViewMode::All, None, 100)
        .await
        .unwrap();
    assert_eq!(ids(all), [n_ab1, n_ab2].into_iter().collect());
    let dup = e
        .svc
        .label_view(u.id, &[a.id, b.id, a.id], LabelViewMode::All, None, 100)
        .await
        .unwrap();
    assert_eq!(ids(dup), [n_ab1, n_ab2].into_iter().collect());
    let only_a = e
        .svc
        .label_view(u.id, &[a.id], LabelViewMode::All, None, 100)
        .await
        .unwrap();
    assert_eq!(ids(only_a), [n_ab1, n_ab2, n_a].into_iter().collect());

    // Foreign / unknown labels → not_found; empty set → invalid_request.
    let foreign = e
        .svc
        .create_label(&v.caller, &new_label("a"))
        .await
        .unwrap();
    assert_code(
        e.svc
            .label_view(u.id, &[a.id, foreign.id], LabelViewMode::All, None, 10)
            .await,
        "not_found",
    );
    assert_code(
        e.svc
            .label_view(v.id, &[a.id], LabelViewMode::Any, None, 10)
            .await,
        "not_found",
    );
    assert_code(
        e.svc
            .label_view(u.id, &[], LabelViewMode::Any, None, 10)
            .await,
        "invalid_request",
    );
    assert!(e
        .svc
        .label_view(v.id, &[foreign.id], LabelViewMode::Any, None, 10)
        .await
        .unwrap()
        .items
        .is_empty());
}

#[tokio::test]
async fn ac09_label_view_or_mode() {
    let e = env().await;
    let u = e.user("alice").await;
    let a = e
        .svc
        .create_label(&u.caller, &new_label("a"))
        .await
        .unwrap();
    let b = e
        .svc
        .create_label(&u.caller, &new_label("b"))
        .await
        .unwrap();
    let c = e
        .svc
        .create_label(&u.caller, &new_label("c"))
        .await
        .unwrap();
    let mut expect = BTreeSet::new();
    for i in 0..5u8 {
        let n = e.file(&u, u.root.id, &format!("f{i}"), 1, i).await;
        let l = if i % 2 == 0 { a.id } else { b.id };
        e.svc.assign_label(&u.caller, n, l).await.unwrap();
        expect.insert(n);
    }
    let lone = e.file(&u, u.root.id, "c-only", 1, 9).await;
    e.svc.assign_label(&u.caller, lone, c.id).await.unwrap();

    // Union over a and b, paged by 2.
    let mut got = BTreeSet::new();
    let mut after: Option<String> = None;
    loop {
        let p = e
            .svc
            .label_view(u.id, &[a.id, b.id], LabelViewMode::Any, after.as_deref(), 2)
            .await
            .unwrap();
        assert!(p.items.len() <= 2);
        got.extend(p.items.into_iter().map(|n| n.id));
        match p.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(got, expect);
    let all = e
        .svc
        .label_view(u.id, &[a.id, b.id], LabelViewMode::All, None, 100)
        .await
        .unwrap();
    assert!(all.items.is_empty());
}
