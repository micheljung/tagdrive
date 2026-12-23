//! `GET /search` over HTTP: terms (substring, all must match, case folding), type and label filters,
//! `modified_after`, both sort orders with keyset paging, ancestors, owner isolation, trash, bad parameters, 401.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::drive::User;
use common::{expect_error, plain, TestServer};
use reqwest::{Method, StatusCode};
use tagdrive_core::api::SearchPage;
use tagdrive_core::name::name_key;
use tagdrive_core::{LabelId, NodeId};

/// One page of `GET /search?<query>` (must succeed).
async fn search(u: &User, query: &str) -> SearchPage {
    let r = u
        .api
        .request(Method::GET, &format!("/search?{query}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "search?{query}");
    r.json().await.unwrap()
}

/// Names of a single (unpaged) search, in response order.
async fn names(u: &User, query: &str) -> Vec<String> {
    let p = search(u, query).await;
    assert_eq!(p.next, None, "search?{query} fits one page");
    p.items.into_iter().map(|n| n.name).collect()
}

/// Ids of every page of `GET /search?<query>&limit=<limit>`, in response order.
async fn all_pages(u: &User, query: &str, limit: u32) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let c = cursor.map(|c| format!("&cursor={c}")).unwrap_or_default();
        let p = search(u, &format!("{query}&limit={limit}{c}")).await;
        assert!(p.items.len() <= limit as usize);
        out.extend(p.items.iter().map(|n| n.id));
        match p.next {
            Some(n) => cursor = Some(n),
            None => return out,
        }
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn sorted(mut v: Vec<String>) -> BTreeSet<String> {
    v.sort();
    v.into_iter().collect()
}

/// Tree: root/{Projects/{Straße Plan.pdf, photo.JPG, sub/{song.mp3, backup.tar.gz, .png}}, notes.txt, STRASSE/,
/// 100%_done.txt, strasse old.txt (trashed)}.
struct Fixture {
    projects: NodeId,
    sub: NodeId,
    plan: NodeId,
    song: NodeId,
}

async fn fixture(a: &User) -> Fixture {
    let root = a.root.id;
    let projects = a.mkdir(root, "Projects").await.id;
    let plan = a.upload(projects, "Straße Plan.pdf", 10, 1).await.id;
    a.upload(projects, "photo.JPG", 10, 2).await;
    let sub = a.mkdir(projects, "sub").await.id;
    let song = a.upload(sub, "song.mp3", 10, 3).await.id;
    a.upload(sub, "backup.tar.gz", 10, 4).await;
    a.upload(sub, ".png", 10, 5).await;
    a.upload(root, "notes.txt", 10, 6).await;
    a.mkdir(root, "STRASSE").await;
    a.upload(root, "100%_done.txt", 10, 7).await;
    let old = a.upload(root, "strasse old.txt", 10, 8).await.id;
    a.api.trash_node(old).await.unwrap();
    Fixture {
        projects,
        sub,
        plan,
        song,
    }
}

#[tokio::test]
async fn ac_search_terms_types_and_ancestors() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let f = fixture(&a).await;

    // No filter: every live node except the root, ordered by name key.
    let all = names(&a, "").await;
    assert_eq!(
        sorted(all.clone()),
        set(&[
            "Projects",
            "Straße Plan.pdf",
            "photo.JPG",
            "sub",
            "song.mp3",
            "backup.tar.gz",
            ".png",
            "notes.txt",
            "STRASSE",
            "100%_done.txt",
        ]),
        "root and trashed nodes excluded"
    );
    let keys: Vec<String> = all.iter().map(|n| name_key(n)).collect();
    assert!(
        keys.windows(2).all(|w| w[0] <= w[1]),
        "by name key: {all:?}"
    );

    // Case folding (ß ↔ ss) in both directions; the trashed "strasse old.txt" never matches.
    let strasse = set(&["Straße Plan.pdf", "STRASSE"]);
    assert_eq!(sorted(names(&a, "q=STRASSE").await), strasse);
    assert_eq!(sorted(names(&a, "q=stra%C3%9Fe").await), strasse);
    // All terms must match (any order, any whitespace); substrings count.
    assert_eq!(
        names(&a, "q=plan%20%20STRA%C3%9F").await,
        ["Straße Plan.pdf"]
    );
    assert_eq!(names(&a, "q=pdf+plan").await, ["Straße Plan.pdf"]);
    assert!(names(&a, "q=plan+song").await.is_empty());
    // `%` and `_` are literal (no LIKE).
    assert_eq!(names(&a, "q=%25_").await, ["100%_done.txt"]);
    assert!(names(&a, "q=s%25").await.is_empty());
    // Whitespace only = no term filter.
    assert_eq!(names(&a, "q=%20%20").await.len(), all.len());

    // Type filters (extensions compared case-insensitively; a bare ".png" has no extension).
    assert_eq!(
        sorted(names(&a, "type=folder").await),
        set(&["Projects", "sub", "STRASSE"])
    );
    assert_eq!(names(&a, "type=file").await.len(), 7);
    assert_eq!(names(&a, "type=image").await, ["photo.JPG"]);
    assert_eq!(names(&a, "type=audio").await, ["song.mp3"]);
    assert_eq!(names(&a, "type=archive").await, ["backup.tar.gz"]);
    assert_eq!(
        sorted(names(&a, "type=document").await),
        set(&["Straße Plan.pdf", "notes.txt", "100%_done.txt"])
    );
    assert!(names(&a, "type=video").await.is_empty());
    assert_eq!(names(&a, "type=folder&q=strasse").await, ["STRASSE"]);

    // Ancestors: root ("") → Projects → sub for the song, each folder once, one per page.
    let p = search(&a, "q=song").await;
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].id, f.song);
    let anc: BTreeMap<NodeId, (Option<NodeId>, String)> = p
        .ancestors
        .iter()
        .map(|x| (x.id, (x.parent_id, x.name.clone())))
        .collect();
    assert_eq!(
        anc,
        BTreeMap::from([
            (a.root.id, (None, String::new())),
            (f.projects, (Some(a.root.id), "Projects".into())),
            (f.sub, (Some(f.projects), "sub".into())),
        ])
    );
    // Items in several folders: ancestors deduplicated, exactly the folders on the items' paths.
    let p = search(&a, "q=s").await;
    let ids: Vec<NodeId> = p.ancestors.iter().map(|x| x.id).collect();
    let unique: BTreeSet<NodeId> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique.len(), "deduplicated");
    assert_eq!(unique, BTreeSet::from([a.root.id, f.projects, f.sub]));
    // Items directly in the root need only the root.
    let p = search(&a, "q=notes").await;
    assert_eq!(p.ancestors.len(), 1);
    assert_eq!(p.ancestors[0].id, a.root.id);
    assert_eq!(p.ancestors[0].name, "");
    // No hits, no ancestors.
    assert!(search(&a, "q=nothing").await.ancestors.is_empty());

    // Trashing a folder hides its whole subtree; restoring brings it back.
    a.api.trash_node(f.projects).await.unwrap();
    assert!(names(&a, "q=song").await.is_empty());
    assert!(names(&a, "q=projects").await.is_empty());
    a.api.restore(f.projects).await.unwrap();
    assert_eq!(names(&a, "q=song").await, ["song.mp3"]);

    // Owner isolation: bob sees none of alice's nodes, alice none of bob's.
    let b = srv.user("bob").await;
    assert!(names(&b, "").await.is_empty());
    assert!(names(&b, "q=song").await.is_empty());
    b.upload(b.root.id, "song.mp3", 10, 9).await;
    assert_eq!(names(&b, "q=song").await, ["song.mp3"]);
    let p = search(&a, "q=song").await;
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].id, f.song);
    srv.finish();
}

