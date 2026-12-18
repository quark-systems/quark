//! `GET /v1/projects/{id}/export`: the Project as a `quark.project.v1`
//! bundle another Quark can import (quark#614). See
//! [`crate::project_export`] for what goes in it.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::{BundleManifest, ErrorBody};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use utoipa::{IntoParams, OpenApi};

use super::{db, ApiError, AppState};
use crate::project_export::{self, ExportError, Sources};

#[derive(OpenApi)]
#[openapi(paths(export), components(schemas(BundleManifest)))]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route("/v1/projects/{id}/export", axum::routing::get(export))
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
    let mut manifest = project_export::export(&src, &project, root.path()).await?;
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
