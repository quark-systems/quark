//! The PR center: every Project's pull requests with their checks and
//! reviews, review comments routed to the owning worker, and merges through
//! the engine's guarded merge path.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    ErrorBody, MergePullRequest, Mergeability, PrConversation, PrFileSide, PullRequest,
    PullRequestComment, PullRequestConflicts, PullRequestDiff, PullRequestState,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::forge::{self, ForgeError};
use crate::pr_center::{self, PrError};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PullRequestQuery {
    /// Only pull requests in this state.
    pub state: Option<PullRequestState>,
    /// Only this Project's pull requests.
    pub project_id: Option<String>,
}

/// Largest review comment accepted, in bytes.
const MAX_COMMENT_BYTES: usize = 32 * 1024;

fn pr_error(e: PrError) -> ApiError {
    match e {
        PrError::Store(e) => e.into(),
        PrError::Engine(e) => e.into(),
        PrError::Forge(e) => forge_error(e),
        PrError::NoOwner(m) => ApiError::new(StatusCode::CONFLICT, "no_owner", m),
        PrError::OffDefault(m) => ApiError::new(StatusCode::CONFLICT, "off_default_branch", m),
        PrError::Stacked(m) => ApiError::new(StatusCode::CONFLICT, "stacked", m),
    }
}

fn forge_error(e: ForgeError) -> ApiError {
    let code = match e {
        ForgeError::Unsupported(_) => "forge_unsupported",
        ForgeError::Missing => "forge_unavailable",
        _ => "forge_failed",
    };
    ApiError::new(StatusCode::BAD_GATEWAY, code, e.to_string())
}

/// Pull requests across all Projects, newest first, with their checks and
/// reviews. Changes arrive as `pr.updated`, `check.updated` and
/// `review.updated` events.
#[utoipa::path(
    get,
    path = "/v1/pull-requests",
    tag = "pull-requests",
    params(PullRequestQuery),
    responses((status = 200, body = Vec<PullRequest>))
)]
pub async fn list(
    State(state): State<AppState>,
    Query(q): Query<PullRequestQuery>,
) -> Result<Json<Vec<PullRequest>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.list_pull_requests(q.state, q.project_id.as_deref())
        })
        .await?,
    ))
}

/// One pull request.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    responses(
        (status = 200, body = PullRequest),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PullRequest>, ApiError> {
    Ok(Json(db(&state, move |s| s.get_pull_request(&id)).await?))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PullRequestDiffQuery {
    /// One file, as named in the diff; absent for the whole pull request.
    pub path: Option<String>,
}

/// The pull request's diff as the forge shows it, or one file of it.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}/diff",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id"), PullRequestDiffQuery),
    responses(
        (status = 200, body = PullRequestDiff),
        (status = 404, description = "Unknown pull request, or a file the diff does not touch", body = ErrorBody),
        (status = 502, description = "The forge could not be read", body = ErrorBody)
    )
)]
pub async fn diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<PullRequestDiffQuery>,
) -> Result<Json<PullRequestDiff>, ApiError> {
    let pr = db(&state, move |s| s.get_pull_request(&id)).await?;
    let (patch, truncated) = state.forge.diff(&pr.url).await.map_err(forge_error)?;
    let patch = match &q.path {
        Some(path) => forge::file_patch(&patch, path).ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("the pull request does not change {path}"),
            )
        })?,
        None => patch,
    };
    Ok(Json(PullRequestDiff {
        pull_request_id: pr.id,
        path: q.path,
        patch,
        truncated,
    }))
}

