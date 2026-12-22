//! AC6: garbage collection safety (plan §3.10): unreferenced blocks removed after grace, shared blocks kept, lease
//! expiry, re-enqueue resets grace, downloads across overwrites (> 1 manifest page), crash between stage and
//! promote, and a concurrent stress over both ingest paths with GC every 50 ms.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::drive::{random_file, User, MIB};
use common::{expect_error, Bind, TestServer};
use reqwest::{Method, StatusCode};
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState};
use tagdrive_core::{BlockHash, ManifestEntry};
use tagdrive_testkit::client::{chunk_file, hash_file};
use tagdrive_testkit::{DataGen, Target};

const HOUR_MS: i64 = 3_600_000;

async fn purge(srv: &TestServer, u: &User, node: tagdrive_core::NodeId) {
    let d = srv.drive().await;
    d.trash_node(&u.caller(), node, None).await.unwrap();
    d.purge(&u.caller(), node).await.unwrap();
}

#[tokio::test]
async fn ac06_gc_removes_unreferenced() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 4 * MIB, 70);
    let (res, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    let files = srv.block_files();
    assert!(files >= 2);
    // An uploaded-but-never-committed block, too.
    let lone = DataGen::new(71).bytes(300_000);
    a.api.put_block(&BlockHash::of(&lone), lone).await.unwrap();
    purge(&srv, &a, res.node.id).await;
    assert_eq!(srv.usage(&a.id).await.0, 0, "purge reduces usage");
    // Within the grace period nothing is deleted.
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], 0, "{rep}");
    assert_eq!(srv.block_files(), files + 1);
    // Lease expires; after the grace period every unreferenced block is gone from DB and disk.
    srv.advance_clock(7 * HOUR_MS).await;
    let rep = srv.maintenance().await; // purged file's blocks are past grace; the lease just expired
    assert_eq!(rep["gc"]["blocks_deleted"], files as u64, "{rep}");
    assert_eq!(srv.block_files(), 1);
    srv.advance_clock(2 * HOUR_MS).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], 1, "{rep}");
    assert_eq!(srv.block_files(), 0);
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);
    assert_eq!(srv.count("SELECT COUNT(*) FROM gc_candidates").await, 0);
    assert!(srv.metric("tagdrive_gc_blocks_deleted_total").await >= (files + 1) as f64);
    srv.finish();
}

#[tokio::test]
async fn ac06_gc_keeps_shared_blocks() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let shared = random_file(dir.path(), "s", 3 * MIB, 72);
    let own = random_file(dir.path(), "o", 2 * MIB, 73);
    let (ra, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "s"), &shared)
        .await
        .unwrap();
    let (ra2, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "copy"), &shared)
        .await
        .unwrap();
    let (ro, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "o"), &own)
        .await
        .unwrap();
    let (rb, _) = b
        .api
        .upload_file(&Target::new_file(b.root.id, "s"), &shared)
        .await
        .unwrap();
    let shared_blocks = chunk_file(&shared).await.unwrap().len();
    let own_blocks = chunk_file(&own).await.unwrap().len();
    assert_eq!(srv.block_files(), shared_blocks + own_blocks);
    purge(&srv, &a, ra.node.id).await;
    purge(&srv, &a, ro.node.id).await;
    srv.advance_clock(2 * HOUR_MS).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], own_blocks as u64, "{rep}");
    assert_eq!(srv.block_files(), shared_blocks);
    let want = hash_file(&shared).await.unwrap();
    assert_eq!(a.api.download(ra2.node.id, None).await.unwrap().0, want);
    assert_eq!(b.api.download(rb.node.id, None).await.unwrap().0, want);
    srv.finish();
}

