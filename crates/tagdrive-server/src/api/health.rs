//! Liveness (`/healthz`) and readiness (`/readyz`).

use std::path::Path;

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};
use tagdrive_core::api::admin::DiskSpace;

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Process is up and serving HTTP.
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "health",
    responses((status = 200, description = "The process is up.", body = crate::openapi::Health)),
)]
pub async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

/// Ready to serve traffic: data dir writable. Low free space (`storage.min_free_bytes`) is reported as a warning but
/// does not fail readiness (downloads and deletes — which free space — must keep working).
/// Also requires OIDC discovery to have succeeded and the block directory to be writable.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "health",
    responses(
        (status = 200, description = "Ready to serve traffic.", body = crate::openapi::Ready),
        (status = 503, description = "`not_ready`: identity provider not discovered yet, or the data or block \
            directory is not writable.", body = crate::openapi::ErrorBody),
    ),
)]
pub async fn readyz(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let data_dir = state.config().storage.data_dir.clone();
    let min_free = state.config().storage.min_free_bytes;
    let (writable, free) = tokio::task::spawn_blocking(move || {
        let writable =
            probe_writable(&data_dir).and_then(|()| probe_writable(&data_dir.join("blocks")));
        (writable, free_bytes(&data_dir))
    })
    .await
    .map_err(ApiError::internal)?;

    if !state.oidc().is_ready() {
        return Err(ApiError::service_unavailable(
            "not_ready",
            "identity provider not discovered yet",
        ));
    }
    if let Err(e) = writable {
        tracing::warn!(error = %e, "readiness: data dir not writable");
        return Err(ApiError::service_unavailable(
            "not_ready",
            "data or block directory is not writable",
        ));
    }
    let mut warnings = Vec::new();
    if let Some(free) = free {
        if free < min_free {
            tracing::warn!(
                free_bytes = free,
                min_free_bytes = min_free,
                "readiness: low free space"
            );
            warnings.push("low_free_space");
        }
    }
    Ok(Json(json!({"status": "ready", "warnings": warnings})))
}

fn probe_writable(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(".readyz-probe");
    std::fs::write(&probe, b"ok")?;
    std::fs::remove_file(&probe)
}

fn free_bytes(dir: &Path) -> Option<u64> {
    disk_space(dir).map(|d| d.free_bytes)
}

/// Capacity of the volume holding `dir`.
#[cfg(unix)]
pub(crate) fn disk_space(dir: &Path) -> Option<DiskSpace> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed statvfs is a valid out-parameter; `c` is a valid NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let (frsize, blocks, bfree, bavail) = (
        st.f_frsize as u64,
        st.f_blocks as u64,
        st.f_bfree as u64,
        st.f_bavail as u64,
    );
    Some(DiskSpace {
        total_bytes: blocks * frsize,
        used_bytes: blocks.saturating_sub(bfree) * frsize,
        free_bytes: bavail * frsize,
    })
}

#[cfg(not(unix))]
pub(crate) fn disk_space(_dir: &Path) -> Option<DiskSpace> {
    None
}