/// The files that stop the pull request merging cleanly. Forges report
/// only that a pull request conflicts, so when it does the daemon fetches
/// its base and head into the Project's clone of the repo and lists the
/// paths a trial merge leaves conflicted. `unknown_reason` says why they
/// could not be listed.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}/conflicts",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    responses(
        (status = 200, body = PullRequestConflicts),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn conflicts(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PullRequestConflicts>, ApiError> {
    let pr = db(&state, move |s| s.get_pull_request(&id)).await?;
    let answer = |files, unknown_reason: Option<String>| PullRequestConflicts {
        pull_request_id: pr.id.clone(),
        files,
        unknown_reason,
    };
    if pr.mergeable != Mergeability::Conflicting || pr.state.is_final() {
        return Ok(Json(answer(Vec::new(), None)));
    }
    let pid = pr.project_id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    let (Some(base), Some(head)) = (pr.base_ref.clone(), pr.head_sha.clone()) else {
        return Ok(Json(answer(
            Vec::new(),
            Some("the forge has not reported its base and head yet".into()),
        )));
    };
    if pr.provider != "github" {
        return Ok(Json(answer(
            Vec::new(),
            Some(format!("not worked out for {} pull requests", pr.provider)),
        )));
    }
    let Some(clone) = crate::pr_conflicts::clone_for(&project, &pr) else {
        return Ok(Json(answer(
            Vec::new(),
            Some(format!("the Project has no local clone of {}", pr.repo)),
        )));
    };
    Ok(Json(
        match crate::pr_conflicts::conflicting_files(&clone, &base, &head, pr.number).await {
            Ok(files) => answer(files, None),
            Err(e) => answer(Vec::new(), Some(e)),
        },
    ))
}

/// The pull request's conversation as last read from its forge, oldest
/// first: comments, and reviews with the inline threads each started.
/// `comment.updated` and `review.updated` say when it changed.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}/comments",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    responses(
        (status = 200, body = PrConversation),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PrConversation>, ApiError> {
    Ok(Json(
        db(&state, move |s| s.pull_request_conversation(&id)).await?,
    ))
}

/// Send a review comment to the worker that owns the pull request.
///
/// The comment, with its file and line, is durably recorded for the worker
/// as a steering message; it is not posted on the forge.
#[utoipa::path(
    post,
    path = "/v1/pull-requests/{id}/comments",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    request_body = PullRequestComment,
    responses(
        (status = 204, description = "Comment recorded for the worker"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "No task owns the pull request, or its workspace is missing", body = ErrorBody),
        (status = 502, description = "The engine refused or failed the call", body = ErrorBody)
    )
)]
pub async fn comment(
    State(state): State<AppState>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    Json(input): Json<PullRequestComment>,
) -> Result<StatusCode, ApiError> {
    if input.text.trim().is_empty() {
        return Err(ApiError::invalid("text is empty"));
    }
    if input.text.len() > MAX_COMMENT_BYTES {
        return Err(ApiError::invalid(format!(
            "text is longer than {MAX_COMMENT_BYTES} bytes"
        )));
    }
    if input.line.is_some() && input.path.is_none() {
        return Err(ApiError::invalid("line needs a path"));
    }
    if input.line == Some(0) {
        return Err(ApiError::invalid("line starts at 1"));
    }
    if let Some(p) = &input.path {
        if p.trim().is_empty() || p.contains(['\n', '\r']) {
            return Err(ApiError::invalid("path is not a file path"));
        }
    }
    let owner = db(&state, move |s| s.pull_request_owner(&id)).await?;
    let (ws, task) = pr_center::owner_target(&owner).map_err(pr_error)?;
    let message = worker_message(&owner.pull_request.url, &input);
    let start_id = super::routes::note_generation_start(
        &state,
        &ws.project_id,
        &task,
        quark_systems::GenerationCause::Wake,
        person,
        true,
    )
    .await;
    state
        .engine
        .send_message(&ws, &task, &message, start_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The steering message a review comment becomes. It names the pull request
/// and, for a line comment, where in the diff the comment points.
pub fn worker_message(url: &str, c: &PullRequestComment) -> String {
    let place = match (&c.path, c.line) {
        (Some(path), Some(line)) => {
            let side = match c.side {
                Some(quark_systems::DiffSide::Old) => " (the removed version)",
                _ => "",
            };
            format!(" on {path} line {line}{side}")
        }
        (Some(path), None) => format!(" on {path}"),
        _ => String::new(),
    };
    format!(
        "Review comment on your pull request {url}{place}:\n\n{}\n\nAddress it on the same branch and push.",
        c.text.trim()
    )
}

/// Dispatches `POST /v1/pull-requests/{id}:<action>`.
pub async fn action(
    state: State<AppState>,
    rt: Extension<Arc<crate::runtime::DaemonRuntime>>,
    Path(target): Path<String>,
    body: Bytes,
) -> Result<Json<PullRequest>, ApiError> {
    let Some((id, action)) = target.rsplit_once(':') else {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST /v1/pull-requests/{id}:merge or :close",
        ));
    };
    match action {
        "merge" => {
            let input = if body.iter().all(u8::is_ascii_whitespace) {
                None
            } else {
                Some(Json(serde_json::from_slice(&body).map_err(|e| {
                    ApiError::invalid(format!("invalid merge body: {e}"))
                })?))
            };
            let _op = rt.activity.begin_op();
            merge(state, Path(id.to_string()), input).await
        }
        "close" => close(state, Path(id.to_string())).await,
        _ => Err(ApiError::not_found()),
    }
}

