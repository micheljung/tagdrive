//! Security-review hardening end to end: commit validation without a foreign-existence timing oracle (H1/M4),
//! cancellation-safe block PUTs and orphan block files (H2), request-body timeouts and JSON permits (H3), the
//! staging cap of upload sessions (M2), tree limits over HTTP (M3) and `Cache-Control` of block reads (L4).

mod common;

use std::time::{Duration, Instant};

use common::drive::MIB;
use common::{expect_error, Bind, TestServer};
use reqwest::{Method, StatusCode};
use tagdrive_core::api::{CreateFolder, CreateUpload, OnConflict, UpdateNode};
use tagdrive_core::{BlockHash, ManifestEntry};
use tagdrive_testkit::{DataGen, Target};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const HOUR_MS: i64 = 3_600_000;

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// H1/M4: committing N hashes another user stored costs the same as N hashes nobody stored — possession is checked
/// first, in one set-based query, and block rows are read only for possessed hashes.
///
/// Timing is inherently noisy, so this compares *medians* of interleaved runs of large manifests (where the old
/// per-hash `blocks` lookup + possession query made foreign-existing hashes do twice the queries) with a generous
/// tolerance. The deterministic guarantee — `blocks` probed only after the possession filter — is pinned by the
/// query-plan test `possessed_sizes_filters_by_possession_before_reading_blocks` in tagdrive-db.
#[tokio::test]
async fn ac02_commit_missing_blocks_timing_independent() {
    const N: i64 = 3000;
    const ROUNDS: usize = 9;
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    // N block rows "stored by bob" (rows only; removed again before the fsck teardown).
    srv.exec(
        "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < ?1)
         INSERT INTO blocks (hash, size, created_at) SELECT randomblob(32), 1, 7 FROM c",
        &[Bind::I(N)],
    )
    .await;
    let pool = srv.db().await;
    let foreign: Vec<Vec<u8>> = sqlx::query_scalar("SELECT hash FROM blocks WHERE created_at = 7")
        .fetch_all(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert_eq!(foreign.len() as i64, N);
    let entries = |hashes: Vec<BlockHash>| -> Vec<ManifestEntry> {
        hashes
            .into_iter()
            .map(|hash| ManifestEntry { hash, size: 1 })
            .collect()
    };
    let existing = entries(
        foreign
            .iter()
            .map(|h| BlockHash::from_bytes(h.as_slice().try_into().unwrap()))
            .collect(),
    );
    let mut g = DataGen::new(99);
    let absent = entries(
        (0..N)
            .map(|_| BlockHash::from_bytes(g.bytes(32).try_into().unwrap()))
            .collect(),
    );
    let commit = |m: &Vec<ManifestEntry>| {
        let api = a.api.clone();
        let m = m.clone();
        let root = a.root.id;
        async move {
            let t = Instant::now();
            let r = api
                .commit_raw(&Target::new_file(root, "probe"), &m, None)
                .await
                .unwrap();
            let body = expect_error(r, StatusCode::CONFLICT, "missing_blocks").await;
            let elapsed = t.elapsed();
            assert_eq!(
                body["details"]["hashes"].as_array().unwrap().len() as i64,
                N
            );
            elapsed
        }
    };
    // Warm-up, then interleaved measurement.
    commit(&existing).await;
    commit(&absent).await;
    let (mut te, mut ta) = (Vec::new(), Vec::new());
    for i in 0..ROUNDS {
        if i % 2 == 0 {
            te.push(commit(&existing).await);
            ta.push(commit(&absent).await);
        } else {
            ta.push(commit(&absent).await);
            te.push(commit(&existing).await);
        }
    }
    let (me, ma) = (median(te), median(ta));
    let (lo, hi) = if me < ma { (me, ma) } else { (ma, me) };
    assert!(
        hi <= lo * 2 || hi - lo <= Duration::from_millis(25),
        "foreign-existing median {me:?} vs absent median {ma:?}"
    );
    // Bob's possession is unaffected; nothing was created.
    assert!(b.api.check(&[]).await.unwrap().is_empty());
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE name = 'probe'")
            .await,
        0
    );
    srv.exec("DELETE FROM blocks WHERE created_at = 7", &[])
        .await;
    srv.finish();
}