#[tokio::test]
async fn ac06_lease_expiry_then_commit_reports_missing() {
    let srv = TestServer::start_hooked(&[("GC__LEASE_TTL_SECS", "60")]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "f", 2 * MIB, 74);
    let chunks = chunk_file(&path).await.unwrap();
    let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
    let hashes: Vec<BlockHash> = entries.iter().map(|e| e.hash).collect();
    let bytes = std::fs::read(&path).unwrap();
    for c in &chunks {
        let s = c.offset as usize;
        a.api
            .put_block(&c.entry.hash, bytes[s..s + c.entry.size as usize].to_vec())
            .await
            .unwrap();
    }
    assert!(a.api.check(&hashes).await.unwrap().is_empty());
    srv.advance_clock(61_000).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["leases_reaped"], chunks.len() as u64, "{rep}");
    assert_eq!(srv.usage(&a.id).await.1, 0, "expired leases refunded");
    // Possession is gone (although the files are still within grace).
    assert_eq!(a.api.check(&hashes).await.unwrap(), hashes);
    let r = a
        .api
        .commit_raw(&Target::new_file(a.root.id, "f"), &entries, None)
        .await
        .unwrap();
    let body = expect_error(r, StatusCode::CONFLICT, "missing_blocks").await;
    assert_eq!(
        body["details"]["hashes"].as_array().unwrap().len(),
        hashes.len()
    );
    // The client protocol recovers: re-check, re-PUT, commit.
    let (res, stats) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f"), &path)
        .await
        .unwrap();
    assert_eq!(stats.bytes_sent, bytes.len() as u64);
    assert_eq!(
        a.api.download(res.node.id, None).await.unwrap().1,
        bytes.len() as u64
    );
    srv.finish();
}

#[tokio::test]
async fn ac06_reenqueue_resets_grace() {
    let srv =
        TestServer::start_hooked(&[("GC__LEASE_TTL_SECS", "60"), ("GC__GRACE_SECS", "120")]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(75).bytes(200_000);
    let h = BlockHash::of(&data);
    let enqueued = || async {
        srv.scalar_i64(
            "SELECT enqueued_at FROM gc_candidates WHERE hex(hash) = upper(?)",
            &[Bind::S(&h.to_hex())],
        )
        .await
    };
    a.api.put_block(&h, data.clone()).await.unwrap();
    srv.advance_clock(61_000).await; // t = 61 s: lease expired → enqueued at t1
    srv.maintenance().await;
    let t1 = enqueued().await;
    srv.advance_clock(100_000).await; // t = 161 s (t1 + 100 s < t1 + grace)
    a.api.put_block(&h, data.clone()).await.unwrap();
    srv.advance_clock(61_000).await; // t = 222 s: second lease expired → re-enqueued at t2
    let rep = srv.maintenance().await;
    let t2 = enqueued().await;
    assert!(
        t2 >= t1 + 160_000,
        "re-enqueue reset the grace clock ({t1} → {t2})"
    );
    assert_eq!(rep["gc"]["blocks_deleted"], 0);
    // Now past t1 + grace but before t2 + grace: the block must survive.
    srv.advance_clock(30_000).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], 0, "{rep}");
    assert!(srv.block_file(&h.to_hex()).exists());
    srv.advance_clock(100_000).await;
    let rep = srv.maintenance().await;
    assert_eq!(rep["gc"]["blocks_deleted"], 1, "{rep}");
    assert!(!srv.block_file(&h.to_hex()).exists());
    srv.finish();
}

/// Reads `n` bytes of the body (or less at EOF).
async fn read_some(resp: &mut reqwest::Response, out: &mut Vec<u8>, n: usize) {
    while out.len() < n {
        match resp.chunk().await.unwrap() {
            Some(c) => out.extend_from_slice(&c),
            None => return,
        }
    }
}

