//! The cloud account a Project's agents use, on a Quark Cluster: one of the
//! org's accounts its owner may use ([`crate::cloud_credentials`]).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::ErrorBody;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{db, ApiError, AppState};
use crate::person_agents::OwnerCloudAccount;

/// The Project's cloud account and the ones it may choose.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectCloudAccount {
    /// The chosen account's id; null when none is.
    pub account: Option<String>,
    /// The org's accounts the Project's owner may use. Empty off a Quark
    /// Cluster, or where the org has none.
    pub accounts: Vec<OwnerCloudAccount>,
    /// The chosen account is no longer one the owner may use: its agents get
    /// no credentials until another is chosen.
    pub unavailable: bool,
}

/// Choose the Project's cloud account; null takes it away.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChooseCloudAccount {
    pub account: Option<String>,
}

async fn status(state: &AppState, id: String) -> Result<ProjectCloudAccount, ApiError> {
    let account = db(state, move |s| {
        s.get_project(&id)?;
        s.project_cloud_account(&id)
    })
    .await?;
    let accounts = crate::person_agents::cloud_accounts();
    let unavailable = account
        .as_ref()
        .is_some_and(|a| !accounts.iter().any(|x| &x.id == a));
    Ok(ProjectCloudAccount {
        account,
        accounts,
        unavailable,
    })
}

/// The Project's cloud account.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/cloud-account",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = ProjectCloudAccount), (status = 404, body = ErrorBody))
)]
pub async fn get_cloud_account(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectCloudAccount>, ApiError> {
    Ok(Json(status(&state, id).await?))
}

/// Choose the Project's cloud account. Agents started from now on get an
/// hour's credentials for it at a time; running ones keep what they started
/// with.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/cloud-account",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = ChooseCloudAccount,
    responses(
        (status = 200, body = ProjectCloudAccount),
        (status = 404, body = ErrorBody),
        (status = 422, body = ErrorBody, description = "`not_allowed`: not an account the owner may use")
    )
)]
pub async fn put_cloud_account(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(choice): Json<ChooseCloudAccount>,
) -> Result<Json<ProjectCloudAccount>, ApiError> {
    if let Some(a) = &choice.account {
        if !crate::person_agents::cloud_accounts()
            .iter()
            .any(|x| &x.id == a)
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_allowed",
                "not one of the org's cloud accounts this Project's owner may use",
            ));
        }
    }
    let pid = id.clone();
    db(&state, move |s| {
        s.get_project(&pid)?;
        s.set_project_cloud_account(&pid, choice.account.as_deref())
    })
    .await?;
    Ok(Json(status(&state, id).await?))
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(get_cloud_account, put_cloud_account),
    components(schemas(ProjectCloudAccount, ChooseCloudAccount, OwnerCloudAccount))
)]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get;
    axum::Router::new().route(
        "/v1/projects/{id}/cloud-account",
        get(get_cloud_account).put(put_cloud_account),
    )
}
