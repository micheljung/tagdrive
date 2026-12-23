//! AC18: owner-only block fetch, range requests across block boundaries, If-Range, Content-Disposition.

mod common;

use common::drive::{random_file, MIB};
use common::{expect_error, TestServer};
use reqwest::header::{
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY, ETAG, IF_RANGE,
    RANGE, X_CONTENT_TYPE_OPTIONS,
};
use reqwest::{Method, StatusCode};
use tagdrive_testkit::Target;

#[tokio::test]
async fn ac18_block_fetch() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 2 * MIB, 20);
    let bytes = std::fs::read(&path).unwrap();
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let (_, manifest) = a.api.manifest(res.node.id).await.unwrap();
    for m in &manifest {
        let r = a
            .api
            .request(Method::GET, &format!("/blocks/{}", m.hash))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            r.headers()[CONTENT_LENGTH].to_str().unwrap(),
            m.size.to_string()
        );
        let body = r.bytes().await.unwrap();
        assert_eq!(
            &body[..],
            &bytes[m.offset as usize..(m.offset + m.size) as usize]
        );
        let r = b
            .api
            .request(Method::GET, &format!("/blocks/{}", m.hash))
            .send()
            .await
            .unwrap();
        expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    }
    // Unknown and malformed hashes are plain 404s.
    let unknown = tagdrive_core::BlockHash::of(b"never uploaded");
    for path in [format!("/blocks/{unknown}"), "/blocks/zz".to_owned()] {
        let r = a.api.request(Method::GET, &path).send().await.unwrap();
        expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    }
    srv.finish();
}

#[tokio::test]
async fn ac18_range_requests() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let len = 6 * MIB + 777;
    let path = random_file(dir.path(), "f", len, 21);
    let bytes = std::fs::read(&path).unwrap();
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let (_, manifest) = a.api.manifest(res.node.id).await.unwrap();
    assert!(manifest.len() >= 3);
    let id = res.node.id;
    let get = |range: Option<String>, if_range: Option<String>| {
        let mut rb = a.api.request(Method::GET, &format!("/files/{id}/content"));
        if let Some(r) = range {
            rb = rb.header(RANGE, r);
        }
        if let Some(i) = if_range {
            rb = rb.header(IF_RANGE, i);
        }
        rb.send()
    };
    // Full.
    let r = get(None, None).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let etag = r.headers()[ETAG].to_str().unwrap().to_owned();
    assert_eq!(etag, format!("\"{}\"", res.revision_id));
    assert_eq!(r.headers()["accept-ranges"], "bytes");
    assert_eq!(r.bytes().await.unwrap().len() as u64, len);
    // a-b across a block boundary.
    let boundary = manifest[1].offset;
    let (s, e) = (boundary - 1000, boundary + 5000);
    let r = get(Some(format!("bytes={s}-{e}")), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        r.headers()[CONTENT_RANGE].to_str().unwrap(),
        format!("bytes {s}-{e}/{len}")
    );
    assert_eq!(
        &r.bytes().await.unwrap()[..],
        &bytes[s as usize..=e as usize]
    );
    // Spanning three blocks.
    let (s, e) = (manifest[0].offset + 10, manifest[2].offset + 10);
    let r = get(Some(format!("bytes={s}-{e}")), None).await.unwrap();
    assert_eq!(
        &r.bytes().await.unwrap()[..],
        &bytes[s as usize..=e as usize]
    );
    // a-
    let s = len - 3 * MIB;
    let r = get(Some(format!("bytes={s}-")), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&r.bytes().await.unwrap()[..], &bytes[s as usize..]);
    // -n
    let r = get(Some("bytes=-1234".into()), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        r.headers()[CONTENT_RANGE].to_str().unwrap(),
        format!("bytes {}-{}/{len}", len - 1234, len - 1)
    );
    assert_eq!(&r.bytes().await.unwrap()[..], &bytes[bytes.len() - 1234..]);
    // Unsatisfiable.
    let r = get(Some(format!("bytes={len}-")), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        r.headers()[CONTENT_RANGE].to_str().unwrap(),
        format!("bytes */{len}")
    );
    // If-Range: matching ETag → 206, stale → full 200.
    let r = get(Some("bytes=0-9".into()), Some(etag.clone()))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    let r = get(Some("bytes=0-9".into()), Some("\"stale\"".into()))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.bytes().await.unwrap().len() as u64, len);
    srv.finish();
}