/// H2: a client that disconnects while the PUT is past promote leaves a consistent state: the lease is granted,
/// the reservation is handed over to it and fsck stays clean (no orphan file). (hyper does not cancel a handler
/// whose body was fully read; the cancellation itself is exercised in-process by
/// `h2_put_future_dropped_after_staging_still_completes`.)
#[tokio::test]
async fn ac06_put_client_abort_after_promote_stays_consistent() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(81).bytes(700_000);
    let h = BlockHash::of(&data);
    srv.hook("put_after_promote", "pause").await;
    let api = a.api.clone();
    let put = tokio::spawn(async move { api.put_block(&h, data).await });
    srv.wait_reached("put_after_promote", 1).await;
    put.abort(); // drops the connection mid-request
    assert!(put.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(200)).await;
    srv.hook("put_after_promote", "off").await;
    for _ in 0..500 {
        if srv.count("SELECT COUNT(*) FROM block_leases").await == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 1);
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 1);
    assert!(srv.block_file(&h.to_hex()).is_file());
    assert!(a.api.check(&[h]).await.unwrap().is_empty(), "possessed");
    srv.wait_pending(&a.id, 700_000).await;
    assert_eq!(srv.model_pending(&a.id).await, 700_000);
    srv.finish();
}

/// H2: dropping the `put_block` future after staging (what a client disconnect or a connection abort at shutdown
/// does to the handler) cannot interrupt lock → promote → lease tx → reservation hand-over: the detached task
/// finishes it. The test holds the block's hash-lock stripe so the PUT is parked right after staging, drops the
/// future, then releases the lock.
#[tokio::test]
async fn h2_put_future_dropped_after_staging_still_completes() {
    use std::sync::Arc;
    use tagdrive_core::SystemClock;
    use tagdrive_server::config::Config;
    use tagdrive_server::hooks::CommitHooks;
    use tagdrive_server::service::{DriveService, ServiceConfig, StorageService};

    let dir = tagdrive_testkit::temp_dir();
    let mut config = Config::default();
    config.storage.data_dir = dir.path().to_path_buf();
    let db = tagdrive_db::Db::open(&dir.path().join("t.db"))
        .await
        .unwrap();
    let clock = Arc::new(SystemClock);
    let drive = DriveService::new(db.clone(), clock.clone(), ServiceConfig::default());
    let svc = StorageService::open(&config, db.clone(), clock, drive, CommitHooks::default())
        .await
        .unwrap();
    let uid = tagdrive_core::UserId::new().to_string();
    {
        let mut tx = db.begin_write().await.unwrap();
        tagdrive_db::users::upsert_oidc(
            &mut tx,
            &tagdrive_db::users::UpsertUser {
                id: &uid,
                issuer: "https://idp",
                subject: "u",
                email: None,
                display_name: None,
                is_admin: false,
                quota_bytes: 1 << 30,
                now: 1,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let data = DataGen::new(84).bytes(100_000);
    let h = BlockHash::of(&data);
    let guard = svc.locks().lock(&h).await;
    let put = svc.put_block(&uid, h, Some(data.len() as u64), &data[..]);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), put)
            .await
            .is_err(),
        "PUT parked on the hash lock"
    );
    // The request future is gone; release the lock.
    drop(guard);
    let (mut leases, mut pending) = (0, 0);
    for _ in 0..500 {
        let mut c = db.read().await.unwrap();
        leases = tagdrive_db::leases::list_for_user(&mut c, &uid)
            .await
            .unwrap()
            .len();
        pending = tagdrive_db::users::get(&mut c, &uid)
            .await
            .unwrap()
            .unwrap()
            .pending_bytes;
        if leases == 1 {
            break;
        }
        drop(c);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(leases, 1, "lease granted by the detached task");
    assert_eq!(
        pending, 100_000,
        "reservation handed over to the charged lease"
    );
    assert!(svc.blocks().block_path(&h).is_file());
    let mut c = db.read().await.unwrap();
    assert!(tagdrive_db::blocks::get(&mut c, h.as_bytes())
        .await
        .unwrap()
        .is_some());
}

/// H2: when the lease tx fails after a successful promote, the hash is queued for GC and the sweep removes the
/// row-less file; the reservation is refunded.
#[tokio::test]
async fn ac06_failed_lease_tx_after_promote_leaves_no_orphan() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(82).bytes(300_000);
    let h = BlockHash::of(&data);
    srv.hook("put_after_promote", "fail").await;
    let r = a.api.put_block(&h, data.clone()).await.unwrap();
    expect_error(r, StatusCode::INTERNAL_SERVER_ERROR, "injected_fault").await;
    srv.hook("put_after_promote", "off").await;
    assert!(srv.block_file(&h.to_hex()).is_file(), "promoted");
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);
    assert_eq!(srv.count("SELECT COUNT(*) FROM gc_candidates").await, 1);
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(a.api.check(&[h]).await.unwrap(), vec![h]);
    srv.advance_clock(2 * HOUR_MS).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], 1, "{rep}");
    assert!(!srv.block_file(&h.to_hex()).exists());
    assert_eq!(srv.count("SELECT COUNT(*) FROM gc_candidates").await, 0);
    // The block can be uploaded normally afterwards.
    let r = a.api.put_block(&h, data).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    srv.finish();
}

