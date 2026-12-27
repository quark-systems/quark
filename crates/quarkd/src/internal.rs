//! Loopback-only internal endpoints (never mounted on the hosted listener).
//!
//! Currently serves the Q7 workspace idle-probe endpoint (`GET /v1/internal/activity`),
//! which the Quark8s platform reads before deciding whether to suspend an actor.
//!
//! NOTE (platform contract): Path `/v1/internal/activity`, `version: 1`, and RFC 3339
//! UTC timestamps for `last_activity` / `next_due` are our initial contract for P3.
//! Any 5xx response or missing field means "do not suspend" (fail closed).

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use quark_systems::{DecisionState, ProjectStatus, WorkspaceActivity};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::api::{db, ApiError, AppState};
use crate::runtime::DaemonRuntime;

/// Path prefix for loopback-only internal endpoints.
pub const PREFIX: &str = "/v1/internal";

#[derive(Clone)]
pub struct InternalState {
    pub app: AppState,
    pub runtime: Arc<DaemonRuntime>,
}

/// Builds the loopback-only internal router (mounted under [`PREFIX`]).
pub fn router(app: AppState, runtime: Arc<DaemonRuntime>) -> Router {
    Router::new()
        .route("/activity", get(activity))
        .with_state(InternalState { app, runtime })
}

/// Reports whether the workspace is busy, waiting on a decision, when real
/// activity last happened, and when the earliest enabled timed rule is next due.
pub async fn activity(
    State(state): State<InternalState>,
) -> Result<Json<WorkspaceActivity>, ApiError> {
    let report = compute_activity(&state.app, &state.runtime, OffsetDateTime::now_utc()).await?;
    Ok(Json(report))
}

/// Computes the Q7 [`WorkspaceActivity`] snapshot at `now`.
///
/// Fails with an [`ApiError`] (5xx) if the projection store cannot be read so
/// callers fail closed and never suspend on a read error.
pub async fn compute_activity(
    app: &AppState,
    runtime: &DaemonRuntime,
    now: OffsetDateTime,
) -> Result<WorkspaceActivity, ApiError> {
    // 1. Store reads (fail closed on error): provisioning projects & open decisions.
    let (provisioning, open_decisions) = db(app, |s| {
        let projects = s.list_projects()?;
        let provisioning = projects
            .iter()
            .any(|p| p.status == ProjectStatus::Provisioning);
        let open_decisions = !s.list_decisions(Some(DecisionState::Open))?.is_empty();
        Ok((provisioning, open_decisions))
    })
    .await?;

    // 2. Agent turn state: coordinator open turn or worker mid-turn (NOT idle
    //    workers merely in `TaskState::Running` sitting at their prompt).
    let coordinator_busy = match &app.coordinator {
        Some(c) => c.any_in_turn().await,
        None => false,
    };
    let worker_busy = runtime.supervisor.as_ref().is_some_and(|s| s.any_in_turn());

    let busy = coordinator_busy || worker_busy || provisioning || runtime.activity.has_in_flight();

    // 3. Latest real activity: user message / terminal input / agent turn.
    //    Intentionally does NOT use the raw event log seq (which ticks on
    //    background quota checks and PR polls).
    let mut latest = runtime.activity.last_activity();
    if let Some(c) = &app.coordinator {
        if let Some(t) = c.last_turn_at().await {
            latest = max_time(latest, t);
        }
    }
    if let Some(s) = &runtime.supervisor {
        if let Some(st) = s.last_turn_at() {
            let t = OffsetDateTime::from(st);
            latest = max_time(latest, t);
        }
    }

    // 4. Earliest enabled timed rule due time (Every / At).
    // TODO: once sleep/wake cadence policy is finalized, consider filtering out
    // high-frequency `Every` rules (< 1 hour) or showing a notice about PR
    // auto-merge waiting for the next wake.
    let next_due = match &app.triggers {
        Some(t) => t.next_due(now).await,
        None => None,
    };

    Ok(WorkspaceActivity {
        version: 1,
        busy,
        waiting: open_decisions,
        last_activity: latest.and_then(|t| t.format(&Rfc3339).ok()),
        next_due: next_due.and_then(|t| t.format(&Rfc3339).ok()),
        open_writes: Some(runtime.activity.open_writes()),
    })
}

fn max_time(cur: Option<OffsetDateTime>, candidate: OffsetDateTime) -> Option<OffsetDateTime> {
    Some(match cur {
        Some(prev) if prev >= candidate => prev,
        _ => candidate,
    })
}