#[tokio::test]
async fn ac18_content_disposition_unicode() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 1000, 22);
    let name = "Grüße \"Plan\" 日本.txt";
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, name), &path)
        .await
        .unwrap();
    let r = a
        .api
        .request(Method::GET, &format!("/files/{}/content", res.node.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let cd = r.headers()[CONTENT_DISPOSITION].to_str().unwrap();
    assert_eq!(
        cd,
        "attachment; filename=\"Gr__e _Plan_ __.txt\"; \
         filename*=UTF-8''Gr%C3%BC%C3%9Fe%20%22Plan%22%20%E6%97%A5%E6%9C%AC.txt"
    );
    assert_eq!(r.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(r.headers()[CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .starts_with("sandbox"));
    assert_eq!(r.headers()["content-type"], "application/octet-stream");
    // Empty file: committed with an empty manifest, downloads as 0 bytes.
    let empty = random_file(dir.path(), "empty", 0, 0);
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "empty"), &empty)
        .await
        .unwrap();
    let (h, n) = a.api.download(res.node.id, None).await.unwrap();
    assert_eq!((n, h), (0, tagdrive_core::BlockHash::of(b"")));
    srv.finish();
}

/// Folder download: a ZIP64 stream of the live subtree, verified by Python's `zipfile` (CRCs included).
#[tokio::test]
async fn folder_archive() {
    use tagdrive_core::api::OnConflict;
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let top = a
        .api
        .create_folder(a.root.id, "Top", OnConflict::Reject)
        .await
        .unwrap();
    let sub = a
        .api
        .create_folder(top.id, "sub", OnConflict::Reject)
        .await
        .unwrap();
    a.api
        .create_folder(top.id, "empty", OnConflict::Reject)
        .await
        .unwrap();
    let gone = a
        .api
        .create_folder(top.id, "gone", OnConflict::Reject)
        .await
        .unwrap();
    let mut expect = Vec::new();
    for (parent, name, len, seed) in [
        (top.id, "a.bin", 3 * MIB + 5, 31),
        (sub.id, "Grüße.bin", 100, 32),
        (sub.id, "zero.bin", 0, 33),
        (gone.id, "x.bin", 10, 34),
    ] {
        let p = random_file(dir.path(), name, len, seed);
        let bytes = std::fs::read(&p).unwrap();
        a.api
            .upload_file(&Target::new_file(parent, name), &p)
            .await
            .unwrap();
        expect.push((name, bytes));
    }
    a.api.trash_node(gone.id).await.unwrap();

    let r = a
        .api
        .request(Method::GET, &format!("/nodes/{}/archive", top.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "application/zip");
    assert!(r.headers()[CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .contains("Top.zip"));
    let zip_path = dir.path().join("out.zip");
    std::fs::write(&zip_path, r.bytes().await.unwrap()).unwrap();
    let script = r#"
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
assert z.testzip() is None
for i in z.infolist():
    print(i.filename, i.file_size)
"#;
    let out = std::process::Command::new("python3")
        .args(["-c", script, zip_path.to_str().unwrap()])
        .output();
    let Ok(out) = out else {
        eprintln!("python3 unavailable: skipping zip validation");
        srv.finish();
        return;
    };
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listing = String::from_utf8(out.stdout).unwrap();
    let mut lines: Vec<&str> = listing.lines().collect();
    lines.sort_unstable();
    let want = [
        "Top/ 0".to_owned(),
        format!("Top/a.bin {}", expect[0].1.len()),
        "Top/empty/ 0".to_owned(),
        "Top/sub/ 0".to_owned(),
        "Top/sub/Grüße.bin 100".to_owned(),
        "Top/sub/zero.bin 0".to_owned(),
    ];
    let mut want: Vec<&str> = want.iter().map(String::as_str).collect();
    want.sort_unstable();
    assert_eq!(lines, want);

    // Owner-only, folders only.
    let r = b
        .api
        .request(Method::GET, &format!("/nodes/{}/archive", top.id))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let r = a
        .api
        .request(
            Method::GET,
            &format!("/nodes/{}/archive", {
                let kids = a.api.children(top.id).await.unwrap();
                kids.iter().find(|n| n.name == "a.bin").unwrap().id
            }),
        )
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "not_a_folder").await;
    srv.finish();
}
