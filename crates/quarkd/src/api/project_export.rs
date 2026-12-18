//! `GET /v1/projects/{id}/export`: the Project as a `quark.project.v1`
//! bundle another Quark can import (quark#614). See
//! [`crate::project_export`] for what goes in it.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::{BundleLink, BundleManifest, ErrorBody, ProjectLink, SplitSpec, SplitTarget};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use utoipa::{IntoParams, OpenApi};

use super::{db, ApiError, AppState};
use crate::project_export::{self, ExportError, Sources};

#[derive(OpenApi)]
#[openapi(
    paths(export, export_split, links),
    components(schemas(BundleManifest, SplitSpec, SplitTarget, BundleLink, ProjectLink))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/v1/projects/{id}/export",
            axum::routing::get(export).post(export_split),
        )
        .route("/v1/projects/{id}/links", axum::routing::get(links))
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ExportQuery {
    /// Answer with the manifest only (counts, no file hashes) and send no
    /// bundle.
    #[serde(default)]
    pub dry_run: bool,
}

impl From<ExportError> for ApiError {
    fn from(e: ExportError) -> Self {
        match e {
            ExportError::Store(e) => e.into(),
            ExportError::Invalid(why) => ApiError::invalid(why),
            other => ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "export_failed",
                other.to_string(),
            ),
        }
    }
}

/// Export a Project as a bundle: a gzipped tar with `manifest.json` and
/// one directory under `targets/` holding the Project's settings, its
/// Project repo as a git bundle with its Git LFS objects, its Beads issues
/// and memories, its decisions and its memory proposals still under
/// review. No sign-in, key or token is ever in it. With `dry_run`, answers
/// with the manifest alone.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/export",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), ExportQuery),
    responses(
        (status = 200, description = "The bundle (application/gzip), or the manifest as JSON with dry_run", body = BundleManifest),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn export(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    run(&state, id, q, None).await
}

/// Export a Project split into several (quark#614).
///
/// What `GET /v1/projects/{id}/export` does, with one target per entry of
/// the split: each takes the issues (by id or label), memories, decisions,
/// memory proposals and library artifacts it names, and the target with
/// `rest` takes everything no other target names. A dependency between
/// issues that end up in different Projects is cut from the issue and
/// listed in the manifest's `links`; importing records it as a link between
/// the Projects. Each target's Project repo leaves out the artifacts other
/// targets take. What no target takes is counted in `left_behind` and stays
/// in this Project.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/export",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), ExportQuery),
    request_body = SplitSpec,
    responses(
        (status = 200, description = "The bundle (application/gzip), or the manifest as JSON with dry_run", body = BundleManifest),
        (status = 400, description = "A target names something the Project does not have, or two targets take the same item", body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn export_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ExportQuery>,
    Json(spec): Json<SplitSpec>,
) -> Result<Response, ApiError> {
    run(&state, id, q, Some(spec)).await
}

async fn run(
    state: &AppState,
    id: String,
    q: ExportQuery,
    spec: Option<SplitSpec>,
) -> Result<Response, ApiError> {
    let state = state.clone();
    let project = db(&state, {
        let id = id.clone();
        move |s| s.get_project(&id)
    })
    .await?;
    let root = tempfile::tempdir().map_err(internal)?;
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    let spec = spec.unwrap_or_else(|| project_export::whole(&project));
    let mut manifest = project_export::export_split(&src, &project, &spec, root.path()).await?;
    if q.dry_run {
        for t in &mut manifest.targets {
            t.files.clear();
        }
        return Ok(Json(manifest).into_response());
    }

    let packed = tempfile::NamedTempFile::new().map_err(internal)?;
    let out = packed.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let r = project_export::pack(root.path(), &out);
        drop(root);
        r
    })
    .await
    .map_err(internal)??;
    // Open before the temp file is removed: the open file keeps its bytes.
    let file = tokio::fs::File::open(packed.path())
        .await
        .map_err(internal)?;
    drop(packed);
    let stream = futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buf = vec![0u8; 64 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(buf), Some(file)))
            }
            Err(e) => Some((Err(e), None)),
        }
    });
    let name = format!(
        "{}.quark.tar.gz",
        manifest
            .targets
            .first()
            .map_or("project", |t| t.dir.as_str())
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "export_failed",
        e.to_string(),
    )
}

/// Dependencies between this Project's issues and another Project's: those
/// whose issue is here and those whose blocker is here.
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
    Ok(Json(
        db(&state, move |s| {
            s.get_project(&id)?;
            s.list_project_links(&id)
        })
        .await?,
    ))
}
