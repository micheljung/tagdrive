//! Observability (plan §7): every listed Prometheus metric is exposed on the metrics listener, secrets never reach
//! the server log, and finished upload-session rows are removed by retention.

mod common;

use std::time::Duration;

use common::drive::{random_file, MIB};
use common::{plain, set_cookie_value, Browser, TestServer, HOUR_MS, SESSION_COOKIE};
use reqwest::StatusCode;
use tagdrive_core::api::{CreateUpload, OnConflict, UploadState};
use tagdrive_core::NodeId;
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

/// Counters and gauges (rendered as `name{..} v` or `name v`).
const PLAIN: &[&str] = &[
    "tagdrive_http_requests_total",
    "tagdrive_block_upload_bytes_total",
    "tagdrive_block_download_bytes_total",
    "tagdrive_blocks_dedup_hits_total",
    "tagdrive_commit_total",
    "tagdrive_gc_candidates",
    "tagdrive_upload_sessions_active",
    "tagdrive_leases_active",
    "tagdrive_pending_bytes_total",
    "process_resident_memory_bytes",
];

/// Histograms (rendered as `name_bucket`, `name_sum`, `name_count`).
const HISTOGRAMS: &[&str] = &[
    "tagdrive_http_request_duration_seconds",
    "tagdrive_gc_run_duration_seconds",
    "tagdrive_permit_wait_seconds",
    "tagdrive_db_tx_duration_seconds",
];

