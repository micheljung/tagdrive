//! AC23 upload-session protocol (plan §3.7): resume, serialization, offsets, completion (async, supervised,
//! crash-safe, exactly once), idempotent creation, reservations, limits, expiry.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use common::drive::{random_file, User, MIB};
use common::{expect_error, Bind, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState, UploadStatus};
use tagdrive_core::NodeId;
use tagdrive_testkit::client::hash_file;
use tagdrive_testkit::Target;

fn new_upload(parent: NodeId, name: &str, size: u64) -> CreateUpload {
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

async fn patch(u: &User, id: &str, offset: u64, data: &[u8]) -> reqwest::Response {
    u.api.patch_upload(id, offset, data.to_vec()).await.unwrap()
}

async fn complete(u: &User, id: &str) -> reqwest::Response {
    u.api
        .request(Method::POST, &format!("/uploads/{id}/complete"))
        .send()
        .await
        .unwrap()
}

async fn head_offset(u: &User, id: &str) -> u64 {
    let r = u
        .api
        .request(Method::HEAD, &format!("/uploads/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.headers()["upload-offset"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// Raw PATCH announcing `announce` bytes, sending `send`, then (after `hold`) disconnecting.
fn partial_patch(
    srv: &TestServer,
    token: &str,
    id: &str,
    offset: u64,
    announce: usize,
    send: &[u8],
    hold: Duration,
) -> std::thread::JoinHandle<()> {
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let (token, id, send) = (token.to_owned(), id.to_owned(), send.to_vec());
    std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(
            s,
            "PATCH /api/v1/uploads/{id} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
             Upload-Offset: {offset}\r\nContent-Length: {announce}\r\n\r\n"
        )
        .unwrap();
        s.write_all(&send).unwrap();
        s.flush().unwrap();
        std::thread::sleep(hold);
        let _ = s.shutdown(std::net::Shutdown::Both);
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    })
}

#[tokio::test]
async fn ac23_upload_session_resume_after_abort() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 3 * MIB, 30);
    let data = std::fs::read(&path).unwrap();
    let s = a
        .api
        .create_upload(&new_upload(a.root.id, "f.bin", data.len() as u64))
        .await
        .unwrap();
    let id = s.id.to_string();
    assert_eq!((s.status, s.received_bytes), (UploadState::Receiving, 0));
    let r = patch(&a, &id, 0, &data[..MIB as usize]).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(r.headers()["upload-offset"], MIB.to_string().as_str());
    // Aborted request: announces 2 MiB, sends 512 KiB, disconnects.
    let half = (MIB / 2) as usize;
    partial_patch(
        &srv,
        &a.token,
        &id,
        MIB,
        2 * MIB as usize,
        &data[MIB as usize..MIB as usize + half],
        Duration::from_millis(200),
    )
    .join()
    .unwrap();
    // The durable offset ends up somewhere in [1 MiB, 1.5 MiB] (only fsynced bytes count). The server may still
    // be finishing the aborted request (fsync + offset update, then releasing the session lock) when HEAD runs,
    // so resume like a compliant client (docs/protocol.md, web/src/lib/upload.ts): retry on `upload_busy`, on
    // `offset_mismatch` resume from `details.received_bytes`, and on a transport error (an early 409 while the
    // body is still being sent can surface as a connection reset) re-sync via HEAD.
    let mut off = head_offset(&a, &id).await;
    let mut attempts = 0;
    loop {
        assert!((MIB..=MIB + half as u64).contains(&off), "{off}");
        attempts += 1;
        assert!(attempts <= 100, "resume did not succeed");
        let r = match a
            .api
            .patch_upload(&id, off, data[off as usize..].to_vec())
            .await
        {
            Ok(r) => r,
            Err(_) => {
                off = head_offset(&a, &id).await;
                continue;
            }
        };
        if r.status() == StatusCode::NO_CONTENT {
            assert_eq!(
                r.headers()["upload-offset"],
                data.len().to_string().as_str()
            );
            break;
        }
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let body: Value = r.json().await.unwrap();
        match body["error"].as_str() {
            Some("offset_mismatch") => off = body["details"]["received_bytes"].as_u64().unwrap(),
            Some("upload_busy") => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                off = head_offset(&a, &id).await;
            }
            _ => panic!("unexpected conflict: {body}"),
        }
    }
    assert_eq!(srv.count("SELECT COUNT(*) FROM upload_sessions").await, 1);
    let r = complete(&a, &id).await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let s = a
        .api
        .wait_upload(&id, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(s.status, UploadState::Committed, "{s:?}");
    let node = s.result_node_id.unwrap();
    let (h, n) = a.api.download(node, None).await.unwrap();
    assert_eq!((h, n), (hash_file(&path).await.unwrap(), data.len() as u64));
    assert_eq!(srv.usage(&a.id).await, (data.len() as i64, 0));
    assert!(!srv
        .data
        .path()
        .join("staging")
        .join(format!("{id}.part"))
        .exists());
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
    srv.finish();
}

