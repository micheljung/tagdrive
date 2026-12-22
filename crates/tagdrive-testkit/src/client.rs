//! A small TagDrive API client for tests and `xtask` (bearer PAT): block protocol uploads with transfer statistics
//! (chunk with [`AsyncStreamChunker`] → `check` → `PUT` missing → commit), downloads, delta pulls via the block
//! endpoint and upload sessions. The M5 CLI reuses this logic.

use std::collections::HashMap;
use std::fmt;
use std::io::SeekFrom;
use std::path::Path;
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tagdrive_core::api::files::MAX_CHECK_HASHES;
use tagdrive_core::api::me::Me;
use tagdrive_core::api::{
    ChangeCursor, ChangesPage, CheckBlocksResult, CommitResult, CreateFolder, CreateLabel,
    CreateUpload, Deleted, ItemList, LabelSnapshot, LabelViewMode, ManifestBlock, ManifestPage,
    NodeSnapshot, OnConflict, Page, SetLabels, UpdateLabel, UpdateNode, UploadState, UploadStatus,
};
use tagdrive_core::chunk::AsyncStreamChunker;
use tagdrive_core::{BlockHash, Hasher, LabelId, ManifestEntry, NodeId, RevisionId};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Client error: transport failure or unexpected HTTP status (with the error body).
#[derive(Debug, Clone)]
pub struct ClientError {
    pub status: Option<u16>,
    pub code: Option<String>,
    pub message: String,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(s) => write!(f, "HTTP {s}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        Self {
            status: e.status().map(|s| s.as_u16()),
            code: None,
            message: e.to_string(),
        }
    }
}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        Self {
            status: None,
            code: None,
            message: format!("io: {e}"),
        }
    }
}

pub type ClientResult<T> = Result<T, ClientError>;

/// Byte/block counters of one transfer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferStats {
    pub file_size: u64,
    pub blocks_total: u64,
    /// Blocks sent with `PUT /blocks` (bodies in `bytes_sent`).
    pub blocks_sent: u64,
    pub bytes_sent: u64,
    /// Blocks fetched with `GET /blocks` (bodies in `bytes_fetched`).
    pub blocks_fetched: u64,
    pub bytes_fetched: u64,
}

/// Where an upload goes.
#[derive(Debug, Clone)]
pub enum Target {
    New {
        parent: NodeId,
        name: String,
        on_conflict: OnConflict,
    },
    Revision {
        node: NodeId,
        base: Option<RevisionId>,
    },
}

impl Target {
    pub fn new_file(parent: NodeId, name: impl Into<String>) -> Self {
        Self::New {
            parent,
            name: name.into(),
            on_conflict: OnConflict::Reject,
        }
    }
}

/// One chunk of a local file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalChunk {
    pub offset: u64,
    pub entry: ManifestEntry,
}

/// Chunks a local file with the server's chunker (one 4 MiB buffer).
pub async fn chunk_file(path: &Path) -> ClientResult<Vec<LocalChunk>> {
    let f = tokio::fs::File::open(path).await?;
    let mut c = AsyncStreamChunker::new(f);
    let mut out = Vec::new();
    while let Some(ch) = c.next_chunk().await? {
        out.push(LocalChunk {
            offset: ch.offset,
            entry: ManifestEntry {
                hash: ch.hash,
                size: ch.len(),
            },
        });
    }
    Ok(out)
}

/// BLAKE3 of a local file (streaming).
pub async fn hash_file(path: &Path) -> ClientResult<BlockHash> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            return Ok(h.finalize());
        }
        h.update(&buf[..n]);
    }
}

/// Error from a non-success response.
pub async fn error_of(resp: Response) -> ClientError {
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    ClientError {
        status: Some(status),
        code: body["error"].as_str().map(str::to_owned),
        message: body.to_string(),
    }
}

async fn json_ok<T: DeserializeOwned>(resp: Response) -> ClientResult<T> {
    if resp.status().is_success() {
        Ok(resp.json().await?)
    } else {
        Err(error_of(resp).await)
    }
}

/// Bearer-token API client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct DriveClient {
    http: reqwest::Client,
    base: String,
    token: String,
    client_id: Option<String>,
}

