//! `GET /files/{id}/content` into a local file with resume: the body is written to `<dest>.tdpart` and the
//! response `ETag` to `<dest>.tdpart.etag`; a later run sends `Range: bytes=<len>-` + `If-Range: <etag>` and
//! appends on `206`, or starts over on `200` (the file changed meanwhile).

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context as _};
use hyper::header::{self, HeaderName};
use hyper::{Method, StatusCode};
use serde::Serialize;
use tagdrive_core::{Hasher, NodeId};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::client::Api;
use crate::http::Body;

/// `--json` statistics of a download.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DownloadStats {
    /// Size of the downloaded file.
    pub bytes_total: u64,
    /// Body bytes received by this run.
    pub bytes_received: u64,
    /// Length of the partial file resumed from (0 = fresh download).
    pub resumed_from: u64,
    pub duration_ms: u64,
    /// BLAKE3 of the complete local file (hex).
    pub blake3: String,
    /// Revision downloaded (from the `ETag`).
    pub revision_id: String,
}

fn sidecar(dest: &Path, ext: &str) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(ext);
    PathBuf::from(s)
}

/// Path of the partial file of `dest`.
pub fn part_path(dest: &Path) -> PathBuf {
    sidecar(dest, ".tdpart")
}

/// Path of the partial file's `ETag` record.
pub fn etag_path(dest: &Path) -> PathBuf {
    sidecar(dest, ".tdpart.etag")
}

/// BLAKE3 of a local file (streaming).
pub async fn hash_file(path: &Path) -> anyhow::Result<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            return Ok(h.finalize().to_hex());
        }
        h.update(&buf[..n]);
    }
}

/// Downloads file `node` to `dest`, resuming a previous partial download.
pub async fn download(api: &Api, node: NodeId, dest: &Path) -> anyhow::Result<DownloadStats> {
    let started = Instant::now();
    let part = part_path(dest);
    let etag_file = etag_path(dest);
    let mut stats = DownloadStats::default();
    let mut allow_resume = true;
    loop {
        let prior = match (
            allow_resume,
            tokio::fs::metadata(&part).await,
            tokio::fs::read_to_string(&etag_file).await,
        ) {
            (true, Ok(m), Ok(etag)) if m.len() > 0 && !etag.trim().is_empty() => {
                Some((m.len(), etag.trim().to_owned()))
            }
            _ => None,
        };
        let mut headers: Vec<(HeaderName, String)> = Vec::new();
        if let Some((len, etag)) = &prior {
            headers.push((header::RANGE, format!("bytes={len}-")));
            headers.push((header::IF_RANGE, etag.clone()));
        }
        let mut resp = api
            .http
            .send(
                Method::GET,
                &format!("/files/{node}/content"),
                &headers,
                Body::Empty,
            )
            .await?;
        let (mut out, offset) = match resp.status {
            StatusCode::PARTIAL_CONTENT => {
                let Some((len, _)) = prior else {
                    bail!("unexpected 206 response without a range request");
                };
                let start = resp
                    .header(header::CONTENT_RANGE)
                    .and_then(|v| v.strip_prefix("bytes "))
                    .and_then(|v| v.split('-').next())
                    .and_then(|v| v.parse::<u64>().ok());
                if start != Some(len) {
                    bail!("server returned an unexpected Content-Range");
                }
                let f = tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&part)
                    .await?;
                (f, len)
            }
            StatusCode::OK => {
                let etag = resp.header(header::ETAG).unwrap_or("").to_owned();
                let f = tokio::fs::File::create(&part)
                    .await
                    .with_context(|| format!("creating {}", part.display()))?;
                tokio::fs::write(&etag_file, &etag).await?;
                (f, 0)
            }
            StatusCode::RANGE_NOT_SATISFIABLE if prior.is_some() => {
                // The partial file is not a prefix of the current revision: start over.
                allow_resume = false;
                continue;
            }
            _ => return Err(resp.into_error().await.into()),
        };
        stats.resumed_from = offset;
        stats.revision_id = resp
            .header(header::ETAG)
            .unwrap_or("")
            .trim_matches('"')
            .to_owned();
        while let Some(chunk) = resp.chunk().await? {
            out.write_all(&chunk).await?;
            stats.bytes_received += chunk.len() as u64;
        }
        out.flush().await?;
        out.sync_all().await?;
        drop(out);
        break;
    }
    tokio::fs::rename(&part, dest)
        .await
        .with_context(|| format!("moving download to {}", dest.display()))?;
    let _ = tokio::fs::remove_file(&etag_file).await;
    stats.bytes_total = tokio::fs::metadata(dest).await?.len();
    stats.blake3 = hash_file(dest).await?;
    stats.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(stats)
}
