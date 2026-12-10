use axum::extract::{Path, Query, State};
use axum::Json;
use quark_systems::{
    AgentConfigValidation, AgentRole, HarnessInfo, HarnessModelList, ValidateAgentConfig,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::error::ApiError;
use super::AppState;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HarnessQuery {
    /// Probe the executables again instead of using the recent result.
    #[serde(default)]
    pub refresh: bool,
}

/// Every harness the daemon can run, with install state, accepted models
/// and effort, and credential health for the default account.
#[utoipa::path(
    get,
    path = "/v1/harnesses",
    tag = "harnesses",
    params(HarnessQuery),
    responses((status = 200, body = Vec<HarnessInfo>))
)]
pub async fn list(
    State(state): State<AppState>,
    Query(q): Query<HarnessQuery>,
) -> Json<Vec<HarnessInfo>> {
    Json(state.harnesses.list(q.refresh).await)
}

/// The models harness `id` offers, for a model picker: its own catalog
/// (Kiro's `--list-models`, read at most every ten minutes unless
/// `refresh`) and the models its manifest names. People may still type a
/// model the list leaves out.
#[utoipa::path(
    get,
    path = "/v1/harnesses/{id}/models",
    tag = "harnesses",
    params(("id" = String, Path, description = "Harness id"), HarnessQuery),
    responses((status = 200, body = HarnessModelList), (status = 404, description = "No such harness"))
)]
pub async fn models(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<HarnessQuery>,
) -> Result<Json<HarnessModelList>, ApiError> {
    // Read as every enabled account of the harness: each sees its own models.
    let accounts = state.accounts.model_accounts(&id).await.unwrap_or_default();
    state
        .harnesses
        .model_list(&id, q.refresh, &accounts)
        .await
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// Check an agent config before it is saved. Problems come back in the body
/// with `valid: false`, not as an error status, so a picker can show them.
#[utoipa::path(
    post,
    path = "/v1/harnesses:validate",
    tag = "harnesses",
    request_body = ValidateAgentConfig,
    responses((status = 200, body = AgentConfigValidation))
)]
pub async fn validate(
    State(state): State<AppState>,
    Json(input): Json<ValidateAgentConfig>,
) -> Json<AgentConfigValidation> {
    let role = input.role.unwrap_or(AgentRole::Worker);
    Json(state.harnesses.validate(&input.config, role))
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, models, validate))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/harnesses", get(list))
        .route("/v1/harnesses:validate", post(validate))
        .route("/v1/harnesses/{id}/models", get(models))
}
