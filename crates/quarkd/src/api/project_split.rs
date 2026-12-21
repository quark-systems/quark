//! Splitting a Project into teams where it lives (quark#614):
//! `GET`, `PUT` and `DELETE /v1/projects/{id}/split`, and its preview.
//!
//! The plan is a [`quark_systems::SplitSpec`] kept with a revision, so the
//! coordinator and people can both change it. The Project itself becomes the
//! program office and keeps what no team takes. Nothing here changes the
//! Project.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_auth::Claims;
use quark_systems::{
    BundleManifest, ErrorBody, Project, ProjectSplit, SaveProjectSplit, SplitSpec, SplitState,
};
use utoipa::OpenApi;

use super::{db, ApiError, AppState};
use crate::project_export::{self, Sources};

#[derive(OpenApi)]
#[openapi(
    paths(get_split, save_split, discard_split, preview_split),
    components(schemas(ProjectSplit, SaveProjectSplit, SplitState))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/v1/projects/{id}/split",
            axum::routing::get(get_split)
                .put(save_split)
                .delete(discard_split),
        )
        .route(
            "/v1/projects/{id}/split/preview",
            axum::routing::get(preview_split),
        )
}

/// The plan to split the Project into teams.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectSplit),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn get_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectSplit>, ApiError> {
    plan(&state, &id).await.map(Json)
}

/// Write the plan to split the Project, or change it.
///
/// Each target becomes a team with the repos, issues (by id or label),
/// memories and library artifacts it names; the Project keeps the rest and
/// becomes their program office. `revision` is the plan this changes, 0 for
/// a first one. The plan is checked against the Project before it is saved.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SaveProjectSplit,
    responses(
        (status = 200, body = ProjectSplit),
        (status = 400, body = ErrorBody, description = "A team names something the Project does not have, two teams take the same item, or this Project cannot be split"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The plan changed since `revision`")
    )
)]
pub async fn save_split(
    State(state): State<AppState>,
    claims: Option<axum::Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<SaveProjectSplit>,
) -> Result<Json<ProjectSplit>, ApiError> {
    let by = super::owners::caller_as_owner(claims.as_deref()).map_or("you".into(), |o| o.name);
    let project = db(&state, {
        let id = id.clone();
        move |s| s.get_project(&id)
    })
    .await?;
    check(&state, &project, &input.spec).await?;
    db(&state, move |s| {
        s.save_project_split(&id, input.revision, &input.spec, &by)
    })
    .await
    .map(Json)
}

/// Discard the plan to split the Project.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn discard_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if db(&state, move |s| s.discard_project_split(&id)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// What the plan would do now: each team's counts, the dependencies that
/// become links between Projects, what the Project keeps (`left_behind`),
/// and what stands in the way (`checks`).
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split/preview",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = BundleManifest),
        (status = 400, body = ErrorBody, description = "The plan no longer fits the Project"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn preview_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<BundleManifest>, ApiError> {
    let plan = plan(&state, &id).await?;
    let project = db(&state, move |s| s.get_project(&id)).await?;
    check(&state, &project, &plan.spec).await.map(Json)
}

async fn plan(state: &AppState, id: &str) -> Result<ProjectSplit, ApiError> {
    let id = id.to_string();
    db(state, move |s| {
        s.get_project(&id)?;
        s.project_split(&id)
    })
    .await?
    .ok_or_else(ApiError::not_found)
}

/// Works the split out without keeping it.
async fn check(
    state: &AppState,
    project: &Project,
    spec: &SplitSpec,
) -> Result<BundleManifest, ApiError> {
    let root = tempfile::tempdir().map_err(|e| ApiError::internal(e.to_string()))?;
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    let mut manifest = project_export::export_teams(&src, project, spec, root.path()).await?;
    for t in &mut manifest.targets {
        t.files.clear();
    }
    Ok(manifest)
}
