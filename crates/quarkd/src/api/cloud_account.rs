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
    /// The AWS region the Project chose for its account; null uses the
    /// account's `default_region`. Agents started from now on get it.
    pub region: Option<String>,
}

/// Choose the Project's cloud account (null takes it away) and its region
/// there (null or absent: the account's default).
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChooseCloudAccount {
    pub account: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
}

/// An AWS region code, such as `us-west-2` or `ap-southeast-1`.
fn region_ok(r: &str) -> bool {
    let parts: Vec<&str> = r.split('-').collect();
    parts.len() >= 3
        && parts[0].len() == 2
        && parts.iter().all(|p| !p.is_empty())
        && parts[..parts.len() - 1]
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_lowercase()))
        && parts[parts.len() - 1].bytes().all(|b| b.is_ascii_digit())
        && r.len() <= 32
}

async fn status(state: &AppState, id: String) -> Result<ProjectCloudAccount, ApiError> {
    let (account, region) = db(state, move |s| {
        s.get_project(&id)?;
        Ok((s.project_cloud_account(&id)?, s.project_cloud_region(&id)?))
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
        region,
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

/// Choose the Project's cloud account and its region there. Agents ask for
/// an hour's credentials at a time, so every agent uses the account chosen
/// now; the region is set when an agent starts.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/cloud-account",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = ChooseCloudAccount,
    responses(
        (status = 200, body = ProjectCloudAccount),
        (status = 400, body = ErrorBody, description = "`bad_region`: not an AWS region code"),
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
    let region = choice.region.filter(|r| !r.trim().is_empty());
    if let Some(r) = &region {
        if !region_ok(r) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_region",
                "not an AWS region code, such as us-west-2",
            ));
        }
    }
    let pid = id.clone();
    db(&state, move |s| {
        s.get_project(&pid)?;
        s.set_project_cloud_account(&pid, choice.account.as_deref())?;
        s.set_project_cloud_region(&pid, region.as_deref())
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

#[cfg(test)]
mod tests {
    #[test]
    fn region_codes() {
        for ok in [
            "us-west-2",
            "ap-southeast-1",
            "us-gov-west-1",
            "eu-central-2",
        ] {
            assert!(super::region_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "us",
            "us-west",
            "US-WEST-2",
            "us-west-2'; id",
            "us--2",
            "use1",
        ] {
            assert!(!super::region_ok(bad), "{bad}");
        }
    }
}