impl DriveClient {
    /// `base` = server base URL (without `/api/v1`), `token` = PAT secret.
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(600))
                .build()
                .expect("build reqwest client"),
            base: base.into().trim_end_matches('/').to_owned(),
            token: token.into(),
            client_id: None,
        }
    }

    /// Sends `X-TagDrive-Client-Id` with every request.
    pub fn with_client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Authenticated request to `/api/v1{path}`.
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut rb = self
            .http
            .request(method, format!("{}/api/v1{path}", self.base))
            .bearer_auth(&self.token);
        if let Some(id) = &self.client_id {
            rb = rb.header("x-tagdrive-client-id", id);
        }
        rb
    }

    pub async fn root(&self) -> ClientResult<NodeSnapshot> {
        json_ok(self.request(Method::GET, "/nodes/root").send().await?).await
    }

    pub async fn node(&self, id: NodeId) -> ClientResult<NodeSnapshot> {
        json_ok(
            self.request(Method::GET, &format!("/nodes/{id}"))
                .send()
                .await?,
        )
        .await
    }

    /// `POST /blocks/check` in batches; returns the missing hashes.
    pub async fn check(&self, hashes: &[BlockHash]) -> ClientResult<Vec<BlockHash>> {
        let mut missing = Vec::new();
        for batch in hashes.chunks(MAX_CHECK_HASHES) {
            let r: CheckBlocksResult = json_ok(
                self.request(Method::POST, "/blocks/check")
                    .json(&json!({ "hashes": batch }))
                    .send()
                    .await?,
            )
            .await?;
            missing.extend(r.missing);
        }
        Ok(missing)
    }

    /// Raw `PUT /blocks/{hash}`.
    pub async fn put_block(&self, hash: &BlockHash, data: Vec<u8>) -> ClientResult<Response> {
        Ok(self
            .request(Method::PUT, &format!("/blocks/{hash}"))
            .body(data)
            .send()
            .await?)
    }

    /// Raw commit of `entries` to `target` (with an optional `Idempotency-Key`).
    pub async fn commit_raw(
        &self,
        target: &Target,
        entries: &[ManifestEntry],
        idempotency_key: Option<&str>,
    ) -> ClientResult<Response> {
        let rb = match target {
            Target::New {
                parent,
                name,
                on_conflict,
            } => self.request(Method::POST, "/files").json(&json!({
                "parent_id": parent, "name": name, "on_conflict": on_conflict, "blocks": entries,
            })),
            Target::Revision { node, base } => self
                .request(Method::POST, &format!("/files/{node}/revisions"))
                .json(&json!({ "base_revision_id": base, "blocks": entries })),
        };
        let rb = match idempotency_key {
            Some(k) => rb.header("idempotency-key", k),
            None => rb,
        };
        Ok(rb.send().await?)
    }

    /// Uploads the missing blocks among `chunks` (read from `path`), adding to `stats`.
    async fn send_missing(
        &self,
        path: &Path,
        chunks: &[LocalChunk],
        stats: &mut TransferStats,
    ) -> ClientResult<()> {
        let mut first: HashMap<BlockHash, LocalChunk> = HashMap::new();
        for c in chunks {
            first.entry(c.entry.hash).or_insert(*c);
        }
        let unique: Vec<BlockHash> = {
            let mut seen = std::collections::HashSet::new();
            chunks
                .iter()
                .map(|c| c.entry.hash)
                .filter(|h| seen.insert(*h))
                .collect()
        };
        let missing = self.check(&unique).await?;
        let mut f = tokio::fs::File::open(path).await?;
        for h in missing {
            let c = first[&h];
            let mut data = vec![0u8; c.entry.size as usize];
            f.seek(SeekFrom::Start(c.offset)).await?;
            f.read_exact(&mut data).await?;
            let resp = self.put_block(&h, data).await?;
            if resp.status() != StatusCode::OK {
                return Err(error_of(resp).await);
            }
            stats.blocks_sent += 1;
            stats.bytes_sent += u64::from(c.entry.size);
        }
        Ok(())
    }

    /// Block-protocol upload of `path` to `target`: chunk → check → PUT missing → commit (with an
    /// `Idempotency-Key`). On `409 missing_blocks` (e.g. leases expired meanwhile) it re-checks and retries.
    pub async fn upload_file(
        &self,
        target: &Target,
        path: &Path,
    ) -> ClientResult<(CommitResult, TransferStats)> {
        let chunks = chunk_file(path).await?;
        let entries: Vec<ManifestEntry> = chunks.iter().map(|c| c.entry).collect();
        let mut stats = TransferStats {
            file_size: entries.iter().map(|e| u64::from(e.size)).sum(),
            blocks_total: entries.len() as u64,
            ..TransferStats::default()
        };
        let key = uuid_like();
        for attempt in 0..5 {
            self.send_missing(path, &chunks, &mut stats).await?;
            let resp = self.commit_raw(target, &entries, Some(&key)).await?;
            if resp.status().is_success() {
                return Ok((resp.json().await?, stats));
            }
            let err = error_of(resp).await;
            if err.code.as_deref() != Some("missing_blocks") || attempt == 4 {
                return Err(err);
            }
        }
        unreachable!("loop returns")
    }

    /// All manifest entries of the file's current revision (paged).
    pub async fn manifest(&self, node: NodeId) -> ClientResult<(RevisionId, Vec<ManifestBlock>)> {
        let mut out = Vec::new();
        let mut from = 0u64;
        loop {
            let page: ManifestPage = json_ok(
                self.request(
                    Method::GET,
                    &format!("/files/{node}/manifest?from={from}&limit=10000"),
                )
                .send()
                .await?,
            )
            .await?;
            out.extend(page.blocks);
            match page.next {
                Some(n) => from = n,
                None => return Ok((page.revision_id, out)),
            }
        }
    }

    /// `GET /files/{id}/content` streamed into `dest` (or discarded). Returns BLAKE3 and length of the body.
    pub async fn download(
        &self,
        node: NodeId,
        dest: Option<&Path>,
    ) -> ClientResult<(BlockHash, u64)> {
        let mut resp = self
            .request(Method::GET, &format!("/files/{node}/content"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(error_of(resp).await);
        }
        let mut out = match dest {
            Some(p) => Some(tokio::fs::File::create(p).await?),
            None => None,
        };
        let mut h = Hasher::new();
        let mut n = 0u64;
        while let Some(chunk) = resp.chunk().await? {
            h.update(&chunk);
            n += chunk.len() as u64;
            if let Some(f) = out.as_mut() {
                f.write_all(&chunk).await?;
            }
        }
        if let Some(mut f) = out {
            f.flush().await?;
        }
        Ok((h.finalize(), n))
    }

    /// Delta pull: rebuild the remote file into `dest`, reusing blocks found in the local file `old`
    /// (by hash) and fetching only the others via `GET /blocks/{hash}`.
    pub async fn pull_delta(
        &self,
        node: NodeId,
        old: &Path,
        dest: &Path,
    ) -> ClientResult<TransferStats> {
        let (_, remote) = self.manifest(node).await?;
        let local: HashMap<BlockHash, LocalChunk> = chunk_file(old)
            .await?
            .into_iter()
            .map(|c| (c.entry.hash, c))
            .collect();
        let mut src = tokio::fs::File::open(old).await?;
        let mut out = tokio::fs::File::create(dest).await?;
        let mut stats = TransferStats {
            blocks_total: remote.len() as u64,
            ..TransferStats::default()
        };
        for b in &remote {
            stats.file_size += b.size;
            if let Some(c) = local.get(&b.hash) {
                let mut data = vec![0u8; c.entry.size as usize];
                src.seek(SeekFrom::Start(c.offset)).await?;
                src.read_exact(&mut data).await?;
                out.write_all(&data).await?;
                continue;
            }
            let mut resp = self
                .request(Method::GET, &format!("/blocks/{}", b.hash))
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(error_of(resp).await);
            }
            while let Some(chunk) = resp.chunk().await? {
                stats.bytes_fetched += chunk.len() as u64;
                out.write_all(&chunk).await?;
            }
            stats.blocks_fetched += 1;
        }
        out.flush().await?;
        Ok(stats)
    }

    /// `POST /uploads`.
    pub async fn create_upload(&self, req: &CreateUpload) -> ClientResult<UploadStatus> {
        json_ok(
            self.request(Method::POST, "/uploads")
                .json(req)
                .send()
                .await?,
        )
        .await
    }

    /// One `PATCH /uploads/{id}` at `offset`.
    pub async fn patch_upload(
        &self,
        id: &str,
        offset: u64,
        data: Vec<u8>,
    ) -> ClientResult<Response> {
        Ok(self
            .request(Method::PATCH, &format!("/uploads/{id}"))
            .header("upload-offset", offset)
            .body(data)
            .send()
            .await?)
    }

    pub async fn upload_status(&self, id: &str) -> ClientResult<UploadStatus> {
        json_ok(
            self.request(Method::GET, &format!("/uploads/{id}"))
                .send()
                .await?,
        )
        .await
    }

    /// Polls `GET /uploads/{id}` until the session is no longer `processing` (or `timeout`).
    pub async fn wait_upload(&self, id: &str, timeout: Duration) -> ClientResult<UploadStatus> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let s = self.upload_status(id).await?;
            if s.status != UploadState::Processing && s.status != UploadState::Receiving {
                return Ok(s);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(s);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Upload-session upload of `path`: create, `PATCH` in `patch_size` pieces, complete, wait.
    pub async fn upload_session(
        &self,
        mut req: CreateUpload,
        path: &Path,
        patch_size: usize,
    ) -> ClientResult<UploadStatus> {
        req.size = tokio::fs::metadata(path).await?.len();
        let s = self.create_upload(&req).await?;
        let id = s.id.to_string();
        let mut f = tokio::fs::File::open(path).await?;
        let mut offset = 0u64;
        while offset < req.size {
            let n =
                usize::try_from((req.size - offset).min(patch_size as u64)).unwrap_or(patch_size);
            let mut data = vec![0u8; n];
            f.read_exact(&mut data).await?;
            let resp = self.patch_upload(&id, offset, data).await?;
            if resp.status() != StatusCode::NO_CONTENT {
                return Err(error_of(resp).await);
            }
            offset += n as u64;
        }
        let resp = self
            .request(Method::POST, &format!("/uploads/{id}/complete"))
            .send()
            .await?;
        if resp.status() != StatusCode::ACCEPTED {
            return Err(error_of(resp).await);
        }
        self.wait_upload(&id, Duration::from_secs(600)).await
    }
}