/// Merge a pull request through the engine's guarded merge.
///
/// The engine re-reads the pull request live and refuses unless it is open,
/// not a draft, free of conflicts and green on its current head. Returns the
/// pull request as read from the forge after the merge.
#[utoipa::path(
    post,
    path = "/v1/pull-requests/{id}:merge",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    request_body = MergePullRequest,
    responses(
        (status = 200, body = PullRequest),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The merge was refused: not green, conflicting, already merged, stacked on a pull request still open (`stacked`), or no owning task", body = ErrorBody),
        (status = 502, description = "The engine failed the call", body = ErrorBody)
    )
)]
pub async fn merge(
    State(state): State<AppState>,
    Path(id): Path<String>,
    input: Option<Json<MergePullRequest>>,
) -> Result<Json<PullRequest>, ApiError> {
    let method = input.and_then(|Json(i)| i.method);
    let owner = db(&state, move |s| s.pull_request_owner(&id)).await?;
    if owner.pull_request.state.is_final() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "merge_refused",
            format!(
                "the pull request is already {}",
                owner.pull_request.state.as_str()
            ),
        ));
    }
    // Its own task: an app that leaves or disconnects mid-merge must not
    // cancel it between the rebase push and the merge.
    let merged = tokio::spawn(async move {
        pr_center::merge(
            &state.store,
            state.engine.as_ref(),
            state.forge.as_ref(),
            &owner,
            method,
            true,
        )
        .await
    })
    .await
    .map_err(|e| PrError::Store(crate::store::StoreError::Invalid(e.to_string())))
    .and_then(|r| r)
    .map_err(|e| match e {
        // The engine's guarded merge refuses with its reason.
        PrError::Engine(crate::engine::EngineError::MergeRefused { reason, .. }) => ApiError::new(
            StatusCode::CONFLICT,
            "merge_refused",
            format!("merge refused: {reason}"),
        ),
        // A read or write failed on the way; the error says which.
        PrError::Engine(crate::engine::EngineError::Command(m)) => {
            ApiError::new(StatusCode::CONFLICT, "merge_refused", m)
        }
        e => pr_error(e),
    })?;
    Ok(Json(merged))
}

/// Close a pull request without merging it.
///
/// Works whatever state the owning task is in, and for pull requests no
/// task owns. A task whose every pull request ends closed, none merged, is
/// marked failed and its coordinator told. Returns the pull request as
/// read from the forge after closing it.
#[utoipa::path(
    post,
    path = "/v1/pull-requests/{id}:close",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    responses(
        (status = 200, body = PullRequest),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The pull request is already merged or closed", body = ErrorBody),
        (status = 502, description = "The forge failed the call", body = ErrorBody)
    )
)]
pub async fn close(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PullRequest>, ApiError> {
    let pr = db(&state, move |s| s.get_pull_request(&id)).await?;
    if pr.state.is_final() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "close_refused",
            format!("the pull request is already {}", pr.state.as_str()),
        ));
    }
    let closed =
        tokio::spawn(
            async move { pr_center::close(&state.store, state.forge.as_ref(), &pr).await },
        )
        .await
        .map_err(|e| PrError::Store(crate::store::StoreError::Invalid(e.to_string())))
        .and_then(|r| r)
        .map_err(pr_error)?;
    Ok(Json(closed))
}