#[tokio::test]
async fn ac23_offset_mismatch_rejected() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let s = a
        .api
        .create_upload(&new_upload(a.root.id, "f", 1000))
        .await
        .unwrap();
    let id = s.id.to_string();
    assert_eq!(
        patch(&a, &id, 0, &[1u8; 400]).await.status(),
        StatusCode::NO_CONTENT
    );
    let body = expect_error(
        patch(&a, &id, 0, &[1u8; 10]).await,
        StatusCode::CONFLICT,
        "offset_mismatch",
    )
    .await;
    assert_eq!(body["details"]["received_bytes"], 400);
    expect_error(
        patch(&a, &id, 500, &[1u8; 10]).await,
        StatusCode::CONFLICT,
        "offset_mismatch",
    )
    .await;
    // Beyond the declared size → 413; incomplete complete → 409.
    expect_error(
        patch(&a, &id, 400, &[1u8; 601]).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
    )
    .await;
    expect_error(
        complete(&a, &id).await,
        StatusCode::CONFLICT,
        "upload_incomplete",
    )
    .await;
    // Missing header → 400.
    let r = a
        .api
        .request(Method::PATCH, &format!("/uploads/{id}"))
        .body(vec![0u8; 3])
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::BAD_REQUEST, "upload_offset_required").await;
    assert_eq!(head_offset(&a, &id).await, 400);
    // Abort: reservation refunded, staging file removed; further PATCH → 409.
    let r = a
        .api
        .request(Method::DELETE, &format!("/uploads/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(srv.usage(&a.id).await.1, 0);
    expect_error(
        patch(&a, &id, 400, &[1u8; 10]).await,
        StatusCode::CONFLICT,
        "upload_not_receiving",
    )
    .await;
    assert_eq!(
        a.api.upload_status(&id).await.unwrap().status,
        UploadState::Aborted
    );
    srv.finish();
}

#[tokio::test]
async fn ac23_concurrent_patch_rejected() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let s = a
        .api
        .create_upload(&new_upload(a.root.id, "f", 2 * MIB))
        .await
        .unwrap();
    let id = s.id.to_string();
    // A slow PATCH holds the session lock.
    let slow = partial_patch(
        &srv,
        &a.token,
        &id,
        0,
        MIB as usize,
        &[7u8; 1000],
        Duration::from_millis(5000),
    );
    // Wait until the slow request holds the lock. The probe uses offset 1, which is never the durable offset
    // here, so before the lock is taken it gets `offset_mismatch` and cannot write anything.
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        let r = patch(&a, &id, 1, &[1u8; 10]).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let body: Value = r.json().await.unwrap();
        if body["error"] == "upload_busy" {
            break;
        }
        assert_eq!(body["error"], "offset_mismatch", "{body}");
        assert!(
            std::time::Instant::now() < deadline,
            "slow PATCH never took the session lock"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    expect_error(complete(&a, &id).await, StatusCode::CONFLICT, "upload_busy").await;
    let r = a
        .api
        .request(Method::DELETE, &format!("/uploads/{id}"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "upload_busy").await;
    tokio::task::spawn_blocking(move || slow.join().unwrap())
        .await
        .unwrap();
    // After the slow request ended the session is usable again at its durable offset.
    let mut off = u64::MAX;
    for _ in 0..100 {
        let r = patch(&a, &id, head_offset(&a, &id).await, &[]).await;
        if r.status() == StatusCode::NO_CONTENT {
            off = r.headers()["upload-offset"]
                .to_str()
                .unwrap()
                .parse()
                .unwrap();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(off <= 1000, "{off}");
    srv.finish();
}

#[tokio::test]
async fn ac23_complete_parent_trashed() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let drive = srv.drive().await;
    // Trashed before complete → 409 synchronously.
    let f = a.folder(&srv, a.root.id, "docs").await;
    let s = a
        .api
        .create_upload(&new_upload(f.id, "x", 100))
        .await
        .unwrap();
    let id = s.id.to_string();
    assert_eq!(
        patch(&a, &id, 0, &[3u8; 100]).await.status(),
        StatusCode::NO_CONTENT
    );
    drive.trash_node(&a.caller(), f.id, None).await.unwrap();
    expect_error(
        complete(&a, &id).await,
        StatusCode::CONFLICT,
        "parent_trashed",
    )
    .await;
    // Session creation into a trashed parent is rejected too.
    let r = a
        .api
        .request(Method::POST, "/uploads")
        .json(&new_upload(f.id, "y", 10))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "parent_trashed").await;
    a.api
        .request(Method::DELETE, &format!("/uploads/{id}"))
        .send()
        .await
        .unwrap();
    // Trashed while processing → the commit re-checks: session failed with parent_trashed, refunded.
    let g = a.folder(&srv, a.root.id, "pics").await;
    let s = a
        .api
        .create_upload(&new_upload(g.id, "x", 100))
        .await
        .unwrap();
    let id = s.id.to_string();
    assert_eq!(
        patch(&a, &id, 0, &[4u8; 100]).await.status(),
        StatusCode::NO_CONTENT
    );
    srv.hook("completion_before_commit", "pause").await;
    assert_eq!(complete(&a, &id).await.status(), StatusCode::ACCEPTED);
    srv.wait_reached("completion_before_commit", 1).await;
    // PATCH / DELETE while processing → 409.
    expect_error(
        patch(&a, &id, 100, &[1u8]).await,
        StatusCode::CONFLICT,
        "upload_not_receiving",
    )
    .await;
    let r = a
        .api
        .request(Method::DELETE, &format!("/uploads/{id}"))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "upload_processing").await;
    // complete again while processing → current status.
    let again: UploadStatus = complete(&a, &id).await.json().await.unwrap();
    assert_eq!(again.status, UploadState::Processing);
    drive.trash_node(&a.caller(), g.id, None).await.unwrap();
    srv.hook("completion_before_commit", "off").await;
    let s = a
        .api
        .wait_upload(&id, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(s.status, UploadState::Failed);
    assert_eq!(s.error.as_deref(), Some("parent_trashed"));
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        0
    );
    // Its block is unreferenced now and was queued for GC.
    assert_eq!(srv.count("SELECT COUNT(*) FROM gc_candidates").await, 1);
    srv.finish();
}

#[tokio::test]
async fn ac23_complete_survives_restart() {
    let mut srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    for (i, point) in ["completion_before_commit", "completion_after_commit"]
        .iter()
        .enumerate()
    {
        let path = random_file(dir.path(), "f", 5 * MIB, 31 + i as u64);
        let data = std::fs::read(&path).unwrap();
        let name = format!("f{i}");
        let s = a
            .api
            .create_upload(&new_upload(a.root.id, &name, data.len() as u64))
            .await
            .unwrap();
        let id = s.id.to_string();
        assert_eq!(
            patch(&a, &id, 0, &data).await.status(),
            StatusCode::NO_CONTENT
        );
        srv.hook(point, "pause").await;
        assert_eq!(complete(&a, &id).await.status(), StatusCode::ACCEPTED);
        srv.wait_reached(point, 1).await;
        // Crash while processing; the restarted server (no hooks set) recovers before serving.
        srv.crash_restart().await;
        let s = a
            .api
            .wait_upload(&id, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(s.status, UploadState::Committed, "{point}: {s:?}");
        let nodes = srv
            .scalar_i64(
                "SELECT COUNT(*) FROM nodes WHERE name = ?",
                &[Bind::S(&name)],
            )
            .await;
        assert_eq!(nodes, 1, "{point}: exactly one node");
        let node = s.result_node_id.unwrap();
        let revs = srv
            .scalar_i64(
                "SELECT COUNT(*) FROM revisions WHERE node_id = ?",
                &[Bind::S(&node.to_string())],
            )
            .await;
        assert_eq!(revs, 1, "{point}: exactly one revision");
        let (h, _) = a.api.download(node, None).await.unwrap();
        assert_eq!(h, hash_file(&path).await.unwrap());
        assert_eq!(srv.usage(&a.id).await.1, 0, "pending_bytes == 0");
        // Cleanup also happened (staging file, upload-id leases).
        for _ in 0..100 {
            if srv.count("SELECT COUNT(*) FROM block_leases").await == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
        assert!(!srv
            .data
            .path()
            .join("staging")
            .join(format!("{id}.part"))
            .exists());
    }
    srv.finish();
}

#[tokio::test]
async fn ac23_idempotent_create_then_single_commit() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let req = new_upload(a.root.id, "once.bin", 3000);
    let post = || {
        a.api
            .request(Method::POST, "/uploads")
            .header("idempotency-key", "create-1")
            .json(&req)
            .send()
    };
    let r1 = post().await.unwrap();
    assert_eq!(r1.status(), StatusCode::CREATED);
    let s1: UploadStatus = r1.json().await.unwrap();
    let id = s1.id.to_string();
    assert_eq!(
        patch(&a, &id, 0, &[9u8; 1000]).await.status(),
        StatusCode::NO_CONTENT
    );
    // Replay returns the same session (with its current progress), no second reservation.
    let r2 = post().await.unwrap();
    assert_eq!(r2.status(), StatusCode::CREATED);
    let s2: UploadStatus = r2.json().await.unwrap();
    assert_eq!((s2.id, s2.received_bytes), (s1.id, 1000));
    assert_eq!(srv.count("SELECT COUNT(*) FROM upload_sessions").await, 1);
    assert_eq!(srv.usage(&a.id).await.1, 3000);
    assert_eq!(
        patch(&a, &id, 1000, &[9u8; 2000]).await.status(),
        StatusCode::NO_CONTENT
    );
    for _ in 0..3 {
        let r = complete(&a, &id).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
    }
    let s = a
        .api
        .wait_upload(&id, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(s.status, UploadState::Committed);
    let r = complete(&a, &id).await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let after: UploadStatus = r.json().await.unwrap();
    assert_eq!(after.status, UploadState::Committed);
    assert_eq!(after.result_revision_id, s.result_revision_id);
    let r3 = post().await.unwrap();
    assert_eq!(
        r3.status(),
        StatusCode::CREATED,
        "replay after commit is not a 422"
    );
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        1
    );
    assert_eq!(srv.count("SELECT COUNT(*) FROM revisions").await, 1);
    assert_eq!(srv.usage(&a.id).await, (3000, 0));
    srv.finish();
}

#[tokio::test]
async fn ac23_completion_panic_marks_failed() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let s = a
        .api
        .create_upload(&new_upload(a.root.id, "p", 2 * MIB))
        .await
        .unwrap();
    let id = s.id.to_string();
    let data = tagdrive_testkit::DataGen::new(40).bytes(2 * MIB as usize);
    assert_eq!(
        patch(&a, &id, 0, &data).await.status(),
        StatusCode::NO_CONTENT
    );
    srv.hook("completion_before_commit", "panic").await;
    assert_eq!(complete(&a, &id).await.status(), StatusCode::ACCEPTED);
    let s = a
        .api
        .wait_upload(&id, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(s.status, UploadState::Failed);
    assert_eq!(s.error.as_deref(), Some("internal"));
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
            .await,
        0
    );
    assert!(!srv
        .data
        .path()
        .join("staging")
        .join(format!("{id}.part"))
        .exists());
    // Server still healthy; failed sessions accept no further data.
    expect_error(
        patch(&a, &id, 0, &[1]).await,
        StatusCode::CONFLICT,
        "upload_not_receiving",
    )
    .await;
    srv.hook("completion_before_commit", "off").await;
    srv.finish();
}

#[tokio::test]
async fn ac23_overwrite_reservation_limits_and_expiry() {
    let srv = TestServer::start_hooked(&[("UPLOAD__MAX_ACTIVE_SESSIONS", "3")]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 3 * MIB, 41);
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let overwrite = |size: u64| CreateUpload {
        parent_id: None,
        name: None,
        size,
        on_conflict: OnConflict::Reject,
        target_node_id: Some(res.node.id),
        base_revision_id: Some(res.revision_id),
        client_mtime: None,
    };
    // Reservation = max(0, declared - target.size).
    let grow = a.api.create_upload(&overwrite(5 * MIB)).await.unwrap();
    assert_eq!(srv.usage(&a.id).await.1, 2 * MIB as i64);
    let shrink = a.api.create_upload(&overwrite(MIB)).await.unwrap();
    assert_eq!(srv.usage(&a.id).await.1, 2 * MIB as i64);
    assert_eq!(shrink.target_node_id, Some(res.node.id));
    // Session cap.
    let third = a
        .api
        .create_upload(&new_upload(a.root.id, "n", 10))
        .await
        .unwrap();
    let r = a
        .api
        .request(Method::POST, "/uploads")
        .json(&new_upload(a.root.id, "m", 10))
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::TOO_MANY_REQUESTS, "too_many_uploads").await;
    // Overwrite via session commits a revision.
    let data = tagdrive_testkit::DataGen::new(42).bytes(MIB as usize);
    let sid = shrink.id.to_string();
    assert_eq!(
        patch(&a, &sid, 0, &data).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(complete(&a, &sid).await.status(), StatusCode::ACCEPTED);
    let done = a
        .api
        .wait_upload(&sid, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(done.status, UploadState::Committed);
    assert_eq!(done.result_node_id, Some(res.node.id));
    assert_eq!(a.api.node(res.node.id).await.unwrap().size, MIB);
    // The other overwrite session is now stale → its completion would conflict.
    let gid = grow.id.to_string();
    let gdata = tagdrive_testkit::DataGen::new(43).bytes(5 * MIB as usize);
    assert_eq!(
        patch(&a, &gid, 0, &gdata).await.status(),
        StatusCode::NO_CONTENT
    );
    expect_error(
        complete(&a, &gid).await,
        StatusCode::CONFLICT,
        "revision_conflict",
    )
    .await;
    // Expiry after the idle TTL: aborted, refunded, staging removed.
    srv.advance_clock(25 * 3_600_000).await;
    let rep: Value = srv.maintenance().await;
    assert_eq!(rep["uploads_expired"], 2, "{rep}");
    for id in [gid, third.id.to_string()] {
        let s = a.api.upload_status(&id).await.unwrap();
        assert_eq!(
            (s.status, s.error.as_deref()),
            (UploadState::Aborted, Some("expired"))
        );
        assert!(!srv
            .data
            .path()
            .join("staging")
            .join(format!("{id}.part"))
            .exists());
    }
    assert_eq!(srv.usage(&a.id).await, (MIB as i64, 0));
    let _ = json!({});
    srv.finish();
}
