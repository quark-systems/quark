//! `GET`/`PUT /v1/process-only`: the Quark-wide, Linux-only setting
//! that starts workers on this machine in their own PID namespace
//! (see `docs/engine/process-only-isolation.md`). It is not a
//! Project setting, and workers on worker hosts and the coordinator
//! are not wrapped. The read reports whether the mode can actually
//! be used here and the named reason when it cannot; turning it on
//! while unavailable starts workers without the wrapper, with the
//! reason recorded on each launch.

use axum::Json;
use quark_isolation::check_process_only_fresh;
use quark_supervisor::process_only;
use quark_systems::{ErrorBody, ProcessOnlySetting, ProcessOnlyStatus};

use super::{ApiError, AppState};
use axum::extract::State;

async fn status(state: &AppState) -> Result<ProcessOnlyStatus, ApiError> {
    let file = process_only::path(&state.layout.home);
    let enabled = match tokio::task::spawn_blocking(move || process_only::read(&file))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
    {
        Ok(enabled) => enabled,
        Err(e) => {
            return Err(ApiError::new(
                axum::http::StatusCode::CONFLICT,
                "process_only_invalid",
                e,
            ))
        }
    };
    // Detected afresh on every read, through the same shared
    // check the supervisor runs at each launch.
    let (available, reason) = match check_process_only_fresh().await {
        Ok(_) => (true, None),
        Err(e) => (false, Some(e.to_string())),
    };
    Ok(ProcessOnlyStatus {
        enabled,
        available,
        reason,
    })
}

/// The process-only setting for workers on this machine, and whether
/// the mode can be used here.
#[utoipa::path(
    get,
    path = "/v1/process-only",
    tag = "process-only",
    responses(
        (status = 200, body = ProcessOnlyStatus),
        (status = 409, description = "`process-only.json` does not parse (`process_only_invalid`)", body = ErrorBody)
    )
)]
pub async fn get_process_only(
    State(state): State<AppState>,
) -> Result<Json<ProcessOnlyStatus>, ApiError> {
    Ok(Json(status(&state).await?))
}

/// Turn the process-only mode on or off for workers on this machine.
///
/// Takes effect at the next worker launch; running workers keep how
/// they started. Off by default. Linux only: on another system the
/// setting is stored but the mode is never used.
#[utoipa::path(
    put,
    path = "/v1/process-only",
    tag = "process-only",
    request_body = ProcessOnlySetting,
    responses(
        (status = 200, body = ProcessOnlyStatus),
        (status = 409, description = "`process-only.json` could not be written (`process_only_invalid`)", body = ErrorBody)
    )
)]
pub async fn put_process_only(
    State(state): State<AppState>,
    Json(input): Json<ProcessOnlySetting>,
) -> Result<Json<ProcessOnlyStatus>, ApiError> {
    let file = process_only::path(&state.layout.home);
    let before = process_only::read(&file).ok();
    tokio::task::spawn_blocking(move || process_only::write(&file, input.enabled))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::new(axum::http::StatusCode::CONFLICT, "process_only_invalid", e))?;
    // One line when the value changes, and only then: nothing
    // about the caller.
    if before != Some(input.enabled) {
        tracing::info!(
            from = ?before,
            to = input.enabled,
            "process-only setting changed"
        );
    }
    Ok(Json(status(&state).await?))
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_process_only, put_process_only),
    components(schemas(ProcessOnlySetting, ProcessOnlyStatus))
)]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/v1/process-only",
        axum::routing::get(get_process_only).put(put_process_only),
    )
}
