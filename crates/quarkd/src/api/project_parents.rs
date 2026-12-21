//! Parent Projects (quark#614): `PUT /v1/projects/{id}/parent` and
//! `GET /v1/projects/{id}/children`.
//!
//! A parent, such as a program office, holds the plan, the cross-team
//! decisions and the group memory its children read. Parents are one level
//! deep, and a parent and its children run on the same Quark.

use axum::extract::{Path, State};
use axum::Json;
use quark_auth::Claims;
use quark_systems::{ErrorBody, Project};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::{db, ApiError, AppState};

#[derive(OpenApi)]
#[openapi(paths(set_parent, children), components(schemas(SetParent)))]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/v1/projects/{id}/parent", axum::routing::put(set_parent))
        .route("/v1/projects/{id}/children", axum::routing::get(children))
}

/// `PUT /v1/projects/{id}/parent`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetParent {
    /// The parent Project's id; null takes the Project out of its parent.
    pub parent_id: Option<String>,
}

/// Set or clear a Project's parent.
///
/// A parent may not have a parent of its own, and a Project with children
/// may not get one. On a Quark Cluster the caller must own both Projects,
/// or be an admin.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/parent",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SetParent,
    responses(
        (status = 200, body = Project),
        (status = 400, body = ErrorBody, description = "No such parent Project"),
        (status = 403, body = ErrorBody, description = "Not the owner of both Projects"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "Deeper than one level, or the Project itself")
    )
)]
pub async fn set_parent(
    State(state): State<AppState>,
    claims: Option<axum::Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<SetParent>,
) -> Result<Json<Project>, ApiError> {
    super::routes::owner_or_admin(&state, claims.as_deref(), &id).await?;
    if let Some(p) = &input.parent_id {
        super::routes::owner_or_admin(&state, claims.as_deref(), p).await?;
    }
    let project = db(&state, move |s| {
        s.set_project_parent(&id, input.parent_id.as_deref())
    })
    .await?;
    Ok(Json(project))
}

/// The Projects whose parent this is, oldest first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/children",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = Vec<Project>), (status = 404, body = ErrorBody))
)]
pub async fn children(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Project>>, ApiError> {
    let kids = db(&state, move |s| {
        s.get_project(&id)?;
        s.project_children(&id)
    })
    .await?;
    Ok(Json(kids))
}
