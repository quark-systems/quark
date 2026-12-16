//! Telemetry: the level the person chose, what is in effect, and what was
//! recorded. See `docs/configuration/telemetry.md`.

use axum::extract::{Query, State};
use axum::Json;
use quark_systems::{
    ErrorBody, TelemetryEvent, TelemetryLevel, TelemetryLimit, TelemetryStatus, UpdateTelemetry,
};
use serde::Deserialize;

use super::{db, ApiError, AppState};

fn status(chosen: TelemetryLevel) -> TelemetryStatus {
    match quark_telemetry::global() {
        Some(t) => t.status(),
        // Not started (tests, tools): nothing can be sent.
        None => TelemetryStatus {
            level: chosen,
            effective: TelemetryLevel::Off,
            limit: Some(TelemetryLimit::NoKey),
            host: quark_telemetry::DEFAULT_HOST.to_owned(),
            install_id: String::new(),
            key: None,
        },
    }
}

/// The telemetry level chosen and in effect.
#[utoipa::path(
    get,
    path = "/v1/telemetry",
    tag = "daemon",
    responses((status = 200, body = TelemetryStatus))
)]
pub async fn get(State(state): State<AppState>) -> Result<Json<TelemetryStatus>, ApiError> {
    let chosen = db(&state, |s| s.telemetry_level()).await?;
    Ok(Json(status(chosen)))
}

/// Choose the telemetry level. Takes effect at once.
#[utoipa::path(
    patch,
    path = "/v1/telemetry",
    tag = "daemon",
    request_body = UpdateTelemetry,
    responses(
        (status = 200, body = TelemetryStatus),
        (status = 400, body = ErrorBody)
    )
)]
pub async fn patch(
    State(state): State<AppState>,
    Json(input): Json<UpdateTelemetry>,
) -> Result<Json<TelemetryStatus>, ApiError> {
    let level = input.level;
    let before = db(&state, |s| s.telemetry_level()).await?;
    db(&state, move |s| s.set_telemetry_level(level)).await?;
    if let Some(t) = quark_telemetry::global() {
        t.set_level(level);
        if level != before {
            t.capture(quark_telemetry::events::telemetry_level_changed(
                before, level,
            ));
        }
    }
    Ok(Json(status(level)))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct RecentQuery {
    /// At most this many, newest last. Default 100.
    pub limit: Option<usize>,
}

/// The events recorded most recently, sent or not, oldest first.
#[utoipa::path(
    get,
    path = "/v1/telemetry/recent",
    tag = "daemon",
    params(RecentQuery),
    responses((status = 200, body = [TelemetryEvent]))
)]
pub async fn recent(Query(q): Query<RecentQuery>) -> Json<Vec<TelemetryEvent>> {
    let limit = q.limit.unwrap_or(100).min(1000);
    Json(
        quark_telemetry::global()
            .map(|t| t.recent(limit))
            .unwrap_or_default(),
    )
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(get, patch, recent))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get as get_route;
    axum::Router::new()
        .route("/v1/telemetry", get_route(get).patch(patch))
        .route("/v1/telemetry/recent", get_route(recent))
}