#[tokio::test]
async fn ac06_download_during_overwrite() {
    let srv = TestServer::start_hooked(&[("DOWNLOAD__MANIFEST_PAGE_ROWS", "16")]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let v1 = random_file(dir.path(), "v1", 40 * MIB, 76);
    let original = std::fs::read(&v1).unwrap();
    let (res, stats) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "big"), &v1)
        .await
        .unwrap();
    assert!(stats.blocks_total > 32, "file spans > 2 manifest pages");
    let id = res.node.id;
    let overwrite = |base: tagdrive_core::RevisionId, seed: u64| {
        let p = random_file(dir.path(), &format!("v{seed}"), 40 * MIB, seed);
        let api = a.api.clone();
        async move {
            api.upload_file(
                &Target::Revision {
                    node: id,
                    base: Some(base),
                },
                &p,
            )
            .await
            .unwrap()
            .0
            .revision_id
        }
    };
    // 1. Superseded revision younger than gc.grace: the download completes intact.
    let mut resp = a
        .api
        .request(Method::GET, &format!("/files/{id}/content"))
        .send()
        .await
        .unwrap();
    let mut got = Vec::new();
    read_some(&mut resp, &mut got, 1_000_000).await;
    let base = overwrite(res.revision_id, 78).await;
    srv.maintenance().await;
    read_some(&mut resp, &mut got, usize::MAX).await;
    assert_eq!(got.len(), original.len());
    assert!(got == original, "intact while within grace");
    // 2. Reaped mid-download: the connection is aborted, never served wrong bytes.
    let current = std::fs::read(dir.path().join("v78")).unwrap();
    let mut resp = a
        .api
        .request(Method::GET, &format!("/files/{id}/content"))
        .send()
        .await
        .unwrap();
    let mut got = Vec::new();
    read_some(&mut resp, &mut got, 1_000_000).await;
    let _ = overwrite(base, 79).await;
    srv.advance_clock(2 * HOUR_MS).await;
    let rep = srv.maintenance().await; // reaps the superseded revision (enqueues its blocks)
    assert!(
        rep["gc"]["revisions_reaped"].as_u64().unwrap() >= 1,
        "{rep}"
    );
    srv.advance_clock(2 * HOUR_MS).await;
    let rep = srv.maintenance().await; // deletes its blocks
    assert!(rep["gc"]["blocks_deleted"].as_u64().unwrap() > 0, "{rep}");
    let mut aborted = false;
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => got.extend_from_slice(&c),
            Ok(None) => break,
            Err(_) => {
                aborted = true;
                break;
            }
        }
    }
    assert!(
        aborted || got.len() < current.len(),
        "download must not complete"
    );
    assert!(got.len() < current.len());
    assert!(
        got == current[..got.len()],
        "only correct bytes were served"
    );
    srv.finish();
}

#[tokio::test]
async fn ac06_crash_mid_put_not_reported_present() {
    let mut srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(79).bytes(1_500_000);
    let h = BlockHash::of(&data);
    srv.hook("put_after_stage", "pause").await;
    let api = a.api.clone();
    let put = tokio::spawn(async move { api.put_block(&h, data).await });
    srv.wait_reached("put_after_stage", 1).await;
    // Staged and fsynced, but not promoted: kill -9.
    let tmp = srv.data.path().join("blocks").join(".tmp");
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 1);
    srv.crash_restart().await;
    assert!(
        put.await.unwrap().is_err(),
        "client saw the connection drop"
    );
    assert_eq!(
        a.api.check(&[h]).await.unwrap(),
        vec![h],
        "never reported present"
    );
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);
    assert_eq!(srv.count("SELECT COUNT(*) FROM block_leases").await, 0);
    assert_eq!(
        std::fs::read_dir(&tmp).unwrap().count(),
        0,
        "tmp cleared at startup"
    );
    assert_eq!(
        srv.usage(&a.id).await.1,
        0,
        "in-flight reservation dropped by recompute"
    );
    assert!(!srv.block_file(&h.to_hex()).exists());
    srv.finish();
}

