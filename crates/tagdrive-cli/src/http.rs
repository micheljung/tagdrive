//! Minimal HTTP(S) transport: hyper + rustls (ring provider, native root certificates), HTTP/1.1, no redirects,
//! bearer authentication, `X-TagDrive-Client-Id`, streamed response bodies and the `{error, message, details}`
//! error body of the API.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// Time allowed until the response headers arrive (commits of large manifests can take a while).
const HEADER_TIMEOUT: Duration = Duration::from_secs(300);
/// Time allowed between two body frames.
const FRAME_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest buffered (JSON / block) response body: one maximal block plus slack.
pub const MAX_BUFFERED_BODY: usize = 8 * 1024 * 1024;

/// A non-2xx API response.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    /// Machine-readable `error` code (e.g. `revision_conflict`).
    pub code: String,
    pub message: String,
    pub details: Value,
}

impl ApiError {
    pub fn is(&self, status: u16, code: &str) -> bool {
        self.status == status && self.code == code
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {} {}: {}", self.status, self.code, self.message)?;
        if !self.details.is_null() {
            write!(f, " ({})", self.details)?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

/// `ApiError` with `status`/`code` inside an `anyhow` error, if any.
pub fn api_error(e: &anyhow::Error) -> Option<&ApiError> {
    e.chain().find_map(|c| c.downcast_ref::<ApiError>())
}

/// A response with a streamed body.
pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    body: Incoming,
}

impl Response {
    /// Next body frame's data (`None` at the end).
    pub async fn chunk(&mut self) -> anyhow::Result<Option<Bytes>> {
        loop {
            let frame = tokio::time::timeout(FRAME_TIMEOUT, self.body.frame())
                .await
                .map_err(|_| anyhow!("timed out reading response body"))?;
            match frame {
                None => return Ok(None),
                Some(f) => {
                    if let Ok(data) = f.context("reading response body")?.into_data() {
                        if !data.is_empty() {
                            return Ok(Some(data));
                        }
                    }
                }
            }
        }
    }

    /// Whole body (at most `limit` bytes).
    pub async fn bytes(mut self, limit: usize) -> anyhow::Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(c) = self.chunk().await? {
            if out.len() + c.len() > limit {
                bail!("response body exceeds {limit} bytes");
            }
            out.extend_from_slice(&c);
        }
        Ok(out)
    }

    /// `Err(ApiError)` unless 2xx.
    pub async fn ok(self) -> anyhow::Result<Self> {
        if self.status.is_success() {
            Ok(self)
        } else {
            Err(self.into_error().await.into())
        }
    }

    /// Parses the error body of a non-2xx response.
    pub async fn into_error(self) -> ApiError {
        let status = self.status.as_u16();
        let reason = self.status.canonical_reason().unwrap_or("");
        let body: Value = self
            .bytes(64 * 1024)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        ApiError {
            status,
            code: body["error"].as_str().unwrap_or("http_error").to_owned(),
            message: body["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| reason.to_owned()),
            details: body["details"].clone(),
        }
    }

    /// JSON body of a 2xx response; non-2xx → `ApiError`.
    pub async fn json<T: DeserializeOwned>(self) -> anyhow::Result<T> {
        let resp = self.ok().await?;
        let b = resp.bytes(MAX_BUFFERED_BODY).await?;
        serde_json::from_slice(&b).context("malformed JSON response")
    }

    pub fn header(&self, name: HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// Request body.
pub enum Body {
    Empty,
    Json(Vec<u8>),
    Octets(Bytes),
}

impl Body {
    pub fn json(v: &impl Serialize) -> anyhow::Result<Self> {
        Ok(Self::Json(serde_json::to_vec(v)?))
    }
}

/// Authenticated API transport. Cheap to clone.
#[derive(Clone)]
pub struct Http {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    base: String,
    token: String,
    client_id: Option<String>,
}

impl Http {
    /// `base` = server URL (without `/api/v1`), `token` = PAT.
    pub fn new(base: &str, token: &str, client_id: Option<&str>) -> anyhow::Result<Self> {
        let parsed =
            url::Url::parse(base).with_context(|| format!("invalid server URL {base:?}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("server URL must be http:// or https://");
        }
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        roots.add_parsable_certificates(native.certs);
        // ring provider (no aws-lc / OpenSSL). rustls deprecates it only for lacking post-quantum key exchange.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS protocol versions")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(Duration::from_secs(10)));
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(30))
            .build(connector);
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            client_id: client_id.map(str::to_owned),
        })
    }

    /// Sends `method /api/v1{path}` with extra `headers`.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(HeaderName, String)],
        body: Body,
    ) -> anyhow::Result<Response> {
        let mut req = Request::builder()
            .method(method.clone())
            .uri(format!("{}/api/v1{path}", self.base))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(
                header::USER_AGENT,
                HeaderValue::from_static(concat!("tagdrive-cli/", env!("CARGO_PKG_VERSION"))),
            );
        if let Some(id) = &self.client_id {
            req = req.header("x-tagdrive-client-id", id);
        }
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let body = match body {
            Body::Empty => Full::new(Bytes::new()),
            Body::Json(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Full::new(Bytes::from(b))
            }
            Body::Octets(b) => {
                req = req.header(header::CONTENT_TYPE, "application/octet-stream");
                Full::new(b)
            }
        };
        let req = req.body(body).context("build request")?;
        let resp = tokio::time::timeout(HEADER_TIMEOUT, self.client.request(req))
            .await
            .map_err(|_| anyhow!("{method} {path}: timed out"))?
            .with_context(|| format!("{method} {path}: request to {} failed", self.base))?;
        let (parts, body) = resp.into_parts();
        Ok(Response {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<Response> {
        self.send(Method::GET, path, &[], Body::Empty).await
    }

    /// `GET` and parse JSON.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        self.get(path).await?.json().await
    }

    /// Request with a JSON body, parse a JSON response.
    pub async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        headers: &[(HeaderName, String)],
        body: &impl Serialize,
    ) -> anyhow::Result<T> {
        self.send(method, path, headers, Body::json(body)?)
            .await?
            .json()
            .await
    }
}
