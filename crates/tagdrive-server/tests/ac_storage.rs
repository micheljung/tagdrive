//! AC1 (CDC blocks stored under BLAKE3 names) and AC2 (cross-user dedup without existence leaks).

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use common::drive::{random_file, MIB};
use common::{Bind, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tagdrive_core::chunk::{MAX_SIZE, MIN_SIZE};
use tagdrive_testkit::client::chunk_file;
use tagdrive_testkit::{DataGen, Target};

#[tokio::test]
async fn ac01_cdc_blocks_stored_under_blake3() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "ten", 10 * MIB, 1);
    let (res, stats) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "ten.bin"), &path)
        .await
        .unwrap();
    assert_eq!(res.node.size, 10 * MIB);
    let (_, manifest) = a.api.manifest(res.node.id).await.unwrap();
    assert_eq!(manifest.len() as u64, stats.blocks_total);
    assert!(manifest.len() > 2);
    let local = chunk_file(&path).await.unwrap();
    for (i, b) in manifest.iter().enumerate() {
        assert_eq!(b.hash, local[i].entry.hash, "deterministic boundaries");
        assert_eq!(b.offset, local[i].offset);
        if i + 1 < manifest.len() {
            assert!(
                (u64::from(MIN_SIZE)..=u64::from(MAX_SIZE)).contains(&b.size),
                "{}",
                b.size
            );
        }
        let file = srv.block_file(&b.hash.to_hex());
        let content = std::fs::read(&file).unwrap();
        assert_eq!(tagdrive_core::BlockHash::of(&content), b.hash);
        assert_eq!(content.len() as u64, b.size);
    }
    assert_eq!(srv.block_files(), manifest.len());
    let (h, n) = a.api.download(res.node.id, None).await.unwrap();
    assert_eq!(n, 10 * MIB);
    assert_eq!(h, tagdrive_testkit::client::hash_file(&path).await.unwrap());
    srv.finish();
}

#[tokio::test]
async fn ac02_cross_user_dedup_single_copy() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "twenty", 20 * MIB, 2);
    let (ra, sa) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f.bin"), &path)
        .await
        .unwrap();
    let (rb, sb) = b
        .api
        .upload_file(&Target::new_file(b.root.id, "f.bin"), &path)
        .await
        .unwrap();
    assert_eq!(sa.bytes_sent, 20 * MIB);
    // B must upload everything itself (no cross-user existence information), but storage is shared.
    assert_eq!(sb.bytes_sent, 20 * MIB);
    let (_, manifest) = a.api.manifest(ra.node.id).await.unwrap();
    let distinct: std::collections::HashSet<_> = manifest.iter().map(|m| m.hash).collect();
    assert_eq!(srv.block_files(), distinct.len());
    for h in &distinct {
        let hex = h.to_hex();
        let rows = srv
            .scalar_i64(
                "SELECT COUNT(DISTINCT owner_id) FROM revision_blocks WHERE hex(block_hash) = upper(?)",
                &[Bind::S(&hex)],
            )
            .await;
        assert_eq!(rows, 2, "two owners reference {hex}");
    }
    assert_eq!(srv.usage(&a.id).await, (20 * MIB as i64, 0));
    assert_eq!(srv.usage(&b.id).await, (20 * MIB as i64, 0));
    assert_eq!(rb.node.size, 20 * MIB);
    srv.finish();
}