/// H2 backstop: the bounded incremental scan finds block files without a row (e.g. left by a crash between
/// promote and the lease tx) and the sweep deletes them after the grace period. Here one pass covers every
/// prefix directory.
#[tokio::test]
async fn ac06_orphan_scan_collects_rowless_block_files() {
    let srv = TestServer::start_hooked(&[("GC__ORPHAN_SCAN_DIRS", "65536")]).await;
    let a = srv.user("alice").await;
    // A real, referenced block stays.
    let kept = a.upload(a.root.id, "kept", MIB, 5).await;
    let orphan = DataGen::new(83).bytes(1000);
    let h = BlockHash::of(&orphan);
    let path = srv.block_file(&h.to_hex());
    std::fs::write(&path, &orphan).unwrap();
    let rep = srv.maintenance().await;
    assert_eq!(rep["orphans_enqueued"], 1, "{rep}");
    // A second pass does not reset the candidate's grace clock (still exactly one candidate).
    let rep = srv.maintenance().await;
    assert_eq!(rep["orphans_enqueued"], 0, "{rep}");
    srv.advance_clock(2 * HOUR_MS).await;
    srv.maintenance().await;
    assert!(!path.exists(), "orphan file removed");
    let (_, len) = a.api.download(kept.id, None).await.unwrap();
    assert_eq!(len, MIB);
    srv.finish();
}

/// Sends a request head plus `first` bytes of a body announced with `content_length`, then stalls.
async fn stalled_request(
    srv: &TestServer,
    head: &str,
    token: &str,
    content_length: usize,
    first: &[u8],
) -> TcpStream {
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{head} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {content_length}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    s.write_all(first).await.unwrap();
    s.flush().await.unwrap();
    s
}

/// Reads one HTTP response (status code and body text) from `s`.
async fn read_response(s: &mut TcpStream) -> (u16, String) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let n = tokio::time::timeout_at(deadline.into(), s.read(&mut chunk))
            .await
            .expect("response in time")
            .unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text[..end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if n == 0 || buf.len() >= end + 4 + len {
                let status = text[9..12].parse().unwrap();
                return (status, text[end + 4..].to_owned());
            }
        }
        assert!(n > 0, "connection closed before a response: {text}");
    }
}

/// H3: a slow large JSON body holds a permit only until `body_read_timeout` (408), small JSON requests need no
/// permit and are served meanwhile, a large request that cannot get a permit in time gets 503, and stalled
/// streaming bodies (block PUT, upload PATCH) end with 408 after the idle timeout.
#[tokio::test]
async fn h3_slow_bodies_time_out_without_starving_others() {
    let srv = TestServer::start_with(&[
        ("LIMITS__JSON_BODY_PERMITS", "1"),
        ("LIMITS__BODY_READ_TIMEOUT_SECS", "3"),
        ("LIMITS__JSON_PERMIT_WAIT_SECS", "1"),
        ("LIMITS__BODY_IDLE_TIMEOUT_SECS", "1"),
    ])
    .await;
    let a = srv.user("alice").await;
    let t0 = Instant::now();
    let mut slow = stalled_request(
        &srv,
        "POST /api/v1/files",
        &a.token,
        200_000,
        b"{\"blocks\":",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Small JSON requests are not blocked by the slow large one.
    for i in 0..3 {
        a.mkdir(a.root.id, &format!("d{i}")).await;
    }
    assert!(
        t0.elapsed() < Duration::from_millis(2500),
        "{:?}",
        t0.elapsed()
    );
    // A second large body cannot get the (only) permit within the wait timeout.
    let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(100_000));
    let r = a
        .api
        .request(Method::POST, "/files")
        .header("content-type", "application/json")
        .body(big.clone())
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::SERVICE_UNAVAILABLE, "busy").await;
    // The slow body runs into the read timeout.
    let (status, body) = read_response(&mut slow).await;
    assert_eq!(status, 408, "{body}");
    assert!(body.contains("body_timeout"), "{body}");
    assert!(t0.elapsed() >= Duration::from_secs(3));
    // The permit is free again: the large body is read and rejected as invalid.
    let r = a
        .api
        .request(Method::POST, "/files")
        .header("content-type", "application/json")
        .body(big)
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::UNPROCESSABLE_ENTITY, "invalid_request").await;

    // Streaming: a stalled block PUT ends with 408 and its reservation is refunded.
    let h = BlockHash::of(b"never completes");
    let mut put = stalled_request(
        &srv,
        &format!("PUT /api/v1/blocks/{h}"),
        &a.token,
        1000,
        &[1u8; 10],
    )
    .await;
    let (status, body) = read_response(&mut put).await;
    assert_eq!(status, 408, "{body}");
    assert!(body.contains("body_timeout"), "{body}");
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);

    // A stalled PATCH ends with 408; the bytes that did arrive are kept durably.
    let up = a
        .api
        .create_upload(&CreateUpload {
            parent_id: Some(a.root.id),
            name: Some("slow.bin".into()),
            size: 1000,
            on_conflict: OnConflict::Reject,
            target_node_id: None,
            base_revision_id: None,
            client_mtime: None,
        })
        .await
        .unwrap();
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let mut patch = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "PATCH /api/v1/uploads/{} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\n\
         Upload-Offset: 0\r\nContent-Length: 1000\r\n\r\n",
        up.id, a.token
    );
    patch.write_all(head.as_bytes()).await.unwrap();
    patch.write_all(&[2u8; 10]).await.unwrap();
    let (status, body) = read_response(&mut patch).await;
    assert_eq!(status, 408, "{body}");
    let st = a.api.upload_status(&up.id.to_string()).await.unwrap();
    assert_eq!(st.received_bytes, 10);
    srv.finish();
}

