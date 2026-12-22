//! AC17 (block protocol, verification, atomic + idempotent commit) and AC20 (stale base revision → 409).

mod common;

use common::drive::{random_file, MIB};
use common::{expect_error, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tagdrive_core::api::CommitResult;
use tagdrive_core::ManifestEntry;
use tagdrive_testkit::client::chunk_file;
use tagdrive_testkit::{DataGen, Target};

#[tokio::test]
async fn ac17_block_protocol_end_to_end() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 5 * MIB + 123, 10);
    let chunks = chunk_file(&path).await.unwrap();
    let hashes: Vec<_> = chunks.iter().map(|c| c.entry.hash).collect();
    // check → all missing; PUT; check → none missing.
    assert_eq!(a.api.check(&hashes).await.unwrap(), hashes);
    let bytes = std::fs::read(&path).unwrap();
    for c in &chunks {
        let s = c.offset as usize;
        let data = bytes[s..s + c.entry.size as usize].to_vec();
        let r = a.api.put_block(&c.entry.hash, data).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
    assert!(a.api.check(&hashes).await.unwrap().is_empty());
    let (used0, pending0) = srv.usage(&a.id).await;
    assert_eq!((used0, pending0), (0, bytes.len() as i64));
    // Commit with client-sent total size; server derives offsets.
    let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
    let r = a
        .api
        .request(Method::POST, "/files")
        .json(&json!({"parent_id": a.root.id, "name": "f.bin", "blocks": entries, "size": bytes.len()}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let res: CommitResult = r.json().await.unwrap();
    assert_eq!(res.node.size, bytes.len() as u64);
    assert_eq!(res.node.current_revision_id, Some(res.revision_id));
    // Leases released, pending refunded, usage charged.
    assert_eq!(srv.usage(&a.id).await, (bytes.len() as i64, 0));
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
    // Manifest offsets are server-derived.
    let (rev, manifest) = a.api.manifest(res.node.id).await.unwrap();
    assert_eq!(rev, res.revision_id);
    for (m, c) in manifest.iter().zip(&chunks) {
        assert_eq!((m.offset, m.hash), (c.offset, c.entry.hash));
    }
    // Change event node.created with origin.
    let changes = srv
        .count(
            "SELECT COUNT(*) FROM changes WHERE kind = 'node.created' AND origin = 'client-alice'",
        )
        .await;
    assert_eq!(changes, 1);
    let (h, _) = a.api.download(res.node.id, None).await.unwrap();
    assert_eq!(h, tagdrive_core::BlockHash::of(&bytes));
    // Wrong declared size → 422.
    let r = a
        .api
        .request(Method::POST, "/files")
        .json(&json!({"parent_id": a.root.id, "name": "g", "blocks": entries, "size": 1}))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "size_mismatch").await;
    srv.finish();
}

#[tokio::test]
async fn ac17_hash_mismatch_rejected() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(11).bytes(100_000);
    let wrong = tagdrive_core::BlockHash::of(b"something else");
    let r = a.api.put_block(&wrong, data.clone()).await.unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "hash_mismatch").await;
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);
    assert_eq!(srv.block_files(), 0);
    // Missing Content-Length (chunked) → 411; oversized → 413; bad hash → 400.
    let h = tagdrive_core::BlockHash::of(&data);
    let stream = futures_stream(data.clone());
    let r = a
        .api
        .request(Method::PUT, &format!("/blocks/{h}"))
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::LENGTH_REQUIRED, "length_required").await;
    // Oversized Content-Length is rejected before any body byte is read.
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let token = a.token.clone();
    let head = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(
            s,
            "PUT /api/v1/blocks/{h} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: 4194305\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    })
    .await
    .unwrap();
    assert!(head.starts_with("HTTP/1.1 413"), "{head}");
    let r = a
        .api
        .request(Method::PUT, "/blocks/nothex")
        .body(data)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "invalid_hash").await;
    srv.wait_pending(&a.id, 0).await;
    srv.finish();
}

fn futures_stream(
    data: Vec<u8>,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    futures_util::stream::once(async move { Ok(data) })
}

