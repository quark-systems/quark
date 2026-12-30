//! `GET /v1/system-health`: whether Quark can do work right now, in plain
//! words (`crate::system_health`).

use std::sync::Arc;

use axum::extract::{Extension, Query, State};
use axum::Json;
use serde::Deserialize;
use utoipa::IntoParams;

use super::AppState;
use crate::runtime::DaemonRuntime;
use crate::system_health::{Probe, SystemHealth};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HealthQuery {
    /// Only what touches this Project (and what touches every Project).
    pub project: Option<String>,
    /// Run this machine's setup checks again now instead of using the last
    /// reading (they are read at most every 10 minutes otherwise).
    #[serde(default)]
    pub fresh: bool,
}

/// The probe for this daemon.
pub fn probe(state: &AppState, rt: &DaemonRuntime) -> Probe {
    Probe {
        store: state.store.clone(),
        accounts: state.accounts.clone(),
        engine: Some(state.engine.clone()),
        events: state.events.clone(),
        harnesses: state.harnesses.clone(),
        home: state.layout.home.clone(),
        hosted: rt.hosted,
        memory: rt.memory.clone(),
        github_connect_url: rt.github_connect_url.clone(),
        places: rt.places.clone(),
        pressure_hold: rt.pressure_hold.clone(),
    }
}

/// Whether Quark can do work now: `ok`, `degraded` (some work is slow or
/// waits) or `down` (new workers can't start), a one-sentence headline,
/// and each problem with what it means for the person's work, what Quark is
/// doing about it, and what to do. Covers worker hosts (and their automatic
/// repair), workers waiting for room or blocked, workers that failed to
/// start in the last 15 minutes, signed-out or exhausted accounts, and this
/// machine's required setup. The app reads it about every 30 seconds.
#[utoipa::path(
    get,
    path = "/v1/system-health",
    tag = "daemon",
    params(HealthQuery),
    responses((status = 200, body = SystemHealth))
)]
pub async fn read(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Query(q): Query<HealthQuery>,
) -> Json<SystemHealth> {
    let h = probe(&state, &rt).read(q.fresh).await;
    Json(match q.project {
        Some(p) => h.for_project(&p),
        None => h,
    })
}

/// Dismiss the "Quark was killed / stopped unexpectedly" notice.
/// It also ends by itself after a day.
#[utoipa::path(
    post,
    path = "/v1/system-health:dismiss",
    tag = "daemon",
    responses((status = 200, body = SystemHealth))
)]
pub async fn dismiss(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
) -> Json<SystemHealth> {
    crate::startup_notice::clear_notice(&state.layout.home);
    Json(probe(&state, &rt).read(false).await)
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(read, dismiss))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/system-health", get(read))
        .route("/v1/system-health:dismiss", post(dismiss))
}