/// M2: overwrite sessions reserve only growth, but each may stage its full declared size; the Σ declared size of
/// a user's active sessions is capped at the quota.
#[tokio::test]
async fn m2_overwrite_sessions_staging_capped_at_quota() {
    let quota = (10 * MIB).to_string();
    let srv = TestServer::start_with(&[("QUOTA__DEFAULT_BYTES", quota.as_str())]).await;
    let a = srv.user("alice").await;
    let f = a.upload(a.root.id, "f", 6 * MIB, 7).await;
    let overwrite = || CreateUpload {
        parent_id: None,
        name: None,
        size: 6 * MIB,
        on_conflict: OnConflict::Reject,
        target_node_id: Some(f.id),
        base_revision_id: f.current_revision_id,
        client_mtime: None,
    };
    let first = a.api.create_upload(&overwrite()).await.unwrap();
    assert_eq!(srv.usage(&a.id).await.1, 0, "no growth, nothing reserved");
    let r = a
        .api
        .request(Method::POST, "/uploads")
        .json(&overwrite())
        .send()
        .await
        .unwrap();
    expect_error(r, StatusCode::INSUFFICIENT_STORAGE, "upload_staging_limit").await;
    // Aborting the first session frees its staging budget.
    let r = a
        .api
        .request(Method::DELETE, &format!("/uploads/{}", first.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let second = a.api.create_upload(&overwrite()).await.unwrap();
    let r = a
        .api
        .request(Method::DELETE, &format!("/uploads/{}", second.id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    srv.finish();
}

/// M3 over HTTP: node cap and maximum depth on folder creation, file commit and move.
#[tokio::test]
async fn m3_node_cap_and_depth_over_http() {
    let srv =
        TestServer::start_with(&[("QUOTA__MAX_NODES", "4"), ("LIMITS__MAX_DEPTH", "2")]).await;
    let a = srv.user("alice").await; // root
    let d1 = a.mkdir(a.root.id, "d1").await;
    let d2 = a.mkdir(d1.id, "d2").await; // depth 2
    let mk = |parent, name: &str| CreateFolder {
        parent_id: parent,
        name: name.into(),
        on_conflict: OnConflict::Reject,
    };
    let r = a
        .api
        .create_folder_raw(&mk(d2.id, "d3"), None)
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "max_depth_exceeded").await;
    let x = a.mkdir(a.root.id, "x").await; // 4 nodes
    let r = a
        .api
        .create_folder_raw(&mk(a.root.id, "y"), None)
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::INSUFFICIENT_STORAGE, "node_limit_exceeded").await;
    assert_eq!(body["details"]["max_nodes"], 4);
    let data = DataGen::new(3).bytes(1000);
    let h = BlockHash::of(&data);
    assert_eq!(
        a.api.put_block(&h, data).await.unwrap().status(),
        StatusCode::OK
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
    expect_error(r, StatusCode::INSUFFICIENT_STORAGE, "node_limit_exceeded").await;
    // Moving d1 (height 1) under x would put d2 at depth 3.
    let r = a
        .api
        .update_node_raw(
            d1.id,
            &UpdateNode {
                name: None,
                parent_id: Some(x.id),
                on_conflict: OnConflict::Reject,
            },
            None,
        )
        .await
        .unwrap();
    expect_error(r, StatusCode::CONFLICT, "max_depth_exceeded").await;
    srv.finish();
}

/// L4: block reads are not cacheable.
#[tokio::test]
async fn l4_block_get_is_no_store() {
    let srv = TestServer::start().await;
    let a = srv.user("alice").await;
    let data = DataGen::new(4).bytes(5000);
    let h = BlockHash::of(&data);
    assert_eq!(
        a.api.put_block(&h, data).await.unwrap().status(),
        StatusCode::OK
    );
    let r = a
        .api
        .request(Method::GET, &format!("/blocks/{h}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "private, no-store");
    srv.finish();
}
