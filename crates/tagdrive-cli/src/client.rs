//! Typed `/api/v1` calls used by the commands (node, label, block, file and change-feed endpoints).

use anyhow::{bail, Context as _};
use hyper::header::HeaderName;
use hyper::Method;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;
use tagdrive_core::api::files::MAX_CHECK_HASHES;
use tagdrive_core::api::me::Me;
use tagdrive_core::api::{
    ChangeCursor, ChangesPage, CheckBlocksResult, CommitResult, CreateFolder, CreateLabel,
    ItemList, LabelSnapshot, ManifestBlock, ManifestPage, NodeKind, NodeSnapshot, OnConflict, Page,
};
use tagdrive_core::{name, BlockHash, LabelId, ManifestEntry, NodeId, RevisionId};

use crate::http::{api_error, Body, Http, MAX_BUFFERED_BODY};

/// Header carrying the per-operation idempotency key.
pub const IDEMPOTENCY_KEY: HeaderName = HeaderName::from_static("idempotency-key");

/// Where a commit goes.
#[derive(Debug, Clone)]
pub enum Target {
    /// `POST /files`.
    New {
        parent: NodeId,
        name: String,
        on_conflict: OnConflict,
    },
    /// `POST /files/{id}/revisions` based on `base`.
    Revision {
        node: NodeId,
        base: Option<RevisionId>,
    },
}

/// One UUIDv7 per logical operation (sent as `Idempotency-Key`; retries reuse it).
pub fn new_idempotency_key() -> String {
    uuid::Uuid::now_v7().to_string()
}