/// One stress worker: `iters` overwrites of its own files, alternating block-path and upload-session uploads of
/// content assembled from a shared segment pool, each verified by a full download.
async fn stress_worker(u: Arc<User>, pool: Arc<Vec<Vec<u8>>>, iters: usize, seed: u64) {
    let dir = tagdrive_testkit::temp_dir();
    let mut g = DataGen::new(seed);
    let mut files: Vec<(tagdrive_core::NodeId, tagdrive_core::RevisionId)> = Vec::new();
    for i in 0..iters {
        let parts = 1 + g.below(3) as usize;
        let content: Vec<u8> = (0..parts)
            .flat_map(|_| pool[g.below(pool.len() as u64) as usize].clone())
            .collect();
        let path = dir.path().join(format!("c{i}"));
        std::fs::write(&path, &content).unwrap();
        let want = BlockHash::of(&content);
        let slot = (g.below(3)) as usize;
        let by_session = i % 2 == 1;
        let (node, rev) = if by_session {
            let target = files.get(slot).copied();
            let req = CreateUpload {
                parent_id: target.is_none().then_some(u.root.id),
                name: target.is_none().then(|| format!("w{seed}-{i}")),
                size: 0,
                on_conflict: OnConflict::Reject,
                target_node_id: target.map(|t| t.0),
                base_revision_id: target.map(|t| t.1),
                client_mtime: None,
            };
            let s = u.api.upload_session(req, &path, 1024 * 1024).await.unwrap();
            assert_eq!(s.status, UploadState::Committed, "{s:?}");
            (s.result_node_id.unwrap(), s.result_revision_id.unwrap())
        } else {
            let target = match files.get(slot) {
                Some(&(node, base)) => Target::Revision {
                    node,
                    base: Some(base),
                },
                None => Target::new_file(u.root.id, format!("w{seed}-{i}")),
            };
            let (r, _) = u.api.upload_file(&target, &path).await.unwrap();
            (r.node.id, r.revision_id)
        };
        match files.iter_mut().find(|f| f.0 == node) {
            Some(f) => f.1 = rev,
            None => files.push((node, rev)),
        }
        let (h, n) = u.api.download(node, None).await.unwrap();
        assert_eq!((h, n), (want, content.len() as u64), "iteration {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac06_gc_concurrent_upload_stress() {
    let srv = TestServer::start_hooked(&[
        ("GC__INTERVAL_MS", "50"),
        ("GC__GRACE_SECS", "1"),
        ("GC__LEASE_TTL_SECS", "1"),
    ])
    .await;
    let a = Arc::new(srv.user("alice").await);
    let b = Arc::new(srv.user("bob").await);
    let mut g = DataGen::new(80);
    let pool: Arc<Vec<Vec<u8>>> = Arc::new((0..4).map(|_| g.bytes(MIB as usize)).collect());
    let tasks = [
        tokio::spawn(stress_worker(Arc::clone(&a), Arc::clone(&pool), 70, 1)),
        tokio::spawn(stress_worker(Arc::clone(&a), Arc::clone(&pool), 65, 2)),
        tokio::spawn(stress_worker(Arc::clone(&b), Arc::clone(&pool), 65, 3)),
    ];
    for t in tasks {
        t.await.unwrap();
    }
    // Let leases/grace run out and GC settle (bounded wait: slow CI runners need more than grace + interval).
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let superseded = srv
            .count("SELECT COUNT(*) FROM revisions WHERE superseded_at IS NOT NULL")
            .await;
        let leases = srv.count("SELECT COUNT(*) FROM block_leases").await;
        if (superseded == 0 && leases == 0) || std::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for u in [&a, &b] {
        assert_eq!(srv.usage(&u.id).await.1, srv.model_pending(&u.id).await);
    }
    assert!(
        srv.metric("tagdrive_gc_blocks_deleted_total").await > 0.0,
        "the GC actually deleted blocks during the stress"
    );
    let live: i64 = srv
        .count("SELECT COUNT(*) FROM nodes WHERE kind = 'file'")
        .await;
    assert!(live > 0);
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM revisions WHERE superseded_at IS NOT NULL")
            .await,
        0,
        "superseded revisions reaped after grace"
    );
    srv.finish();
}
