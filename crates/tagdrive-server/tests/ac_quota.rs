//! AC15: quota enforcement at commit (both paths), manifest size validation, pending-bytes accounting.

mod common;

use std::io::Write;
use std::time::Duration;

use common::drive::{random_file, MIB};
use common::{expect_error, Bind, TestServer};
use reqwest::{Method, StatusCode};
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState};
use tagdrive_core::{BlockHash, ManifestEntry};
use tagdrive_testkit::{DataGen, Target};

const QUOTA: &str = "10485760"; // 10 MiB

fn new_upload(parent: tagdrive_core::NodeId, name: &str, size: u64) -> CreateUpload {
    CreateUpload {
        parent_id: Some(parent),
        name: Some(name.into()),
        size,
        on_conflict: OnConflict::Reject,
        target_node_id: None,
        base_revision_id: None,
        client_mtime: None,
    }
}

#[tokio::test]
async fn ac15_quota_rejected_at_commit() {
    let srv = TestServer::start_hooked(&[("QUOTA__DEFAULT_BYTES", QUOTA)]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    // Block path: blocks upload (reservation slack), the commit enforces the quota.
    let big = random_file(dir.path(), "big", 12 * MIB, 50);
    let err = a
        .api
        .upload_file(&Target::new_file(a.root.id, "big"), &big)
        .await
        .unwrap_err();
    assert_eq!(
        (err.status, err.code.as_deref()),
        (Some(507), Some("quota_exceeded"))
    );
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        0
    );
    assert_eq!(srv.count("SELECT COUNT(*) FROM revisions").await, 0);
    assert_eq!(srv.count("SELECT COUNT(*) FROM revision_blocks").await, 0);
    assert_eq!(srv.usage(&a.id).await.0, 0, "usage unchanged");
    // The uploaded blocks stay leased (and charged) until the leases expire.
    assert_eq!(srv.usage(&a.id).await.1, 12 * MIB as i64);
    srv.advance_clock(7 * 3_600_000).await;
    srv.maintenance().await;
    assert_eq!(srv.usage(&a.id).await, (0, 0));
    // Session path: rejected early at creation (reservation over the remaining quota).
    let r = a
        .api
        .request(Method::POST, "/uploads")
        .json(&new_upload(a.root.id, "big", 12 * MIB))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::INSUFFICIENT_STORAGE, "quota_exceeded").await;
    // Session path at commit: the quota is re-checked in the commit tx.
    let six = random_file(dir.path(), "six", 6 * MIB, 51);
    let other = random_file(dir.path(), "other", 6 * MIB, 52);
    let s = a
        .api
        .create_upload(&new_upload(a.root.id, "six", 6 * MIB))
        .await
        .unwrap();
    let (r, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "other"), &other)
        .await
        .unwrap();
    assert_eq!(r.node.size, 6 * MIB);
    let id = s.id.to_string();
    let data = std::fs::read(&six).unwrap();
    for (i, part) in data.chunks(4 * MIB as usize).enumerate() {
        let r = a
            .api
            .patch_upload(&id, i as u64 * 4 * MIB, part.to_vec())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
    }
    let r = a
        .api
        .request(Method::POST, &format!("/uploads/{id}/complete"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let s = a
        .api
        .wait_upload(&id, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(
        (s.status, s.error.as_deref()),
        (UploadState::Failed, Some("quota_exceeded"))
    );
    assert_eq!(srv.usage(&a.id).await, (6 * MIB as i64, 0));
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        1
    );
    srv.finish();
}

#[tokio::test]
async fn ac15_manifest_size_mismatch_rejected() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(53).bytes(1000);
    let h = BlockHash::of(&data);
    assert_eq!(
        a.api.put_block(&h, data).await.unwrap().status(),
        StatusCode::OK
    );
    for size in [999u32, 1001] {
        let r = a
            .api
            .commit_raw(
                &Target::new_file(a.root.id, "f"),
                &[ManifestEntry { hash: h, size }],
                None,
            )
            .await
            .unwrap();
        let body = expect_error(
            r,
            StatusCode::UNPROCESSABLE_ENTITY,
            "manifest_size_mismatch",
        )
        .await;
        assert_eq!(body["details"]["hash"], h.to_hex());
    }
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        0
    );
    let r = a
        .api
        .commit_raw(
            &Target::new_file(a.root.id, "f"),
            &[ManifestEntry {
                hash: h,
                size: 1000,
            }],
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    srv.finish();
}