/// `?cursor=&limit=` suffix (cursors are base64url, no escaping needed).
fn page_query(cursor: Option<&str>, limit: Option<u32>) -> String {
    let mut q = Vec::new();
    if let Some(c) = cursor {
        q.push(format!("cursor={c}"));
    }
    if let Some(l) = limit {
        q.push(format!("limit={l}"));
    }
    if q.is_empty() {
        String::new()
    } else {
        format!("?{}", q.join("&"))
    }
}

fn join_query(path: &str, extra: &str) -> String {
    if extra.is_empty() {
        path.to_owned()
    } else if path.contains('?') {
        format!("{path}&{}", &extra[1..])
    } else {
        format!("{path}{extra}")
    }
}

/// Node, label, trash and change-feed endpoints (M4b).
impl DriveClient {
    /// `GET /me`.
    pub async fn me(&self) -> ClientResult<Me> {
        json_ok(self.request(Method::GET, "/me").send().await?).await
    }

    /// Fetches every page of a paged listing at `path` (which may already carry a query).
    async fn all_pages<T: DeserializeOwned>(&self, path: &str) -> ClientResult<Vec<T>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let p = join_query(path, &page_query(cursor.as_deref(), Some(1000)));
            let page: Page<T> = json_ok(self.request(Method::GET, &p).send().await?).await?;
            out.extend(page.items);
            match page.next {
                Some(n) => cursor = Some(n),
                None => return Ok(out),
            }
        }
    }

    /// One page of `GET /nodes/{id}/children`.
    pub async fn children_page(
        &self,
        id: NodeId,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> ClientResult<Page<NodeSnapshot>> {
        let p = format!("/nodes/{id}/children{}", page_query(cursor, limit));
        json_ok(self.request(Method::GET, &p).send().await?).await
    }

    /// All live children of folder `id` (ordered by name key).
    pub async fn children(&self, id: NodeId) -> ClientResult<Vec<NodeSnapshot>> {
        self.all_pages(&format!("/nodes/{id}/children")).await
    }

    /// `GET /nodes/{id}/path`: ancestors including the node, root first.
    pub async fn path(&self, id: NodeId) -> ClientResult<Vec<NodeSnapshot>> {
        let l: ItemList<NodeSnapshot> = json_ok(
            self.request(Method::GET, &format!("/nodes/{id}/path"))
                .send()
                .await?,
        )
        .await?;
        Ok(l.items)
    }

    /// One page of `GET /tree`.
    pub async fn tree_page(
        &self,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> ClientResult<Page<NodeSnapshot>> {
        let p = format!("/tree{}", page_query(cursor, limit));
        json_ok(self.request(Method::GET, &p).send().await?).await
    }

    /// Every node of the user (incl. root and trashed), ordered by id.
    pub async fn tree(&self) -> ClientResult<Vec<NodeSnapshot>> {
        self.all_pages("/tree").await
    }

    /// `POST /folders` with an optional `Idempotency-Key` (raw response).
    pub async fn create_folder_raw(
        &self,
        req: &CreateFolder,
        idempotency_key: Option<&str>,
    ) -> ClientResult<Response> {
        let mut rb = self.request(Method::POST, "/folders").json(req);
        if let Some(k) = idempotency_key {
            rb = rb.header("idempotency-key", k);
        }
        Ok(rb.send().await?)
    }

    /// `POST /folders` (with a fresh `Idempotency-Key`).
    pub async fn create_folder(
        &self,
        parent: NodeId,
        name: &str,
        on_conflict: OnConflict,
    ) -> ClientResult<NodeSnapshot> {
        let req = CreateFolder {
            parent_id: parent,
            name: name.to_owned(),
            on_conflict,
        };
        json_ok(self.create_folder_raw(&req, Some(&uuid_like())).await?).await
    }

    /// `PATCH /nodes/{id}` (raw response); `if_match` = expected version.
    pub async fn update_node_raw(
        &self,
        id: NodeId,
        req: &UpdateNode,
        if_match: Option<i64>,
    ) -> ClientResult<Response> {
        let mut rb = self
            .request(Method::PATCH, &format!("/nodes/{id}"))
            .json(req);
        if let Some(v) = if_match {
            rb = rb.header("if-match", format!("\"{v}\""));
        }
        Ok(rb.send().await?)
    }

    /// `PATCH /nodes/{id}`.
    pub async fn update_node(
        &self,
        id: NodeId,
        req: &UpdateNode,
        if_match: Option<i64>,
    ) -> ClientResult<NodeSnapshot> {
        json_ok(self.update_node_raw(id, req, if_match).await?).await
    }

    /// Rename `id` (rejecting name conflicts).
    pub async fn rename(&self, id: NodeId, name: &str) -> ClientResult<NodeSnapshot> {
        let req = UpdateNode {
            name: Some(name.to_owned()),
            ..UpdateNode::default()
        };
        self.update_node(id, &req, None).await
    }

    /// Move `id` into folder `parent` (rejecting name conflicts).
    pub async fn move_node(&self, id: NodeId, parent: NodeId) -> ClientResult<NodeSnapshot> {
        let req = UpdateNode {
            parent_id: Some(parent),
            ..UpdateNode::default()
        };
        self.update_node(id, &req, None).await
    }

    /// `DELETE /nodes/{id}`: move to the trash; returns the trashed node.
    pub async fn trash_node(&self, id: NodeId) -> ClientResult<NodeSnapshot> {
        json_ok(
            self.request(Method::DELETE, &format!("/nodes/{id}"))
                .send()
                .await?,
        )
        .await
    }

    /// `GET /labels`.
    pub async fn labels(&self) -> ClientResult<Vec<LabelSnapshot>> {
        let l: ItemList<LabelSnapshot> =
            json_ok(self.request(Method::GET, "/labels").send().await?).await?;
        Ok(l.items)
    }

    /// `POST /labels`.
    pub async fn create_label(
        &self,
        name: &str,
        color: Option<&str>,
    ) -> ClientResult<LabelSnapshot> {
        let req = CreateLabel {
            name: name.to_owned(),
            color: color.map(str::to_owned),
        };
        json_ok(
            self.request(Method::POST, "/labels")
                .json(&req)
                .send()
                .await?,
        )
        .await
    }

    /// `PATCH /labels/{id}`.
    pub async fn update_label(
        &self,
        id: LabelId,
        req: &UpdateLabel,
    ) -> ClientResult<LabelSnapshot> {
        json_ok(
            self.request(Method::PATCH, &format!("/labels/{id}"))
                .json(req)
                .send()
                .await?,
        )
        .await
    }

    /// `DELETE /labels/{id}`.
    pub async fn delete_label(&self, id: LabelId) -> ClientResult<()> {
        let resp = self
            .request(Method::DELETE, &format!("/labels/{id}"))
            .send()
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(error_of(resp).await)
        }
    }

    /// `PUT /nodes/{id}/labels`: replace the node's label set.
    pub async fn set_labels(&self, id: NodeId, labels: &[LabelId]) -> ClientResult<NodeSnapshot> {
        let req = SetLabels {
            labels: labels.to_vec(),
        };
        json_ok(
            self.request(Method::PUT, &format!("/nodes/{id}/labels"))
                .json(&req)
                .send()
                .await?,
        )
        .await
    }

    /// `POST /nodes/{id}/labels/{label_id}`.
    pub async fn assign_label(&self, id: NodeId, label: LabelId) -> ClientResult<NodeSnapshot> {
        json_ok(
            self.request(Method::POST, &format!("/nodes/{id}/labels/{label}"))
                .send()
                .await?,
        )
        .await
    }

    /// `DELETE /nodes/{id}/labels/{label_id}`.
    pub async fn unassign_label(&self, id: NodeId, label: LabelId) -> ClientResult<NodeSnapshot> {
        json_ok(
            self.request(Method::DELETE, &format!("/nodes/{id}/labels/{label}"))
                .send()
                .await?,
        )
        .await
    }

    /// `GET /labels/view` path for `labels` and `mode`.
    pub fn label_view_path(labels: &[LabelId], mode: LabelViewMode) -> String {
        let ids: Vec<String> = labels.iter().map(ToString::to_string).collect();
        let mode = match mode {
            LabelViewMode::All => "all",
            LabelViewMode::Any => "any",
        };
        format!("/labels/view?labels={}&mode={mode}", ids.join(","))
    }

    /// All pages of `GET /labels/view` (live nodes, ordered by id).
    pub async fn label_view(
        &self,
        labels: &[LabelId],
        mode: LabelViewMode,
    ) -> ClientResult<Vec<NodeSnapshot>> {
        self.all_pages(&Self::label_view_path(labels, mode)).await
    }

    /// All trash roots (`GET /trash`, ordered by trash time).
    pub async fn trash(&self) -> ClientResult<Vec<NodeSnapshot>> {
        self.all_pages("/trash").await
    }

    /// `POST /trash/{id}/restore` with an optional `Idempotency-Key` (raw response).
    pub async fn restore_raw(
        &self,
        id: NodeId,
        idempotency_key: Option<&str>,
    ) -> ClientResult<Response> {
        let mut rb = self.request(Method::POST, &format!("/trash/{id}/restore"));
        if let Some(k) = idempotency_key {
            rb = rb.header("idempotency-key", k);
        }
        Ok(rb.send().await?)
    }

    /// `POST /trash/{id}/restore` (with a fresh `Idempotency-Key`); returns the restored root.
    pub async fn restore(&self, id: NodeId) -> ClientResult<NodeSnapshot> {
        json_ok(self.restore_raw(id, Some(&uuid_like())).await?).await
    }

    /// `DELETE /trash/{id}`: returns the number of nodes deleted.
    pub async fn purge(&self, id: NodeId) -> ClientResult<u64> {
        let d: Deleted = json_ok(
            self.request(Method::DELETE, &format!("/trash/{id}"))
                .send()
                .await?,
        )
        .await?;
        Ok(d.deleted)
    }

    /// `DELETE /trash`: returns the number of nodes deleted.
    pub async fn empty_trash(&self) -> ClientResult<u64> {
        let d: Deleted = json_ok(self.request(Method::DELETE, "/trash").send().await?).await?;
        Ok(d.deleted)
    }

    /// `GET /changes/cursor`.
    pub async fn changes_cursor(&self) -> ClientResult<String> {
        let c: ChangeCursor =
            json_ok(self.request(Method::GET, "/changes/cursor").send().await?).await?;
        Ok(c.cursor)
    }

    /// `GET /changes?cursor&limit&wait` (raw response).
    pub async fn changes_raw(
        &self,
        cursor: &str,
        limit: Option<u32>,
        wait_secs: u64,
    ) -> ClientResult<Response> {
        let mut p = format!("/changes?cursor={cursor}&wait={wait_secs}");
        if let Some(l) = limit {
            p.push_str(&format!("&limit={l}"));
        }
        Ok(self.request(Method::GET, &p).send().await?)
    }

    /// `GET /changes?cursor&limit&wait`.
    pub async fn changes(
        &self,
        cursor: &str,
        limit: Option<u32>,
        wait_secs: u64,
    ) -> ClientResult<ChangesPage> {
        json_ok(self.changes_raw(cursor, limit, wait_secs).await?).await
    }
}

/// A random 128-bit hex token (idempotency keys).
pub fn uuid_like() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system RNG");
    b.iter().map(|x| format!("{x:02x}")).collect()
}
