//! Issues that wait on another Project's (quark#614): `GET`, `POST` and
//! `DELETE /v1/projects/{id}/links`. See [`crate::cross_links`].

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{ErrorBody, IssuePatch, NewProjectLink, ProjectLink};
use serde::Deserialize;
use utoipa::{IntoParams, OpenApi};

use super::beads::{by_person, issues};
use super::{db, ApiError, AppState};
use crate::cross_links;
use crate::store::LinkKey;

#[derive(OpenApi)]
#[openapi(
    paths(links, add_link, remove_link, remove_outside),
    components(schemas(ProjectLink, NewProjectLink))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/v1/projects/{id}/links",
            axum::routing::get(links).post(add_link).delete(remove_link),
        )
        .route(
            "/v1/projects/{id}/links/outside",
            axum::routing::delete(remove_outside),
        )
}

/// Dependencies between this Project's issues and another Project's: those
/// whose issue is here and those whose blocker is here, resolved ones
/// included, with each issue's title where its tracker answers.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/links",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = Vec<ProjectLink>), (status = 404, body = ErrorBody))
)]
pub async fn links(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ProjectLink>>, ApiError> {
    let mut links = db(&state, move |s| {
        s.get_project(&id)?;
        s.list_project_links(&id)
    })
    .await?;
    // One listing per Project involved; a tracker that does not answer
    // leaves its titles out.
    let projects: BTreeSet<String> = links
        .iter()
        .flat_map(|l| [l.project_id.clone(), l.depends_on_project.clone()])
        .collect();
    let issues = issues(&state);
    let mut titles: BTreeMap<(String, String), String> = BTreeMap::new();
    for p in projects {
        if let Ok(list) = issues.provider(&p).list().await {
            for i in list {
                titles.insert((p.clone(), i.id), i.title);
            }
        }
    }
    for l in &mut links {
        l.issue_title = titles
            .get(&(l.project_id.clone(), l.issue_id.clone()))
            .cloned();
        l.depends_on_title = titles
            .get(&(l.depends_on_project.clone(), l.depends_on_issue.clone()))
            .cloned();
    }
    Ok(Json(links))
}

/// Make an issue in this Project wait for an open issue in another Project
/// on this Quark. When this Project keeps its issues in Beads, a gate holds
/// the issue out of the ready list until the other closes; Quark then
/// resolves the link and tells this Project's coordinator.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/links",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = NewProjectLink,
    responses(
        (status = 201, body = ProjectLink),
        (status = 400, body = ErrorBody, description = "The same Project, or the other issue is closed"),
        (status = 404, body = ErrorBody, description = "No such Project or issue")
    )
)]
pub async fn add_link(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<NewProjectLink>,
) -> Result<(StatusCode, Json<ProjectLink>), ApiError> {
    let other = input.depends_on_project.clone();
    let mine = id.clone();
    let blocker = db(&state, move |s| {
        s.get_project(&mine)?;
        s.get_project(&other)
    })
    .await?;
    if blocker.id == id {
        return Err(ApiError::invalid(
            "an issue's blocker in its own Project is an ordinary issue link",
        ));
    }
    let link = cross_links::link(
        &issues(&state),
        &state.store,
        &id,
        input.issue_id.trim(),
        &blocker,
        input.depends_on_issue.trim(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(link)))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LinkQuery {
    /// The waiting issue, in this Project.
    pub issue_id: String,
    /// The other Project's id.
    pub depends_on_project: String,
    pub depends_on_issue: String,
}

/// Stop an issue in this Project waiting for one in another, resolving
/// the gate that held it.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/links",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), LinkQuery),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn remove_link(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LinkQuery>,
) -> Result<StatusCode, ApiError> {
    let key = LinkKey {
        project_id: id,
        issue_id: q.issue_id,
        depends_on_project: q.depends_on_project,
        depends_on_issue: q.depends_on_issue,
    };
    if cross_links::unlink(&issues(&state), &state.store, &key).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// Remove the open links that stop a move: those between this Project, or
/// its program office and all its teams, and any other Project. Each issue
/// that was waiting gets a comment naming what it waited for. Answers the
/// links it removed.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/links/outside",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = Vec<ProjectLink>), (status = 404, body = ErrorBody))
)]
pub async fn remove_outside(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ProjectLink>>, ApiError> {
    let project = db(&state, move |s| s.get_project(&id)).await?;
    let (office, teams) = super::project_move::group_of(&state, &project).await?;
    let members: Vec<_> = std::iter::once(office).chain(teams).collect();
    let links = db(&state, move |s| {
        crate::project_export::outside_links(s, &members)
    })
    .await?;
    let issues = issues(&state);
    for l in &links {
        let on = l.depends_on_project.clone();
        let name = db(&state, move |s| {
            Ok(s.get_project(&on).map_or(on, |p| p.name))
        })
        .await?;
        let note = IssuePatch {
            comment: Some(format!(
                "This waited for {} in {name}. The link was removed because one of the two projects is moving to another Quark.",
                l.depends_on_issue
            )),
            ..Default::default()
        };
        // Said before the link goes, so what it waited for is never lost.
        issues
            .provider(&l.project_id)
            .update(&l.issue_id, &note, &by_person(&state, &l.project_id))
            .await?;
        cross_links::unlink(&issues, &state.store, &LinkKey::from(l)).await?;
    }
    Ok(Json(links))
}
