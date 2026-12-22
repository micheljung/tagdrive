//! Test-only control surface (feature `test-hooks`, used by `tagdrive-test-server`):
//!
//! - [`Registry`]: per-[`HookPoint`] action (`pause` until released, `fail`, `panic`) and hit counters.
//! - [`OffsetClock`]: system clock plus an adjustable offset (lease/grace/retention tests without sleeping).
//! - [`router`]: unauthenticated `/__test/*` routes driving both and running one maintenance pass.
//!
//! The release `tagdrive` binary never calls [`router`] or installs a [`Registry`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tagdrive_core::{Clock, SystemClock};
use tokio::sync::Notify;

use crate::error::{ApiError, ApiResult};
use crate::hooks::HookPoint;
use crate::service::{ServiceError, ServiceResult};
use crate::state::AppState;

/// What a hook point does when hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Block until the action is changed (released).
    Pause,
    /// Return an injected error.
    Fail,
    /// Panic.
    Panic,
    /// Pass through.
    Off,
}

/// Hook actions and hit counters.
#[derive(Default)]
pub struct Registry {
    actions: Mutex<HashMap<HookPoint, Action>>,
    reached: Mutex<HashMap<HookPoint, u64>>,
    changed: Notify,
}

impl Registry {
    pub fn set(&self, point: HookPoint, action: Action) {
        self.actions
            .lock()
            .expect("hook registry poisoned")
            .insert(point, action);
        self.changed.notify_waiters();
    }

    fn action(&self, point: HookPoint) -> Action {
        self.actions
            .lock()
            .expect("hook registry poisoned")
            .get(&point)
            .copied()
            .unwrap_or(Action::Off)
    }

    /// Number of times `point` was hit.
    pub fn reached(&self, point: HookPoint) -> u64 {
        self.reached
            .lock()
            .expect("hook registry poisoned")
            .get(&point)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) async fn hit(&self, point: HookPoint) -> ServiceResult<()> {
        *self
            .reached
            .lock()
            .expect("hook registry poisoned")
            .entry(point)
            .or_default() += 1;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            match self.action(point) {
                Action::Off => return Ok(()),
                Action::Fail => return Err(ServiceError::InjectedFault(point.as_str())),
                Action::Panic => panic!("injected panic at {}", point.as_str()),
                Action::Pause => notified.await,
            }
        }
    }
}

/// System clock shifted by an adjustable offset.
#[derive(Debug, Default)]
pub struct OffsetClock {
    offset_ms: AtomicI64,
}

impl OffsetClock {
    pub fn advance_ms(&self, ms: i64) {
        self.offset_ms.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for OffsetClock {
    fn now_ms(&self) -> i64 {
        SystemClock.now_ms() + self.offset_ms.load(Ordering::SeqCst)
    }
}

/// Shared test control handles.
#[derive(Clone, Default)]
pub struct TestControl {
    pub registry: Arc<Registry>,
    pub clock: Arc<OffsetClock>,
}

#[derive(Deserialize)]
struct SetHook {
    point: String,
    action: Action,
}

#[derive(Deserialize)]
struct Advance {
    advance_ms: i64,
}

fn point(s: &str) -> ApiResult<HookPoint> {
    HookPoint::parse(s).ok_or_else(|| ApiError::bad_request("unknown_hook", s.to_owned()))
}

/// `/__test/*` routes.
pub fn router(control: TestControl) -> Router<AppState> {
    let set = {
        let c = control.clone();
        move |Json(req): Json<SetHook>| async move {
            c.registry.set(point(&req.point)?, req.action);
            ApiResult::Ok(Json(json!({"ok": true})))
        }
    };
    let reached = {
        let c = control.clone();
        move |Path(p): Path<String>| async move {
            let n = c.registry.reached(point(&p)?);
            ApiResult::Ok(Json(json!({ "reached": n })))
        }
    };
    let clock = {
        let c = control.clone();
        move |Json(req): Json<Advance>| async move {
            c.clock.advance_ms(req.advance_ms);
            Json(json!({ "now": c.clock.now_ms() }))
        }
    };
    Router::new()
        .route("/__test/hooks", post(set))
        .route("/__test/hooks/{point}", get(reached))
        .route("/__test/clock", post(clock))
        .route("/__test/maintenance", post(run_maintenance))
}

async fn run_maintenance(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let report = crate::maintenance::run_once(&state)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(
        serde_json::to_value(report).map_err(ApiError::internal)?,
    ))
}