fn query_escape(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// API client: [`Http`] plus typed endpoint calls.
#[derive(Clone)]
pub struct Api {
    pub http: Http,
}

impl Api {
    pub fn new(http: Http) -> Self {
        Self { http }
    }

    pub async fn me(&self) -> anyhow::Result<Me> {
        self.http.get_json("/me").await
    }

    pub async fn root(&self) -> anyhow::Result<NodeSnapshot> {
        self.http.get_json("/nodes/root").await
    }

    pub async fn node(&self, id: NodeId) -> anyhow::Result<NodeSnapshot> {
        self.http.get_json(&format!("/nodes/{id}")).await
    }

    /// Follows `next` tokens of a paged endpoint (`path` may already carry a query).
    async fn all_pages<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<Vec<T>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let url = match &cursor {
                Some(c) => format!("{path}{sep}limit=1000&cursor={}", query_escape(c)),
                None => format!("{path}{sep}limit=1000"),
            };
            let page: Page<T> = self.http.get_json(&url).await?;
            out.extend(page.items);
            match page.next {
                Some(n) => cursor = Some(n),
                None => return Ok(out),
            }
        }
    }

    /// All live children of a folder, ordered by name key.
    pub async fn children(&self, id: NodeId) -> anyhow::Result<Vec<NodeSnapshot>> {
        self.all_pages(&format!("/nodes/{id}/children")).await
    }

    /// Every node of the user (live and trashed), for resync.
    pub async fn tree(&self) -> anyhow::Result<Vec<NodeSnapshot>> {
        self.all_pages("/tree").await
    }

    /// Live child of `parent` called `name` (compared by name key).
    pub async fn child_named(
        &self,
        parent: NodeId,
        child: &str,
    ) -> anyhow::Result<Option<NodeSnapshot>> {
        let key = name::name_key(child);
        Ok(self
            .children(parent)
            .await?
            .into_iter()
            .find(|c| name::name_key(&c.name) == key))
    }

    /// Resolves a node id or a `/`-separated path from the root (empty or `/` = root).
    pub async fn resolve(&self, spec: &str) -> anyhow::Result<NodeSnapshot> {
        if let Ok(id) = spec.parse::<NodeId>() {
            return self.node(id).await;
        }
        let mut cur = self.root().await?;
        for part in spec.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if cur.kind != NodeKind::Folder {
                bail!("{:?} is not a folder", cur.name);
            }
            cur = self
                .child_named(cur.id, part)
                .await?
                .with_context(|| format!("no such file or folder: {spec}"))?;
        }
        Ok(cur)
    }

    /// `POST /folders` (with an `Idempotency-Key`).
    pub async fn create_folder(
        &self,
        parent: NodeId,
        folder: &str,
        on_conflict: OnConflict,
    ) -> anyhow::Result<NodeSnapshot> {
        let req = CreateFolder {
            parent_id: parent,
            name: folder.to_owned(),
            on_conflict,
        };
        let key = new_idempotency_key();
        self.http
            .json(Method::POST, "/folders", &[(IDEMPOTENCY_KEY, key)], &req)
            .await
    }

    pub async fn labels(&self) -> anyhow::Result<Vec<LabelSnapshot>> {
        Ok(self.http.get_json::<ItemList<_>>("/labels").await?.items)
    }

    pub async fn create_label(
        &self,
        label: &str,
        color: Option<String>,
    ) -> anyhow::Result<LabelSnapshot> {
        let req = CreateLabel {
            name: label.to_owned(),
            color,
        };
        self.http.json(Method::POST, "/labels", &[], &req).await
    }

    /// Resolves a label id or name.
    pub async fn resolve_label(&self, spec: &str) -> anyhow::Result<LabelSnapshot> {
        let all = self.labels().await?;
        let key = name::name_key(spec);
        all.into_iter()
            .find(|l| l.id.to_string() == spec || name::name_key(&l.name) == key)
            .with_context(|| format!("no such label: {spec}"))
    }

    /// `POST` (assign) or `DELETE` (unassign) `/nodes/{id}/labels/{label}`.
    pub async fn set_label(
        &self,
        node: NodeId,
        label: LabelId,
        assign: bool,
    ) -> anyhow::Result<NodeSnapshot> {
        let method = if assign { Method::POST } else { Method::DELETE };
        self.http
            .send(
                method,
                &format!("/nodes/{node}/labels/{label}"),
                &[],
                Body::Empty,
            )
            .await?
            .json()
            .await
    }

    /// `GET /labels/view` (all pages).
    pub async fn label_view(
        &self,
        labels: &[LabelId],
        any: bool,
    ) -> anyhow::Result<Vec<NodeSnapshot>> {
        let ids: Vec<String> = labels.iter().map(ToString::to_string).collect();
        let mode = if any { "any" } else { "all" };
        self.all_pages(&format!(
            "/labels/view?labels={}&mode={mode}",
            query_escape(&ids.join(","))
        ))
        .await
    }

    /// `POST /blocks/check` in batches; returns the hashes the caller does not possess.
    pub async fn check(&self, hashes: &[BlockHash]) -> anyhow::Result<Vec<BlockHash>> {
        let mut missing = Vec::new();
        for batch in hashes.chunks(MAX_CHECK_HASHES) {
            let r: CheckBlocksResult = self
                .http
                .json(
                    Method::POST,
                    "/blocks/check",
                    &[],
                    &json!({ "hashes": batch }),
                )
                .await?;
            missing.extend(r.missing);
        }
        Ok(missing)
    }

    /// `PUT /blocks/{hash}`; transport errors are retried (PUT is idempotent).
    pub async fn put_block(&self, hash: &BlockHash, data: bytes::Bytes) -> anyhow::Result<()> {
        let mut attempt = 0;
        loop {
            let r = self
                .http
                .send(
                    Method::PUT,
                    &format!("/blocks/{hash}"),
                    &[],
                    Body::Octets(data.clone()),
                )
                .await;
            match r {
                Ok(resp) => {
                    resp.ok().await?;
                    return Ok(());
                }
                Err(e) if attempt < 3 && api_error(&e).is_none() => attempt += 1,
                Err(e) => return Err(e),
            }
        }
    }

    /// `GET /blocks/{hash}`, verified against the hash.
    pub async fn get_block(&self, hash: &BlockHash) -> anyhow::Result<Vec<u8>> {
        let data = self
            .http
            .get(&format!("/blocks/{hash}"))
            .await?
            .ok()
            .await?
            .bytes(MAX_BUFFERED_BODY)
            .await?;
        if BlockHash::of(&data) != *hash {
            bail!("block {hash}: content does not match its hash");
        }
        Ok(data)
    }

    /// Commit of `entries` to `target` with `key`; transport errors are retried with the same key.
    pub async fn commit(
        &self,
        target: &Target,
        entries: &[ManifestEntry],
        client_mtime: Option<i64>,
        key: &str,
    ) -> anyhow::Result<CommitResult> {
        #[derive(Serialize)]
        struct NewFile<'a> {
            parent_id: NodeId,
            name: &'a str,
            on_conflict: OnConflict,
            blocks: &'a [ManifestEntry],
            #[serde(skip_serializing_if = "Option::is_none")]
            client_mtime: Option<i64>,
        }
        #[derive(Serialize)]
        struct Revision<'a> {
            base_revision_id: Option<RevisionId>,
            blocks: &'a [ManifestEntry],
            #[serde(skip_serializing_if = "Option::is_none")]
            client_mtime: Option<i64>,
        }
        let (path, body) = match target {
            Target::New {
                parent,
                name,
                on_conflict,
            } => (
                "/files".to_owned(),
                serde_json::to_vec(&NewFile {
                    parent_id: *parent,
                    name,
                    on_conflict: *on_conflict,
                    blocks: entries,
                    client_mtime,
                })?,
            ),
            Target::Revision { node, base } => (
                format!("/files/{node}/revisions"),
                serde_json::to_vec(&Revision {
                    base_revision_id: *base,
                    blocks: entries,
                    client_mtime,
                })?,
            ),
        };
        let mut attempt = 0;
        loop {
            let r = self
                .http
                .send(
                    Method::POST,
                    &path,
                    &[(IDEMPOTENCY_KEY, key.to_owned())],
                    Body::Json(body.clone()),
                )
                .await;
            match r {
                Ok(resp) => return resp.json().await,
                Err(e) if attempt < 3 => {
                    attempt += 1;
                    eprintln!("warning: commit failed ({e:#}); retrying");
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// All manifest entries of the file's current revision (paged).
    pub async fn manifest(
        &self,
        node: NodeId,
    ) -> anyhow::Result<(RevisionId, u64, Vec<ManifestBlock>)> {
        let mut out = Vec::new();
        let mut from = 0u64;
        loop {
            let page: ManifestPage = self
                .http
                .get_json(&format!("/files/{node}/manifest?from={from}&limit=10000"))
                .await?;
            out.extend(page.blocks);
            match page.next {
                Some(n) => from = n,
                None => return Ok((page.revision_id, page.size, out)),
            }
        }
    }

    pub async fn changes_cursor(&self) -> anyhow::Result<String> {
        Ok(self
            .http
            .get_json::<ChangeCursor>("/changes/cursor")
            .await?
            .cursor)
    }

    pub async fn changes(&self, cursor: &str) -> anyhow::Result<ChangesPage> {
        self.http
            .get_json(&format!(
                "/changes?cursor={}&limit=1000",
                query_escape(cursor)
            ))
            .await
    }
}
