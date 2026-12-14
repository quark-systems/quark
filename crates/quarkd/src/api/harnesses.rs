use axum::extract::{Extension, Path, Query, State};
use axum::Json;
use quark_auth::Claims;
use quark_harness::consents::{self, Consents};
use quark_systems::{
    AgentConfigValidation, AgentRole, HarnessConsentText, HarnessInfo, HarnessModelList,
    ValidateAgentConfig,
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
    let mut infos = state.harnesses.list(q.refresh).await;
    let given = Consents::load(&consents::path(&state.layout.home));
    for h in &mut infos {
        for c in &mut h.consents {
            let g = given.get(&h.id, &c.id);
            c.given = g.is_some();
            c.given_at = g.map(|g| g.at.clone());
        }
    }
    Json(infos)
}

/// A one-time agreement harness `id` asks for on each new machine (IBM
/// Bob's license), with its text as the installed harness ships it and
/// whether a person accepted it.
#[utoipa::path(
    get,
    path = "/v1/harnesses/{id}/consents/{consent}",
    tag = "harnesses",
    params(("id" = String, Path, description = "Harness id"), ("consent" = String, Path, description = "Consent id, e.g. `license`")),
    responses((status = 200, body = HarnessConsentText), (status = 404, description = "No such harness or consent"))
)]
pub async fn consent(
    State(state): State<AppState>,
    Path((id, consent)): Path<(String, String)>,
) -> Result<Json<HarnessConsentText>, ApiError> {
    let given = Consents::load(&consents::path(&state.layout.home));
    state
        .harnesses
        .consent(&id, &consent, given.get(&id, &consent))
        .await
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// Accept harness `id`'s one-time agreement for this Quark: the person
/// calling has read it and agrees. From then on Quark writes the harness's
/// own record of it on every machine before the harness starts there, so
/// no worker stops on it. Accepting again keeps the first record.
#[utoipa::path(
    post,
    path = "/v1/harnesses/{id}/consents/{consent}",
    tag = "harnesses",
    params(("id" = String, Path, description = "Harness id"), ("consent" = String, Path, description = "Consent id, e.g. `license`")),
    responses((status = 200, body = HarnessConsentText), (status = 404, description = "No such harness or consent"))
)]
pub async fn accept(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path((id, consent)): Path<(String, String)>,
) -> Result<Json<HarnessConsentText>, ApiError> {
    if state.harnesses.consent(&id, &consent, None).await.is_none() {
        return Err(ApiError::not_found());
    }
    let path = consents::path(&state.layout.home);
    let by = claims.map(|c| c.sub.clone());
    let given = consents::give(&path, &id, &consent, by)
        .map_err(|e| ApiError::internal(format!("could not keep the consent: {e}")))?;
    tracing::info!(harness = %id, %consent, by = ?given.by, "consent accepted");
    state
        .harnesses
        .consent(&id, &consent, Some(&given))
        .await
        .map(Json)
        .ok_or_else(ApiError::not_found)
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
#[openapi(paths(list, models, validate, consent, accept))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/harnesses", get(list))
        .route("/v1/harnesses:validate", post(validate))
        .route("/v1/harnesses/{id}/models", get(models))
        .route(
            "/v1/harnesses/{id}/consents/{consent}",
            get(consent).post(accept),
        )
}
