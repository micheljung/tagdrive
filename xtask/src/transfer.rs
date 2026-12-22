//! `cargo xtask rss transfer-2g` (AC5): peak memory (`VmHWM`) of the release server while moving a 2 GiB file
//! through the block protocol and an upload session, plus full and range downloads.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState};
use tagdrive_core::{BlockHash, Hasher};
use tagdrive_testkit::client::hash_file;
use tagdrive_testkit::{temp_dir, DataGen, DriveClient, Target};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::rss::{binaries, expect_status, login, read_rss, start, Opts};

/// Length of the tail fetched by the range download.
const TAIL: u64 = 100 * 1024 * 1024;
/// Upload-session PATCH size (as the web UI).
const PATCH: usize = 8 * 1024 * 1024;

fn mb(v: u64) -> String {
    format!("{:.1} MB", v as f64 / 1e6)
}

async fn tail_hash(path: &std::path::Path, from: u64) -> Result<BlockHash, String> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    f.seek(std::io::SeekFrom::Start(from))
        .await
        .map_err(|e| e.to_string())?;
    let mut h = Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(h.finalize());
        }
        h.update(&buf[..n]);
    }
}

pub(crate) async fn transfer(o: Opts) -> Result<(), String> {
    let (binary, mock_idp) = binaries(&o)?;
    let running = start(&binary, &mock_idp).await?;
    let server = &running.server;
    let pid = server.pid();
    let browser = login(server).await?;
    let r = browser
        .post(server.url("/api/v1/tokens"))
        .header("X-TagDrive-Request", "1")
        .header("Origin", server.base_url())
        .json(&json!({"name": "rss"}))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let token: Value = expect_status(r, 201, "POST /tokens")
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let api = DriveClient::new(
        server.base_url(),
        token["token"].as_str().unwrap_or_default(),
    );
    let root = api.root().await.map_err(|e| e.to_string())?;

    let work = temp_dir();
    let src = work.path().join("src.bin");
    eprintln!("xtask rss transfer-2g: generating {} …", mb(o.bytes));
    DataGen::new(0x2_6161)
        .write_file(&src, o.bytes)
        .map_err(|e| e.to_string())?;
    let want = hash_file(&src).await.map_err(|e| e.to_string())?;
    let mut report = serde_json::Map::new();
    let mut step = |name: &str, started: Instant| -> Result<(), String> {
        let (rss, hwm) = read_rss(pid)?;
        eprintln!(
            "  {name}: {:.1} s, VmRSS {}, VmHWM {}",
            started.elapsed().as_secs_f64(),
            mb(rss),
            mb(hwm)
        );
        report.insert(
            name.into(),
            json!({"secs": started.elapsed().as_secs_f64(), "vm_rss": rss, "vm_hwm": hwm}),
        );
        Ok(())
    };

    // (a) Block protocol upload.
    let t = Instant::now();
    let (res, stats) = api
        .upload_file(&Target::new_file(root.id, "two-gib.bin"), &src)
        .await
        .map_err(|e| format!("block upload: {e}"))?;
    if stats.bytes_sent != o.bytes {
        return Err(format!("sent {} of {} bytes", stats.bytes_sent, o.bytes));
    }
    step("upload_blocks", t)?;

    // (b) Upload session (server-side chunking).
    if o.session {
        let t = Instant::now();
        let s = api
            .upload_session(
                CreateUpload {
                    parent_id: Some(root.id),
                    name: Some("two-gib-session.bin".into()),
                    size: 0,
                    on_conflict: OnConflict::Reject,
                    target_node_id: None,
                    base_revision_id: None,
                    client_mtime: None,
                },
                &src,
                PATCH,
            )
            .await
            .map_err(|e| format!("session upload: {e}"))?;
        if s.status != UploadState::Committed {
            return Err(format!("upload session ended as {s:?}"));
        }
        step("upload_session", t)?;
        let (h, n) = api
            .download(s.result_node_id.unwrap_or(res.node.id), None)
            .await
            .map_err(|e| e.to_string())?;
        if (h, n) != (want, o.bytes) {
            return Err("session upload: downloaded content differs".into());
        }
    }

    // (c) Full download.
    let t = Instant::now();
    let (h, n) = api
        .download(res.node.id, None)
        .await
        .map_err(|e| format!("download: {e}"))?;
    if (h, n) != (want, o.bytes) {
        return Err(format!("download mismatch: {n} bytes, hash {h}"));
    }
    step("download_full", t)?;

    // (d) Range download of the last 100 MiB.
    let t = Instant::now();
    let from = o.bytes.saturating_sub(TAIL);
    let mut resp = api
        .request(
            reqwest::Method::GET,
            &format!("/files/{}/content", res.node.id),
        )
        .header("range", format!("bytes={from}-"))
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() != 206 {
        return Err(format!("range download: status {}", resp.status()));
    }
    let mut hasher = Hasher::new();
    while let Some(c) = resp.chunk().await.map_err(|e| e.to_string())? {
        hasher.update(&c);
    }
    if hasher.finalize() != tail_hash(&src, from).await? {
        return Err("range download: content differs".into());
    }
    step("download_range", t)?;

    let (rss, hwm) = read_rss(pid)?;
    report.insert(
        "final".into(),
        json!({"vm_rss": rss, "vm_hwm": hwm, "limit": o.limit, "bytes": o.bytes}),
    );
    println!("{}", Value::Object(report));
    println!(
        "tagdrive transfer-2g: VmHWM = {hwm} bytes ({}), VmRSS = {rss} bytes, limit = {} bytes; BLAKE3 equal",
        mb(hwm),
        o.limit
    );
    if hwm >= o.limit {
        return Err(format!("VmHWM {hwm} >= limit {}", o.limit));
    }
    Ok(())
}