#[tokio::test]
async fn ac_search_labels() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let f = fixture(&a).await;
    let l1 = a.api.create_label("L1", None).await.unwrap().id;
    let l2 = a.api.create_label("L2", None).await.unwrap().id;
    a.api.set_labels(f.plan, &[l1, l2]).await.unwrap();
    a.api.set_labels(f.song, &[l1]).await.unwrap();
    a.api.set_labels(f.sub, &[l1, l2]).await.unwrap();

    assert_eq!(
        sorted(names(&a, &format!("labels={l1}")).await),
        set(&["Straße Plan.pdf", "song.mp3", "sub"])
    );
    assert_eq!(
        sorted(names(&a, &format!("labels={l1},{l2}")).await),
        set(&["Straße Plan.pdf", "sub"]),
        "all labels must be assigned"
    );
    assert_eq!(
        sorted(names(&a, &format!("labels={l1},{l1}")).await),
        set(&["Straße Plan.pdf", "song.mp3", "sub"]),
        "duplicates ignored"
    );
    assert_eq!(
        names(&a, &format!("labels={l1},{l2}&type=file&q=plan")).await,
        ["Straße Plan.pdf"],
        "combined with other filters"
    );
    assert_eq!(names(&a, "labels=").await.len(), 10, "empty = no filter");
    // Same validation as /labels/view: unknown, foreign or malformed ids → 404; > 100 → 400.
    let b = srv.user("bob").await;
    let foreign = b.api.create_label("L1", None).await.unwrap().id;
    for q in [
        format!("labels={l1},{foreign}"),
        format!("labels={}", LabelId::new()),
        "labels=nope".to_owned(),
    ] {
        let r = a
            .api
            .request(Method::GET, &format!("/search?{q}"))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    }
    let many: Vec<String> = (0..101).map(|_| LabelId::new().to_string()).collect();
    let r = a
        .api
        .request(Method::GET, &format!("/search?labels={}", many.join(",")))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_query").await;
    srv.finish();
}