#[tokio::test]
async fn ac15_pending_bytes_capped() {
    let srv = TestServer::start_hooked(&[("QUOTA__DEFAULT_BYTES", QUOTA)]).await;
    let a = srv.user("alice").await;
    let mut g = DataGen::new(54);
    let mut accepted = 0i64;
    loop {
        let data = g.bytes(MIB as usize);
        let r = a.api.put_block(&BlockHash::of(&data), data).await.unwrap();
        if r.status() == StatusCode::OK {
            accepted += 1;
            assert!(accepted < 100);
            continue;
        }
        expect_error(r, StatusCode::INSUFFICIENT_STORAGE, "quota_exceeded").await;
        break;
    }
    // Cap = quota + one block of slack (4 MiB).
    assert_eq!(accepted, 14);
    srv.wait_pending(&a.id, 14 * MIB as i64).await;
    assert_eq!(srv.model_pending(&a.id).await, 14 * MIB as i64);
    srv.finish();
}

/// Raw PUT that announces `data.len()` bytes but sends only half, then disconnects.
fn aborted_put(srv: &TestServer, token: &str, data: &[u8]) {
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let h = BlockHash::of(data);
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    write!(
        s,
        "PUT /api/v1/blocks/{h} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n",
        data.len()
    )
    .unwrap();
    s.write_all(&data[..data.len() / 2]).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _ = s.shutdown(std::net::Shutdown::Both);
}

#[tokio::test]
async fn ac15_pending_bytes_stable_under_retry_and_overlap() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(55).bytes(700_000);
    let h = BlockHash::of(&data);
    // Same block PUT 5×: charged once.
    for _ in 0..5 {
        assert_eq!(
            a.api.put_block(&h, data.clone()).await.unwrap().status(),
            StatusCode::OK
        );
    }
    srv.wait_pending(&a.id, 700_000).await;
    assert_eq!(srv.model_pending(&a.id).await, 700_000);
    // Aborted PUTs leave nothing behind.
    for i in 0..3 {
        let d = DataGen::new(60 + i).bytes(500_000);
        aborted_put(&srv, &a.token, &d);
    }
    srv.wait_pending(&a.id, 700_000).await;
    // Two overlapping upload sessions with the same content plus the direct lease.
    let content = [data.clone(), DataGen::new(56).bytes(300_000)].concat();
    let s1 = a
        .api
        .create_upload(&new_upload(a.root.id, "s1", content.len() as u64))
        .await
        .unwrap();
    let s2 = a
        .api
        .create_upload(&new_upload(a.root.id, "s2", content.len() as u64))
        .await
        .unwrap();
    let s3 = a
        .api
        .create_upload(&new_upload(a.root.id, "s3", 1234))
        .await
        .unwrap();
    let expect = 700_000 + 2 * content.len() as i64 + 1234;
    assert_eq!(srv.usage(&a.id).await.1, expect);
    assert_eq!(srv.model_pending(&a.id).await, expect);
    // Abort s3 → refund.
    a.api
        .request(Method::DELETE, &format!("/uploads/{}", s3.id))
        .send()
        .await
        .unwrap();
    assert_eq!(srv.usage(&a.id).await.1, expect - 1234);
    for s in [&s1, &s2] {
        let id = s.id.to_string();
        let r = a.api.patch_upload(&id, 0, content.clone()).await.unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        a.api
            .request(Method::POST, &format!("/uploads/{id}/complete"))
            .send()
            .await
            .unwrap();
    }
    for s in [&s1, &s2] {
        let st = a
            .api
            .wait_upload(&s.id.to_string(), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(st.status, UploadState::Committed);
    }
    assert_eq!(srv.usage(&a.id).await.1, srv.model_pending(&a.id).await);
    // Session reservations were refunded by their commits; the direct lease (a different block than the
    // sessions' single chunk) is still charged exactly once.
    let (used, pending) = srv.usage(&a.id).await;
    assert_eq!(used, 2 * content.len() as i64);
    assert_eq!(pending, 700_000);
    // Direct leases that are never committed are refunded at expiry.
    let lone = DataGen::new(57).bytes(123_456);
    a.api.put_block(&BlockHash::of(&lone), lone).await.unwrap();
    assert_eq!(srv.usage(&a.id).await.1, 700_000 + 123_456);
    srv.advance_clock(7 * 3_600_000).await;
    srv.maintenance().await;
    assert_eq!(srv.usage(&a.id).await.1, 0);
    assert_eq!(srv.model_pending(&a.id).await, 0);
    srv.finish();
}

