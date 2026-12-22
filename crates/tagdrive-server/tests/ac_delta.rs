//! AC3: a 1 MiB edit of a 256 MiB file transfers < 5% of the file (block protocol upload and delta pull),
//! measured by the testkit client's counters and the server's `tagdrive_block_upload_bytes_total`.

mod common;

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use common::drive::MIB;
use common::TestServer;
use tagdrive_testkit::client::hash_file;
use tagdrive_testkit::{DataGen, Target};

const SIZE: u64 = 256 * MIB;
/// 5% of the file.
const LIMIT: u64 = SIZE / 20;

const METRIC: &str = "tagdrive_block_upload_bytes_total";

/// `src` with `[offset, offset + 1 MiB)` overwritten by fresh random bytes.
fn overwrite_copy(src: &Path, dst: &Path, offset: u64, seed: u64) {
    std::fs::copy(src, dst).unwrap();
    let mut f = std::fs::OpenOptions::new().write(true).open(dst).unwrap();
    f.seek(SeekFrom::Start(offset)).unwrap();
    f.write_all(&DataGen::new(seed).bytes(MIB as usize))
        .unwrap();
}

/// `src` with 1 MiB of fresh random bytes inserted at `offset`.
fn insert_copy(src: &Path, dst: &Path, offset: u64, seed: u64) {
    let mut r = std::io::BufReader::new(std::fs::File::open(src).unwrap());
    let mut w = std::io::BufWriter::new(std::fs::File::create(dst).unwrap());
    std::io::copy(&mut (&mut r).take(offset), &mut w).unwrap();
    w.write_all(&DataGen::new(seed).bytes(MIB as usize))
        .unwrap();
    std::io::copy(&mut r, &mut w).unwrap();
    w.flush().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac03_one_mib_edit_transfers_under_5pct() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let base = dir.path().join("base");
    DataGen::new(90).write_file(&base, SIZE).unwrap();
    let (r0, s0) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "big.bin"), &base)
        .await
        .unwrap();
    assert_eq!(s0.bytes_sent, SIZE);
    assert_eq!(srv.metric(METRIC).await as u64, SIZE);

    // (a) overwrite 1 MiB in the middle.
    let edited = dir.path().join("overwrite");
    overwrite_copy(&base, &edited, SIZE / 2, 91);
    let before = srv.metric(METRIC).await as u64;
    let (r1, s1) = a
        .api
        .upload_file(
            &Target::Revision {
                node: r0.node.id,
                base: Some(r0.revision_id),
            },
            &edited,
        )
        .await
        .unwrap();
    let server_bytes = srv.metric(METRIC).await as u64 - before;
    println!(
        "AC3(a) overwrite: client sent {} bytes ({:.2}%), server received {server_bytes}",
        s1.bytes_sent,
        s1.bytes_sent as f64 * 100.0 / SIZE as f64
    );
    assert!(s1.bytes_sent < LIMIT, "{s1:?}");
    assert_eq!(server_bytes, s1.bytes_sent);
    assert_eq!(
        a.api.download(r0.node.id, None).await.unwrap().0,
        hash_file(&edited).await.unwrap()
    );

    // (b) insert 1 MiB at 100 MiB.
    let inserted = dir.path().join("insert");
    insert_copy(&edited, &inserted, 100 * MIB, 92);
    let before = srv.metric(METRIC).await as u64;
    let (r2, s2) = a
        .api
        .upload_file(
            &Target::Revision {
                node: r0.node.id,
                base: Some(r1.revision_id),
            },
            &inserted,
        )
        .await
        .unwrap();
    let server_bytes = srv.metric(METRIC).await as u64 - before;
    println!(
        "AC3(b) insert: client sent {} bytes ({:.2}%), server received {server_bytes}",
        s2.bytes_sent,
        s2.bytes_sent as f64 * 100.0 / SIZE as f64
    );
    assert!(s2.bytes_sent < LIMIT, "{s2:?}");
    assert_eq!(server_bytes, s2.bytes_sent);
    assert_eq!(r2.node.size, SIZE + MIB);
    assert_eq!(
        a.api.download(r0.node.id, None).await.unwrap().0,
        hash_file(&inserted).await.unwrap()
    );
    srv.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac03_pull_after_remote_edit_fetches_under_5pct() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let dir = tagdrive_testkit::temp_dir();
    let base = dir.path().join("base");
    DataGen::new(93).write_file(&base, SIZE).unwrap();
    let (r0, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "big.bin"), &base)
        .await
        .unwrap();
    // Remote edit (another client): 1 MiB inserted at 100 MiB.
    let edited = dir.path().join("edited");
    insert_copy(&base, &edited, 100 * MIB, 94);
    a.api
        .upload_file(
            &Target::Revision {
                node: r0.node.id,
                base: Some(r0.revision_id),
            },
            &edited,
        )
        .await
        .unwrap();
    // Second mirror still holds `base`: pull fetches only the changed blocks.
    let mirror = dir.path().join("mirror");
    let stats = a.api.pull_delta(r0.node.id, &base, &mirror).await.unwrap();
    println!(
        "AC3(c) pull: fetched {} bytes in {} blocks ({:.2}%)",
        stats.bytes_fetched,
        stats.blocks_fetched,
        stats.bytes_fetched as f64 * 100.0 / SIZE as f64
    );
    assert!(stats.bytes_fetched < LIMIT, "{stats:?}");
    assert!(stats.blocks_fetched > 0);
    assert_eq!(
        hash_file(&mirror).await.unwrap(),
        hash_file(&edited).await.unwrap()
    );
    srv.finish();
}