#[tokio::test]
async fn ac02_no_cross_user_existence_leak() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let dir = tagdrive_testkit::temp_dir();
    let path = random_file(dir.path(), "x", 3 * MIB, 3);
    let (ra, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "x"), &path)
        .await
        .unwrap();
    let (_, manifest) = a.api.manifest(ra.node.id).await.unwrap();
    let hashes: Vec<_> = manifest.iter().map(|m| m.hash).collect();
    // check: everything missing for B, nothing for A.
    assert_eq!(b.api.check(&hashes).await.unwrap(), hashes);
    assert!(a.api.check(&hashes).await.unwrap().is_empty());
    // GET of A's block: 404 for B, 200 for A.
    let r = b
        .api
        .request(Method::GET, &format!("/blocks/{}", hashes[0]))
        .send()
        .await
        .unwrap();
    common::expect_error(r, StatusCode::NOT_FOUND, "not_found").await;
    let r = a
        .api
        .request(Method::GET, &format!("/blocks/{}", hashes[0]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // B committing A's hashes without uploading → 409 missing_blocks.
    let entries: Vec<_> = manifest
        .iter()
        .map(|m| tagdrive_core::ManifestEntry {
            hash: m.hash,
            size: m.size as u32,
        })
        .collect();
    let r = b
        .api
        .commit_raw(&Target::new_file(b.root.id, "stolen"), &entries, None)
        .await
        .unwrap();
    let body = common::expect_error(r, StatusCode::CONFLICT, "missing_blocks").await;
    assert_eq!(
        body["details"]["hashes"].as_array().unwrap().len(),
        hashes.len()
    );
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM nodes WHERE name = 'stolen'")
            .await,
        0
    );
    srv.finish();
}

#[tokio::test]
async fn ac02_put_response_identical_new_vs_existing() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let b = srv.user("bob").await;
    let data = DataGen::new(4).bytes(300_000);
    let h = tagdrive_core::BlockHash::of(&data);
    let put = |u: &common::drive::User| {
        let data = data.clone();
        let api = u.api.clone();
        async move {
            let r = api.put_block(&h, data).await.unwrap();
            let status = r.status();
            let mut headers: Vec<(String, String)> = r
                .headers()
                .iter()
                .filter(|(k, _)| k.as_str() != "date" && k.as_str() != "x-request-id")
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
                .collect();
            headers.sort();
            (status, headers, r.bytes().await.unwrap())
        }
    };
    let new = put(&a).await; // block did not exist
    let existing = put(&b).await; // exists (A's copy)
    let again = put(&a).await; // A again
    assert_eq!(new.0, StatusCode::OK);
    assert_eq!(new, existing, "status, headers and body must be identical");
    assert_eq!(new, again);
    let v: Value = serde_json::from_slice(&new.2).unwrap();
    assert_eq!(v, json!({"hash": h.to_hex(), "size": 300_000}));
    assert_eq!(srv.block_files(), 1);
    // Both are leased (possession); pending holds one charge each.
    assert_eq!(srv.usage(&a.id).await.1, 300_000);
    assert_eq!(srv.usage(&b.id).await.1, 300_000);
    srv.finish();
}

#[tokio::test]
async fn ac02_aborted_put_grants_no_possession() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let data = DataGen::new(5).bytes(1_000_000);
    let h = tagdrive_core::BlockHash::of(&data);
    // Raw HTTP/1.1: announce 1 MB, send half, then disconnect.
    let addr = srv.base().trim_start_matches("http://").to_owned();
    let token = a.token.clone();
    let half = data[..500_000].to_vec();
    tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(
            s,
            "PUT /api/v1/blocks/{h} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: 1000000\r\n\r\n"
        )
        .unwrap();
        s.write_all(&half).unwrap();
        s.flush().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        s.shutdown(std::net::Shutdown::Both).unwrap();
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    })
    .await
    .unwrap();
    srv.wait_pending(&a.id, 0).await;
    assert_eq!(a.api.check(&[h]).await.unwrap(), vec![h], "no possession");
    assert_eq!(
        srv.count("SELECT COUNT(*) FROM block_leases").await,
        0,
        "no lease"
    );
    assert_eq!(srv.count("SELECT COUNT(*) FROM blocks").await, 0);
    assert_eq!(srv.block_files(), 0);
    // A complete PUT afterwards works.
    let r = a.api.put_block(&h, data).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(a.api.check(&[h]).await.unwrap().is_empty());
    srv.finish();
}