#[tokio::test]
async fn ac_search_sorts_paging_and_modified_after() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    // Same names in several folders (equal name keys are ordered by id), created one minute apart.
    let mut created = Vec::new();
    for d in ["d1", "d2", "d3"] {
        let dir = a.mkdir(a.root.id, d).await;
        srv.advance_clock(60_000).await;
        let f = a
            .upload(dir.id, "Report.txt", 10, created.len() as u64)
            .await;
        srv.advance_clock(60_000).await;
        let g = a.upload(dir.id, "report (draft).txt", 10, 10).await;
        srv.advance_clock(60_000).await;
        created.extend([dir, f, g]);
    }
    let by_key = |n: &tagdrive_core::api::NodeSnapshot| (name_key(&n.name), n.id);
    let mut by_name = created.clone();
    by_name.sort_by_key(by_key);
    let by_name: Vec<NodeId> = by_name.iter().map(|n| n.id).collect();
    let by_modified: Vec<NodeId> = created.iter().rev().map(|n| n.id).collect();

    // Default sort = name; paging with every page size returns the same order without gaps or duplicates.
    for limit in [1, 2, 4, 1000] {
        assert_eq!(
            all_pages(&a, "", limit).await,
            by_name,
            "name, limit {limit}"
        );
        assert_eq!(
            all_pages(&a, "sort=name", limit).await,
            by_name,
            "explicit name, limit {limit}"
        );
        assert_eq!(
            all_pages(&a, "sort=modified", limit).await,
            by_modified,
            "modified, limit {limit}"
        );
    }
    // Filters page too.
    let reports: Vec<NodeId> = by_name
        .iter()
        .copied()
        .filter(|id| {
            created
                .iter()
                .any(|n| n.id == *id && n.name == "Report.txt")
        })
        .collect();
    assert_eq!(reports.len(), 3);
    assert_eq!(all_pages(&a, "q=REPORT.TXT", 1).await, reports);

    // modified_after: `updated_at >= value` (inclusive).
    let cut = created[4].updated_at;
    let want: Vec<NodeId> = by_modified[..created.len() - 4].to_vec();
    assert_eq!(
        all_pages(&a, &format!("sort=modified&modified_after={cut}"), 2).await,
        want
    );
    assert_eq!(
        all_pages(&a, &format!("modified_after={}", cut + 1), 1000)
            .await
            .len(),
        created.len() - 5
    );
    // Renaming bumps updated_at: the node moves to the front of the modified order.
    srv.advance_clock(60_000).await;
    a.api.rename(created[0].id, "d0").await.unwrap();
    let p = search(&a, "sort=modified&limit=1").await;
    assert_eq!(p.items[0].id, created[0].id);
    assert_eq!(p.items[0].name, "d0");

    // Cursors: garbage, and a cursor of the other sort order → invalid_cursor.
    let name_next = search(&a, "limit=1").await.next.unwrap();
    let modified_next = search(&a, "sort=modified&limit=1").await.next.unwrap();
    for q in [
        "cursor=garbage!".to_owned(),
        format!("sort=modified&cursor={name_next}"),
        format!("sort=name&cursor={modified_next}"),
    ] {
        let r = a
            .api
            .request(Method::GET, &format!("/search?{q}"))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::BAD_REQUEST, "invalid_cursor").await;
    }
    srv.finish();
}

#[tokio::test]
async fn ac_search_bad_params_and_auth() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    a.upload(a.root.id, "x.txt", 10, 1).await;
    // `q` may be 255 bytes; 256 → 400.
    let ok = "%C3%A9".repeat(127) + "x"; // 127 × "é" (2 bytes) + "x"
    let r = a
        .api
        .request(Method::GET, &format!("/search?q={ok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let long = "%C3%A9".repeat(128);
    let r = a
        .api
        .request(Method::GET, &format!("/search?q={long}"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_query").await;
    for q in [
        "type=pdf",
        "type=",
        "sort=size",
        "modified_after=yesterday",
        "limit=-1",
        "limit=lots",
    ] {
        let r = a
            .api
            .request(Method::GET, &format!("/search?{q}"))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::BAD_REQUEST, "invalid_query").await;
    }
    // Unauthenticated → 401.
    let r = plain()
        .get(srv.url("/api/v1/search?q=x"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNAUTHORIZED, "unauthenticated").await;
    srv.finish();
}