#[tokio::test]
async fn ac17_commit_atomic_under_fault() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 3 * MIB, 12);
    let (first, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let path2 = random_file(dir.path(), "g", 2 * MIB, 13);
    let chunks = chunk_file(&path2).await.unwrap();
    let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
    let bytes = std::fs::read(&path2).unwrap();
    for c in &chunks {
        let s = c.offset as usize;
        a.api
            .put_block(&c.entry.hash, bytes[s..s + c.entry.size as usize].to_vec())
            .await
            .unwrap();
    }
    let count = |sql: &'static str| srv.count(sql);
    let before = (
        count("SELECT COUNT(*) FROM nodes").await,
        count("SELECT COUNT(*) FROM revisions").await,
        count("SELECT COUNT(*) FROM revision_blocks").await,
        count("SELECT COUNT(*) FROM block_leases").await,
        count("SELECT COUNT(*) FROM changes").await,
        count("SELECT COUNT(*) FROM idempotency_keys").await,
        srv.usage(&a.id).await,
    );
    srv.hook("commit_after_revision_insert", "fail").await;
    let r = a
        .api
        .commit_raw(&Target::new_file(a.root.id, "g"), &entries, Some("k1"))
        .await
        .unwrap();
    expect_error(r, StatusCode::INTERNAL_SERVER_ERROR, "injected_fault").await;
    let r = a
        .api
        .commit_raw(
            &Target::Revision {
                node: first.node.id,
                base: Some(first.revision_id),
            },
            &entries,
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let after = (
        count("SELECT COUNT(*) FROM nodes").await,
        count("SELECT COUNT(*) FROM revisions").await,
        count("SELECT COUNT(*) FROM revision_blocks").await,
        count("SELECT COUNT(*) FROM block_leases").await,
        count("SELECT COUNT(*) FROM changes").await,
        count("SELECT COUNT(*) FROM idempotency_keys").await,
        srv.usage(&a.id).await,
    );
    assert_eq!(
        before, after,
        "no partial state (incl. no idempotency record)"
    );
    // After the fault is removed the same key commits normally.
    srv.hook("commit_after_revision_insert", "off").await;
    let r = a
        .api
        .commit_raw(&Target::new_file(a.root.id, "g"), &entries, Some("k1"))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    srv.finish();
}

#[tokio::test]
async fn ac17_idempotent_retry() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 2 * MIB, 14);
    let chunks = chunk_file(&path).await.unwrap();
    let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
    let bytes = std::fs::read(&path).unwrap();
    for c in &chunks {
        let s = c.offset as usize;
        a.api
            .put_block(&c.entry.hash, bytes[s..s + c.entry.size as usize].to_vec())
            .await
            .unwrap();
    }
    let target = Target::new_file(a.root.id, "f");
    let r1 = a
        .api
        .commit_raw(&target, &entries, Some("key-1"))
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::CREATED);
    let b1: Value = r1.json().await.unwrap();
    let r2 = a
        .api
        .commit_raw(&target, &entries, Some("key-1"))
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::CREATED, "replay keeps the status");
    let b2: Value = r2.json().await.unwrap();
    assert_eq!(b1, b2, "replay returns the original response");
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        1
    );
    assert_eq!(srv.count("SELECT COUNT(*) FROM revisions").await, 1);
    assert_eq!(srv.usage(&a.id).await.0, bytes.len() as i64);
    // Same key, different request → 422.
    let r3 = a
        .api
        .commit_raw(
            &Target::new_file(a.root.id, "other"),
            &entries,
            Some("key-1"),
        )
        .await
        .unwrap();
    expect_error(
        r3,
        StatusCode::UNPROCESSABLE_ENTITY,
        "idempotency_key_reused",
    )
    .await;
    // Without a key a second commit of the same name conflicts.
    let r4 = a.api.commit_raw(&target, &entries, None).await.unwrap();
    expect_error(r4, StatusCode::CONFLICT, "name_conflict").await;
    srv.finish();
}

#[tokio::test]
async fn ac20_stale_base_revision_409() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let v1 = random_file(dir.path(), "v1", MIB, 15);
    let v2 = random_file(dir.path(), "v2", MIB, 16);
    let v3 = random_file(dir.path(), "v3", MIB, 17);
    let (r1, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &v1)
        .await
        .unwrap();
    let base1 = r1.revision_id;
    let (r2, _) = a
        .api
        .upload_file(
            &Target::Revision {
                node: r1.node.id,
                base: Some(base1),
            },
            &v2,
        )
        .await
        .unwrap();
    assert_eq!(r2.node.size, MIB);
    assert_eq!(r2.node.version, r1.node.version + 1);
    // Another client still based on v1.
    let err = a
        .api
        .upload_file(
            &Target::Revision {
                node: r1.node.id,
                base: Some(base1),
            },
            &v3,
        )
        .await
        .unwrap_err();
    assert_eq!(err.status, Some(409));
    assert_eq!(err.code.as_deref(), Some("revision_conflict"));
    assert!(
        err.message.contains(&r2.revision_id.to_string()),
        "details carry the current revision: {}",
        err.message
    );
    let (h, _) = a.api.download(r1.node.id, None).await.unwrap();
    assert_eq!(h, tagdrive_testkit::client::hash_file(&v2).await.unwrap());
    // Superseded revision is retained (until gc.grace), usage counts only the current one.
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM revisions WHERE superseded_at IS NOT NULL")
            .await,
        1
    );
    assert_eq!(srv.usage(&a.id).await.0, MIB as i64);
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM changes WHERE kind = 'node.revision'")
            .await,
        1
    );
    srv.finish();
}
