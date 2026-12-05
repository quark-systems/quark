//! A Project's library (`crate::artifacts`): list and read artifacts and
//! their versions, add files, publish new versions, rename, pin and
//! archive. Each change arrives as an `artifact.published` or
//! `artifact.updated` event too.

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::{
    Artifact, ArtifactChanged, ArtifactSandbox, ArtifactVersion, ErrorBody, LibraryKind,
    UpdateArtifact,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::artifacts::{self, ArtifactError, NewVersion};
use crate::store::ArtifactFilter;

impl From<ArtifactError> for ApiError {
    fn from(e: ArtifactError) -> Self {
        match e {
            ArtifactError::Invalid(m) => ApiError::invalid(m),
            ArtifactError::NotFound(_) => ApiError::not_found(),
            ArtifactError::Stale(m) => ApiError::new(StatusCode::CONFLICT, "stale_version", m),
            ArtifactError::NoProjectRepo => {
                ApiError::new(StatusCode::CONFLICT, "no_project_repo", e.to_string())
            }
            ArtifactError::Repo(r) => r.into(),
            ArtifactError::Store(s) => s.into(),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// Only this kind.
    pub kind: Option<LibraryKind>,
    /// `coordinator`, `user`, `worker` (any task) or `task:<id>`.
    pub by: Option<String>,
    /// Only artifacts this task's worker made.
    pub task: Option<String>,
    /// Words in the title, slug or summary.
    pub q: Option<String>,
    /// `true` lists archived artifacts instead.
    #[serde(default)]
    pub archived: bool,
}

/// A Project's artifacts: pinned first, then the most recently changed.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/artifacts",
    tag = "artifacts",
    params(("id" = String, Path, description = "Project id"), ListQuery),
    responses((status = 200, body = Vec<Artifact>), (status = 404, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<Artifact>>, ApiError> {
    let filter = ArtifactFilter {
        kind: q.kind,
        by: q.by,
        task_id: q.task,
        q: q.q,
        archived: q.archived,
    };
    Ok(Json(
        db(&state, move |s| {
            s.get_project(&id)?;
            s.list_artifacts(&id, &filter)
        })
        .await?,
    ))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AddQuery {
    /// The file's name, e.g. `plan.md`; its extension picks the kind when
    /// `kind` is absent.
    pub name: String,
    pub title: Option<String>,
    pub kind: Option<LibraryKind>,
    pub summary: Option<String>,
    /// Add a version to the artifact with this slug instead of a new one.
    pub slug: Option<String>,
    /// What changed, in a line.
    pub note: Option<String>,
}

/// Add a file to the library, made by you. The body is the file. Giving
/// the slug of an artifact that exists adds a version to it.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/artifacts",
    tag = "artifacts",
    params(("id" = String, Path, description = "Project id"), AddQuery),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses(
        (status = 201, body = ArtifactChanged),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_project_repo`, or `uncommitted_changes` in the Project repo checkout"),
        (status = 413, description = "Larger than 25 MB")
    )
)]
pub async fn add(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<AddQuery>,
    body: Bytes,
) -> Result<(StatusCode, Json<ArtifactChanged>), ApiError> {
    if body.is_empty() {
        return Err(ApiError::invalid("the file is empty"));
    }
    let changed = artifacts::publish(
        &state.store,
        &id,
        NewVersion {
            slug: q.slug,
            title: q.title,
            kind: q.kind,
            summary: q.summary,
            note: q.note,
            created_by: "user".into(),
            file_name: q.name,
            body: body.to_vec(),
            ..Default::default()
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(changed)))
}

/// One artifact, by id or slug.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/artifacts/{artifact}",
    tag = "artifacts",
    params(
        ("id" = String, Path, description = "Project id"),
        ("artifact" = String, Path, description = "Artifact id or slug")
    ),
    responses((status = 200, body = Artifact), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    Path((id, art)): Path<(String, String)>,
) -> Result<Json<Artifact>, ApiError> {
    Ok(Json(db(&state, move |s| s.get_artifact(&id, &art)).await?))
}

/// Rename, summarize, pin or archive an artifact. A new title or summary
/// is committed to its `artifact.yaml`; pins and archiving stay in Quark.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/artifacts/{artifact}",
    tag = "artifacts",
    params(
        ("id" = String, Path, description = "Project id"),
        ("artifact" = String, Path, description = "Artifact id or slug")
    ),
    request_body = UpdateArtifact,
    responses(
        (status = 200, body = Artifact),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn update(
    State(state): State<AppState>,
    Path((id, art)): Path<(String, String)>,
    Json(input): Json<UpdateArtifact>,
) -> Result<Json<Artifact>, ApiError> {
    let mut artifact = {
        let (i, a) = (id.clone(), art.clone());
        db(&state, move |s| s.get_artifact(&i, &a)).await?
    };
    if let Some(t) = &input.title {
        if t.trim().is_empty() {
            return Err(ApiError::invalid("title must not be empty"));
        }
    }
    if input.title.is_some() || input.summary.is_some() {
        artifact = artifacts::retitle(
            &state.store,
            &id,
            &artifact.id,
            input.title.clone(),
            input.summary.clone(),
        )
        .await?;
    }
    if input.pinned.is_some() || input.archived.is_some() {
        let a = artifact.id.clone();
        artifact = db(&state, move |s| {
            s.update_artifact(&id, &a, None, None, input.pinned, input.archived)
        })
        .await?;
    }
    Ok(Json(artifact))
}

/// An artifact's versions, newest first, with who made each and why.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/artifacts/{artifact}/versions",
    tag = "artifacts",
    params(
        ("id" = String, Path, description = "Project id"),
        ("artifact" = String, Path, description = "Artifact id or slug")
    ),
    responses((status = 200, body = Vec<ArtifactVersion>), (status = 404, body = ErrorBody))
)]
pub async fn versions(
    State(state): State<AppState>,
    Path((id, art)): Path<(String, String)>,
) -> Result<Json<Vec<ArtifactVersion>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            let a = s.get_artifact(&id, &art)?;
            s.artifact_versions(&a.id)
        })
        .await?,
    ))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct NewVersionQuery {
    /// The file's name; the current one's when absent.
    pub name: Option<String>,
    /// The version the change was made on. When it is no longer the
    /// current one the version is refused with `409 stale_version`.
    pub base: Option<i64>,
    /// What changed, in a line.
    pub note: Option<String>,
}

/// Add a version made by you (an edit or a re-upload). The body is the
/// file.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/artifacts/{artifact}/versions",
    tag = "artifacts",
    params(
        ("id" = String, Path, description = "Project id"),
        ("artifact" = String, Path, description = "Artifact id or slug"),
        NewVersionQuery
    ),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses(
        (status = 201, body = ArtifactChanged),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`stale_version`: `base` is not the current version"),
        (status = 413, description = "Larger than 25 MB")
    )
)]
pub async fn add_version(
    State(state): State<AppState>,
    Path((id, art)): Path<(String, String)>,
    Query(q): Query<NewVersionQuery>,
    body: Bytes,
) -> Result<(StatusCode, Json<ArtifactChanged>), ApiError> {
    let a = {
        let (i, a) = (id.clone(), art.clone());
        db(&state, move |s| s.get_artifact(&i, &a)).await?
    };
    let changed = artifacts::publish(
        &state.store,
        &id,
        NewVersion {
            slug: Some(a.slug.clone()),
            note: q.note,
            created_by: "user".into(),
            file_name: q.name.unwrap_or(a.file_name),
            body: body.to_vec(),
            base: q.base,
            ..Default::default()
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(changed)))
}

/// One version's content, as its MIME type. A page (HTML) is served as
/// plain text here, so it never runs on the API's origin; the app shows it
/// in a sandboxed frame.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/artifacts/{artifact}/versions/{n}/content",
    tag = "artifacts",
    params(
        ("id" = String, Path, description = "Project id"),
        ("artifact" = String, Path, description = "Artifact id or slug"),
        ("n" = i64, Path, description = "Version number")
    ),
    responses(
        (status = 200, description = "The bytes", content_type = "application/octet-stream"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn content(
    State(state): State<AppState>,
    Path((id, art, n)): Path<(String, String, i64)>,
) -> Result<Response, ApiError> {
    let (project, artifact, version) = db(&state, move |s| {
        let a = s.get_artifact(&id, &art)?;
        let v = s.artifact_version(&a.id, n)?;
        Ok((s.get_project(&id)?, a, v))
    })
    .await?;
    let v = version.clone();
    let bytes = tokio::task::spawn_blocking(move || artifacts::read_version(&project, &v))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(content_response(&artifact, &version, bytes))
}

/// The bytes with headers that keep them inert on the API's origin.
fn content_response(a: &Artifact, v: &ArtifactVersion, bytes: Vec<u8>) -> Response {
    let mime = if v.mime.starts_with("text/html") || v.mime == "image/svg+xml" {
        // Never rendered from here: pages run in the sandbox, SVG is
        // sanitized by the app.
        "text/plain; charset=utf-8".to_string()
    } else {
        v.mime.clone()
    };
    let file = v.path.rsplit('/').next().unwrap_or(&a.file_name);
    let disposition = format!(
        "inline; filename=\"{}\"",
        file.replace(['"', '\\', '\r', '\n'], "_")
    );
    let mut res = Response::new(Body::from(bytes));
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", v.sha256)) {
        h.insert(header::ETAG, v);
    }
    res.into_response()
}

/// Where the library's pages load (the page sandbox's origin).
#[utoipa::path(
    get,
    path = "/v1/artifacts/sandbox",
    tag = "artifacts",
    responses((status = 200, body = ArtifactSandbox))
)]
pub async fn sandbox() -> Json<ArtifactSandbox> {
    Json(ArtifactSandbox {
        origin: crate::sandbox::origin().map(str::to_string),
    })
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, add, get, update, versions, add_version, content, sandbox),
    components(schemas(
        Artifact,
        ArtifactVersion,
        ArtifactChanged,
        ArtifactSandbox,
        LibraryKind,
        UpdateArtifact
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get as get_route;
    let limit = DefaultBodyLimit::max(artifacts::MAX_BYTES);
    axum::Router::new()
        .route("/v1/artifacts/sandbox", get_route(sandbox))
        .route(
            "/v1/projects/{id}/artifacts",
            get_route(list).post(add).layer(limit),
        )
        .route(
            "/v1/projects/{id}/artifacts/{artifact}",
            get_route(get).patch(update),
        )
        .route(
            "/v1/projects/{id}/artifacts/{artifact}/versions",
            get_route(versions).post(add_version).layer(limit),
        )
        .route(
            "/v1/projects/{id}/artifacts/{artifact}/versions/{n}/content",
            get_route(content),
        )
}