/// Remove a pull request from the PR center and from its tasks.
///
/// For a stray entry: one that does not exist, or that a worker only
/// mentioned. Nothing changes on the forge, and the tasks it is taken off
/// never pick it up again. A task in review that has no other pull request
/// is marked done; one whose others all landed is done on the next refresh.
/// Emits `pr.removed`.
#[utoipa::path(
    delete,
    path = "/v1/pull-requests/{id}",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id")),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, body = ErrorBody),
        (status = 502, description = "The engine failed the call", body = ErrorBody)
    )
)]
pub async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    pr_center::remove(&state.store, state.engine.as_ref(), &id)
        .await
        .map_err(pr_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Largest file served from a pull request, in bytes.
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PullRequestFileQuery {
    /// A file the pull request changes, as named on that side of its diff
    /// (a renamed file's old path for `base`).
    pub path: String,
    /// `head` (default) or `base`.
    pub side: Option<PrFileSide>,
}

/// The bytes of a file the pull request changes, before (`base`) or after
/// (`head`) the change, read from the forge. Images are served with their
/// content type; everything else as an attachment. Every answer carries
/// `nosniff` and a sandboxing CSP, so an SVG cannot run script.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}/files",
    tag = "pull-requests",
    params(("id" = String, Path, description = "Pull request id"), PullRequestFileQuery),
    responses(
        (status = 200, description = "The file's bytes", content_type = "application/octet-stream"),
        (status = 400, body = ErrorBody),
        (status = 404, description = "Unknown pull request, a file it does not change, or no such file on that side", body = ErrorBody),
        (status = 409, description = "The pull request has not been read from the forge yet", body = ErrorBody),
        (status = 413, description = "`too_large`: over the size cap", body = ErrorBody),
        (status = 502, description = "The forge could not be read", body = ErrorBody)
    )
)]
pub async fn file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<PullRequestFileQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::http::{header, HeaderValue};
    use axum::response::IntoResponse;

    let path = q.path.trim();
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\n', '\r', '\0'])
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(ApiError::invalid(
            "path is not a file path in the repository",
        ));
    }
    let side = q.side.unwrap_or(PrFileSide::Head);
    let pr = db(&state, move |s| s.get_pull_request(&id)).await?;
    let (Some(head_sha), Some(base_ref)) = (pr.head_sha.as_deref(), pr.base_ref.as_deref()) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_synced",
            "the pull request has not been read from the forge yet",
        ));
    };
    let (patch, _) = state.forge.diff(&pr.url).await.map_err(forge_error)?;
    if forge::file_patch(&patch, path).is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("the pull request does not change {path}"),
        ));
    }
    let r = forge::FileRef {
        path,
        side,
        head_sha,
        base_ref,
    };
    let (bytes, cut) = state
        .forge
        .file(&pr.url, &r, MAX_FILE_BYTES)
        .await
        .map_err(forge_error)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("{path} does not exist on the {side:?} side").to_lowercase(),
            )
        })?;
    if cut {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!(
                "{path} is larger than {} MB",
                MAX_FILE_BYTES / (1024 * 1024)
            ),
        ));
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let (content_type, disposition) = match image_type(path) {
        Some(t) => (t, "inline"),
        None => ("application/octet-stream", "attachment"),
    };
    let disposition = format!(
        "{disposition}; filename=\"{}\"",
        name.replace(['"', '\\', '\r', '\n'], "_")
    );
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("inline")),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("sandbox"),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// The content type of an image file the app shows, by extension.
pub fn image_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// One file a verification gate produced: a Playwright trace, a screenshot,
/// a video, a log or a report, as listed in the pull request's `evidence`.
///
/// Served with its content type, `nosniff` and a sandboxing CSP, so an HTML
/// report cannot run script against the daemon.
#[utoipa::path(
    get,
    path = "/v1/pull-requests/{id}/evidence/artifacts/{artifact_id}",
    tag = "pull-requests",
    params(
        ("id" = String, Path, description = "Pull request id"),
        ("artifact_id" = String, Path, description = "Artifact id from the evidence")
    ),
    responses(
        (status = 200, description = "The artifact's bytes", content_type = "application/octet-stream"),
        (status = 404, description = "Unknown pull request or artifact, or the file is gone", body = ErrorBody),
        (status = 409, description = "No task owns the pull request, or its workspace is missing", body = ErrorBody)
    )
)]
pub async fn artifact(
    State(state): State<AppState>,
    Path((id, artifact_id)): Path<(String, String)>,
) -> Result<axum::response::Response, ApiError> {
    use axum::http::header;
    use axum::response::IntoResponse;

    let owner = db(&state, move |s| s.pull_request_owner(&id)).await?;
    let listed = owner
        .pull_request
        .evidence
        .iter()
        .flat_map(|e| &e.gates)
        .flat_map(|g| &g.cases)
        .flat_map(|c| &c.artifacts)
        .find(|a| a.id == artifact_id)
        .cloned()
        .ok_or_else(ApiError::not_found)?;
    let rel = crate::store::artifact_path(&artifact_id).ok_or_else(ApiError::not_found)?;
    let (ws, task) = pr_center::owner_target(&owner).map_err(pr_error)?;
    let path = state
        .engine
        .gate_artifact(&ws, &task, &rel)
        .map_err(|_| ApiError::not_found())?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::not_found())?;
    let content_type = axum::http::HeaderValue::from_str(&listed.content_type).unwrap_or(
        axum::http::HeaderValue::from_static("application/octet-stream"),
    );
    let disposition = format!(
        "inline; filename=\"{}\"",
        listed.name.replace(['"', '\\', '\r', '\n'], "_")
    );
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CONTENT_DISPOSITION,
                axum::http::HeaderValue::from_str(&disposition)
                    .unwrap_or(axum::http::HeaderValue::from_static("inline")),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                axum::http::HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                axum::http::HeaderValue::from_static("sandbox"),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list,
        get,
        diff,
        conflicts,
        file,
        conversation,
        comment,
        merge,
        close,
        remove,
        artifact
    ),
    components(schemas(
        quark_systems::PullRequestState,
        quark_systems::Mergeability,
        quark_systems::ChecksState,
        quark_systems::ReviewDecision,
        quark_systems::CheckStatus,
        quark_systems::ReviewState,
        quark_systems::CheckUpdated,
        quark_systems::ReviewUpdated,
        quark_systems::CommentUpdated,
        quark_systems::PullRequestRemoved,
        quark_systems::PrCommentKind,
        quark_systems::PrEntryKind,
        quark_systems::DiffSide,
        quark_systems::PrFileSide,
        quark_systems::MergeMethod,
        quark_systems::GateState,
        quark_systems::GateKind,
        quark_systems::ArtifactKind,
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get;
    axum::Router::new()
        .route("/v1/pull-requests", get(list))
        // POST serves the custom method `/v1/pull-requests/{id}:merge`.
        .route(
            "/v1/pull-requests/{id}",
            get(self::get).post(action).delete(remove),
        )
        .route("/v1/pull-requests/{id}/diff", get(diff))
        .route("/v1/pull-requests/{id}/conflicts", get(conflicts))
        .route("/v1/pull-requests/{id}/files", get(file))
        .route(
            "/v1/pull-requests/{id}/evidence/artifacts/{artifact_id}",
            get(artifact),
        )
        .route(
            "/v1/pull-requests/{id}/comments",
            get(conversation).post(comment),
        )
}
