//! Concurrency limits sized to the RSS budget (plan §3.2 `limits`, §3.13) and request-body timeouts:
//!
//! - `ingest_permits` (default 2): server-side chunking of completed upload sessions (one ≤ 4 MiB buffer each);
//!   owned by [`crate::service::storage::StorageService`].
//! - `json_body_permits` (default 2): large JSON bodies (commit ≤ 8 MiB, check ≤ 1 MiB) are only read while
//!   holding a permit; see [`read_json`]. Small bodies (≤ [`SMALL_BODY`], by route limit or exact
//!   `Content-Length`) need no permit, so slow large uploads can never starve small JSON requests. Waiting for a
//!   permit is bounded by `json_permit_wait_secs` (503 `busy`).
//! - `body_read_timeout_secs`: a JSON body must arrive completely within this time (408 `body_timeout`), so a
//!   slow client cannot hold a permit indefinitely.
//! - `body_idle_timeout_secs`: streaming bodies (block PUT, upload PATCH) fail with 408 `body_timeout` when no
//!   data arrives for this long ([`IdleTimeout`]).

use std::future::Future as _;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, HttpBody as _};
use axum::http::StatusCode;
use http_body_util::{BodyExt as _, Limited};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

use crate::config::LimitsConfig;
use crate::error::{ApiError, ApiResult};
use crate::service::ServiceError;

/// Bodies up to this size are read without a `json_body_permits` permit.
pub const SMALL_BODY: u64 = 64 * 1024;

/// Request-body permits and timeouts.
#[derive(Debug, Clone)]
pub struct Limits {
    json_body: Arc<Semaphore>,
    permit_wait: Duration,
    body_read: Duration,
    body_idle: Duration,
}

impl Limits {
    pub fn new(cfg: &LimitsConfig) -> Self {
        Self {
            json_body: Arc::new(Semaphore::new(cfg.json_body_permits.max(1) as usize)),
            permit_wait: Duration::from_secs(cfg.json_permit_wait_secs.max(1)),
            body_read: Duration::from_secs(cfg.body_read_timeout_secs.max(1)),
            body_idle: Duration::from_secs(cfg.body_idle_timeout_secs.max(1)),
        }
    }

    /// Waits (at most `json_permit_wait_secs`) for a JSON-body permit; 503 `busy` on timeout.
    pub async fn json_permit(&self) -> ApiResult<OwnedSemaphorePermit> {
        let started = std::time::Instant::now();
        let acquire = Arc::clone(&self.json_body).acquire_owned();
        let res = tokio::time::timeout(self.permit_wait, acquire).await;
        crate::service::metrics::observe_permit_wait("json_body", started);
        match res {
            Ok(p) => Ok(p.expect("json permit semaphore is never closed")),
            Err(_) => Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "server is busy; retry later",
            )),
        }
    }

    /// Idle timeout of streaming request bodies.
    pub fn body_idle_timeout(&self) -> Duration {
        self.body_idle
    }
}

fn body_timeout() -> ApiError {
    ServiceError::BodyTimeout.into()
}

/// Reads and parses a JSON body of at most `max` bytes. Small bodies (route limit or exact `Content-Length` ≤
/// [`SMALL_BODY`]) are read without a permit; larger ones only while holding a `json_body_permits` permit, which
/// is returned so the caller keeps it while the parsed value is alive. The whole body must arrive within
/// `body_read_timeout_secs` (408 `body_timeout`). Oversized → 413, malformed → 422, no permit in time → 503.
pub async fn read_json<T: DeserializeOwned>(
    limits: &Limits,
    body: Body,
    max: u64,
) -> ApiResult<(T, Option<OwnedSemaphorePermit>)> {
    let small = max <= SMALL_BODY || body.size_hint().exact().is_some_and(|n| n <= SMALL_BODY);
    let permit = if small {
        None
    } else {
        Some(limits.json_permit().await?)
    };
    let limit = usize::try_from(max).unwrap_or(usize::MAX);
    let collected = tokio::time::timeout(limits.body_read, Limited::new(body, limit).collect())
        .await
        .map_err(|_| body_timeout())?
        .map_err(|e| {
            if e.is::<http_body_util::LengthLimitError>() {
                ApiError::payload_too_large(format!("request body exceeds {max} bytes"))
            } else {
                ApiError::bad_request("bad_body", "could not read request body")
            }
        })?;
    let bytes = collected.to_bytes();
    let value = serde_json::from_slice(&bytes).map_err(|e| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            format!("invalid JSON body: {e}"),
        )
    })?;
    Ok((value, permit))
}

/// Set by [`IdleTimeout`] when it fired; lets a handler report 408 `body_timeout` for whatever error the
/// service derived from the failed read.
#[derive(Debug, Clone, Default)]
pub struct TimedOut(Arc<AtomicBool>);

impl TimedOut {
    pub fn fired(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// `e`, or `body_timeout` if the body read timed out.
    pub fn map(&self, e: ServiceError) -> ServiceError {
        if self.fired() {
            ServiceError::BodyTimeout
        } else {
            e
        }
    }
}

/// `AsyncRead` adapter failing with [`io::ErrorKind::TimedOut`] when the inner reader yields nothing for
/// `idle` (measured from the first read, so time spent before the consumer starts reading does not count).
pub struct IdleTimeout<R> {
    inner: R,
    idle: Duration,
    sleep: Pin<Box<Sleep>>,
    started: bool,
    timed_out: TimedOut,
}

impl<R> IdleTimeout<R> {
    pub fn new(inner: R, idle: Duration) -> (Self, TimedOut) {
        let timed_out = TimedOut::default();
        (
            Self {
                inner,
                idle,
                sleep: Box::pin(tokio::time::sleep(idle)),
                started: false,
                timed_out: timed_out.clone(),
            },
            timed_out,
        )
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for IdleTimeout<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.started {
            this.started = true;
            this.sleep.as_mut().reset(Instant::now() + this.idle);
        }
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(r) => {
                this.sleep.as_mut().reset(Instant::now() + this.idle);
                Poll::Ready(r)
            }
            Poll::Pending => match this.sleep.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    this.timed_out.0.store(true, Ordering::Relaxed);
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "request body idle timeout",
                    )))
                }
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;

    #[tokio::test]
    async fn idle_timeout_fires_only_without_data() {
        let (mut client, server) = tokio::io::duplex(64);
        let (mut r, flag) = IdleTimeout::new(server, Duration::from_millis(300));
        tokio::io::AsyncWriteExt::write_all(&mut client, b"abc")
            .await
            .unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(r.read(&mut buf).await.unwrap(), 3);
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(150)).await;
            tokio::io::AsyncWriteExt::write_all(&mut client, b"d")
                .await
                .unwrap();
            assert_eq!(
                r.read(&mut buf).await.unwrap(),
                1,
                "activity resets the timer"
            );
        }
        assert!(!flag.fired());
        let err = r.read(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(flag.fired());
        assert!(matches!(
            flag.map(ServiceError::NotFound),
            ServiceError::BodyTimeout
        ));
    }
}
