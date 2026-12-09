//! The activity timeline: one Project's run, or every Project's, as
//! moments newest first (`crate::activity`).

use axum::extract::{Path, Query, State};
use axum::Json;
use quark_systems::{ActivityPage, ErrorBody};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::activity::PageQuery;

/// Default page size.
const DEFAULT_LIMIT: usize = 100;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ActivityQuery {
    /// Only entries older than this `seq`: the last entry of the previous page.
    pub before: Option<i64>,
    /// Only entries newer than this `seq`: a page's `head`, to catch up.
    pub after: Option<i64>,
    /// At most this many entries (default 100, at most 500).
    pub limit: Option<usize>,
}

impl ActivityQuery {
    fn page(&self) -> PageQuery {
        PageQuery {
            before: self.before,
            after: self.after,
            limit: self.limit.unwrap_or(DEFAULT_LIMIT),
        }
    }
}

/// A Project's activity, newest first: what people said, what the
/// coordinator thought and did, workers starting, reporting and finishing,
/// pull requests opening, updating and merging, decisions, memories,
/// issues and artifacts.
///
/// Entries that waited on a person (`needs_you`) name the decision or
/// memory proposal in `refs`; read its current state there.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/activity",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), ActivityQuery),
    responses(
        (status = 200, body = ActivityPage),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ActivityQuery>,
) -> Result<Json<ActivityPage>, ApiError> {
    let page = q.page();
    db(&state, move |s| {
        s.get_project(&id)?;
        s.activity_page(Some(&id), page)
    })
    .await
    .map(Json)
}

/// Every Project's activity in one timeline, newest first: what the
/// menu bar and phone show.
#[utoipa::path(
    get,
    path = "/v1/activity",
    tag = "projects",
    params(ActivityQuery),
    responses((status = 200, body = ActivityPage))
)]
pub async fn all(
    State(state): State<AppState>,
    Query(q): Query<ActivityQuery>,
) -> Result<Json<ActivityPage>, ApiError> {
    let page = q.page();
    db(&state, move |s| s.activity_page(None, page))
        .await
        .map(Json)
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(project, all))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get;
    axum::Router::new()
        .route("/v1/projects/{id}/activity", get(project))
        .route("/v1/activity", get(all))
}