#[tokio::test]
async fn ac15_pending_recomputed_on_startup() {
    let mut srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(58).bytes(400_000);
    a.api.put_block(&BlockHash::of(&data), data).await.unwrap();
    a.api
        .create_upload(&new_upload(a.root.id, "s", 5000))
        .await
        .unwrap();
    assert_eq!(srv.usage(&a.id).await.1, 405_000);
    // Crash, corrupt the counter while down, restart: recomputed from the model before serving.
    let _ = srv.proc.kill();
    srv.exec(
        "UPDATE users SET pending_bytes = 99999999 WHERE id = ?",
        &[Bind::S(&a.id)],
    )
    .await;
    srv.crash_restart().await;
    assert_eq!(srv.usage(&a.id).await.1, 405_000);
    assert_eq!(srv.model_pending(&a.id).await, 405_000);
    srv.finish();
}

#[tokio::test]
async fn ac16_usage_includes_trash() {
    let srv = TestServer::start_with(&[("QUOTA__DEFAULT_BYTES", "50000000")]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let me = a.api.me().await.unwrap();
    assert_eq!((me.quota_bytes, me.used_bytes), (50_000_000, 0));
    let dir = tagdrive_testkit::temp_dir();
    let p = random_file(dir.path(), "x", MIB, 60);
    let (x, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "x"), &p)
        .await
        .unwrap();
    let f = a.mkdir(a.root.id, "f").await;
    let y = a.upload(f.id, "y", 300_000, 61).await;
    assert_eq!(a.api.me().await.unwrap().used_bytes, MIB + 300_000);
    // Trashing does not change usage.
    a.api.trash_node(x.node.id).await.unwrap();
    a.api.trash_node(f.id).await.unwrap();
    assert_eq!(a.api.me().await.unwrap().used_bytes, MIB + 300_000);
    // Dedup: bob uploading the same bytes is charged in full; alice's usage is not reduced.
    b.api
        .upload_file(&Target::new_file(b.root.id, "x"), &p)
        .await
        .unwrap();
    assert_eq!(b.api.me().await.unwrap().used_bytes, MIB);
    assert_eq!(a.api.me().await.unwrap().used_bytes, MIB + 300_000);
    // Purge reduces usage by the current-revision size.
    a.api.purge(x.node.id).await.unwrap();
    assert_eq!(a.api.me().await.unwrap().used_bytes, 300_000);
    // A new revision replaces the old size.
    a.api.restore(f.id).await.unwrap();
    let p2 = random_file(dir.path(), "y2", 100_000, 62);
    a.api
        .upload_file(
            &Target::Revision {
                node: y.id,
                base: y.current_revision_id,
            },
            &p2,
        )
        .await
        .unwrap();
    assert_eq!(a.api.me().await.unwrap().used_bytes, 100_000);
    a.api.empty_trash().await.unwrap();
    assert_eq!(
        a.api.me().await.unwrap().used_bytes,
        100_000,
        "nothing left in trash"
    );
    assert_eq!(b.api.me().await.unwrap().used_bytes, MIB);
    srv.finish();
}