#[tokio::test]
async fn ac_metrics_exposed() {
    let srv = TestServer::start_hooked(&[]).await;
    let a = srv.user("alice").await;
    let tmp = tagdrive_testkit::temp_dir();
    // Block protocol twice with the same content (second upload is a dedup hit), a download, an upload session
    // (ingest permit) and one maintenance pass (GC run).
    let f = random_file(tmp.path(), "f.bin", 3 * MIB, 7);
    let (c, _) = a
        .api
        .upload_file(&Target::new_file(a.root.id, "f.bin"), &f)
        .await
        .unwrap();
    a.api
        .upload_file(&Target::new_file(a.root.id, "g.bin"), &f)
        .await
        .unwrap();
    let out = tmp.path().join("out.bin");
    a.api.download(c.node.id, Some(&out)).await.unwrap();
    let (_, blocks) = a.api.manifest(c.node.id).await.unwrap();
    let r = a
        .api
        .request(reqwest::Method::GET, &format!("/blocks/{}", blocks[0].hash))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.bytes().await.unwrap();
    let s = a
        .api
        .upload_session(new_upload(a.root.id, "s.bin", 0), &f, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(s.status, UploadState::Committed);
    srv.maintenance().await;
    // An uncommitted PUT keeps its direct lease (and pending charge) until commit or lease expiry.
    let loose = vec![9u8; 1000];
    let r = a
        .api
        .put_block(&tagdrive_core::BlockHash::of(&loose), loose)
        .await
        .unwrap();
    assert!(r.status().is_success());

    let text = srv.metrics_text().await;
    let has = |l: &str, name: &str| {
        l.strip_prefix(name)
            .is_some_and(|r| r.starts_with(' ') || r.starts_with('{'))
    };
    let mut missing = Vec::new();
    for name in PLAIN {
        if !text.lines().any(|l| has(l, name)) {
            missing.push((*name).to_owned());
        }
    }
    for name in HISTOGRAMS {
        if !text.lines().any(|l| has(l, &format!("{name}_bucket"))) {
            missing.push(format!("{name} (histogram)"));
        }
    }
    assert!(
        missing.is_empty(),
        "missing metrics {missing:?} in:\n{text}"
    );
    for kind in ["commit", "upload_commit", "block_lease"] {
        assert!(
            text.contains(&format!(
                "tagdrive_db_tx_duration_seconds_count{{kind=\"{kind}\"}}"
            )),
            "db tx kind {kind}:\n{text}"
        );
    }
    assert!(
        text.contains("tagdrive_permit_wait_seconds_count{kind=\"ingest\"}"),
        "{text}"
    );
    assert!(
        text.contains(
            "tagdrive_http_requests_total{route=\"/api/v1/blocks/check\",status=\"200\"}"
        ),
        "route-template labels:\n{text}"
    );
    assert!(srv.metric("process_resident_memory_bytes").await > 1_000_000.0);
    assert_eq!(srv.metric("tagdrive_upload_sessions_active").await, 0.0);
    assert_eq!(srv.metric("tagdrive_leases_active").await, 1.0);
    assert_eq!(srv.metric("tagdrive_pending_bytes_total").await, 1000.0);
    srv.finish();
}

#[tokio::test]
async fn ac_logs_no_secrets() {
    let srv = TestServer::start_hooked(&[]).await;
    // Manual login flow to capture the authorization code, state and session cookie values.
    let b = Browser::new();
    let authorize = b.start_login(&srv, "/auth/login?login_hint=alice").await;
    let callback = b.authorize(&authorize).await;
    let query: Vec<(String, String)> = url::Url::parse(&callback)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let param = |k: &str| {
        query
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    let (code, state) = (param("code"), param("state"));
    let r = b.client.get(&callback).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let session = set_cookie_value(r.headers(), SESSION_COOKIE).expect("session cookie");
    let (_, pat) = srv.create_token(&b, "cli").await;
    // Use the PAT (success) and a wrong bearer token (failure path).
    let ok = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&pat)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let bad = format!("{pat}x");
    let r = plain()
        .get(srv.url("/api/v1/me"))
        .bearer_auth(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Let the log writer flush.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let logs = srv.proc.logs();
    assert!(
        logs.contains("tagdrive listening"),
        "log capture works:\n{logs}"
    );
    let secrets = [
        ("PAT", pat.as_str()),
        ("wrong bearer", bad.as_str()),
        ("session cookie", session.as_str()),
        ("authorization code", code.as_str()),
        ("OIDC state", state.as_str()),
        ("client secret", srv.idp.client_secret()),
    ];
    for (what, value) in secrets {
        assert!(value.len() >= 8, "{what} too short to grep for");
        assert!(!logs.contains(value), "{what} found in server log:\n{logs}");
    }
    srv.finish();
}

#[tokio::test]
async fn upload_finished_sessions_retention() {
    let srv = TestServer::start_hooked(&[("UPLOAD__FINISHED_RETENTION_HOURS", "48")]).await;
    let a = srv.user("alice").await;
    let tmp = tagdrive_testkit::temp_dir();
    let f = random_file(tmp.path(), "f.bin", MIB, 3);
    let done = a
        .api
        .upload_session(new_upload(a.root.id, "done.bin", 0), &f, 256 * 1024)
        .await
        .unwrap();
    assert_eq!(done.status, UploadState::Committed);
    let open = a
        .api
        .create_upload(&new_upload(a.root.id, "open.bin", 10))
        .await
        .unwrap();
    assert_eq!(srv.maintenance().await["uploads_pruned"], 0);

    // 47 h later: retention not reached; the idle `receiving` session expires (24 h TTL) → aborted now.
    srv.advance_clock(47 * HOUR_MS).await;
    let r = srv.maintenance().await;
    assert_eq!(r["uploads_pruned"], 0, "{r}");
    assert_eq!(r["uploads_expired"], 1, "{r}");
    assert_eq!(
        a.api
            .upload_status(&done.id.to_string())
            .await
            .unwrap()
            .status,
        UploadState::Committed
    );

    // 2 h later: the committed row (49 h idle) is pruned; the aborted one (2 h idle) stays.
    srv.advance_clock(2 * HOUR_MS).await;
    let r = srv.maintenance().await;
    assert_eq!(r["uploads_pruned"], 1, "{r}");
    let err = a.api.upload_status(&done.id.to_string()).await.unwrap_err();
    assert_eq!(err.status, Some(404), "{err}");
    assert_eq!(
        a.api
            .upload_status(&open.id.to_string())
            .await
            .unwrap()
            .status,
        UploadState::Aborted
    );

    srv.advance_clock(48 * HOUR_MS).await;
    assert_eq!(srv.maintenance().await["uploads_pruned"], 1);
    assert_eq!(
        srv.scalar_i64("SELECT COUNT(*) FROM upload_sessions", &[])
            .await,
        0
    );
    // The committed file itself is untouched.
    assert_eq!(a.api.children(a.root.id).await.unwrap().len(), 1);
    srv.finish();
}
