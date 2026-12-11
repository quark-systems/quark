//! `GET /v1/setup` and `POST /v1/setup/{id}`: the first-run checks
//! (`crate::setup`, also `quarkd doctor`) and the fixes quarkd can run.

use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::Json;

use super::{ApiError, AppState};
use crate::runtime::DaemonRuntime;
use crate::setup::{self, CheckOptions, FixOutcome, SetupReport};

fn check_options(rt: &DaemonRuntime) -> CheckOptions {
    CheckOptions {
        hosted: rt.hosted,
        github_connect_url: rt.github_connect_url.clone(),
    }
}

/// What this machine still needs before Quark can run a Project: tools
/// (git, tmux 3.2+, gh signed in, a coordinator agent signed in,
/// treehouse), optional ones (Beads, Dolt) and the home. Each
/// missing check may carry a fix.
#[utoipa::path(
    get,
    path = "/v1/setup",
    tag = "daemon",
    responses((status = 200, body = SetupReport))
)]
pub async fn report(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
) -> Json<SetupReport> {
    let opts = check_options(&rt);
    Json(setup::check_with(&state.layout.home, &state.harnesses, &opts).await)
}

/// Run check `id`'s fix, when quarkd can run it without a prompt (a
/// Homebrew or npm install, or the pinned treehouse download), and check
/// again. Sign-ins can't be run here; their fix names the command.
#[utoipa::path(
    post,
    path = "/v1/setup/{id}",
    tag = "daemon",
    params(("id" = String, Path, description = "The check's id, e.g. `tmux`")),
    responses(
        (status = 200, body = FixOutcome),
        (status = 400, description = "No such check, or no fix quarkd can run"),
    )
)]
pub async fn fix(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<FixOutcome>, ApiError> {
    let _op = rt.activity.begin_op();
    let opts = check_options(&rt);
    setup::fix_with(&state.layout.home, &state.harnesses, &id, &opts)
        .await
        .map(Json)
        .map_err(ApiError::invalid)
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(report, fix))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/setup", get(report))
        .route("/v1/setup/{id}", post(fix))
}
