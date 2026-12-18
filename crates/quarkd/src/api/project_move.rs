//! Moving a Project to another Quark (quark#614): `POST
//! /v1/projects/{id}:move` and `:unmove`, and `GET /v1/projects/{id}/move`.
//!
//! A move exports the whole Project, sends the bundle to the target's
//! `POST /v1/projects/{id}/import` with a short-lived token the caller hands
//! over (the desktop app gets it from Quark Cloud), and once the target has
//! imported it, freezes the Project here: it is archived, its coordinator
//! stops, and it cannot be unarchived until the move is undone. The token is
//! used for this request only and never stored. Nothing goes through Quark
//! Cloud itself.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    CheckLevel, ErrorBody, ImportOutcome, MoveProject, MoveReport, ProjectImportReport,
    ProjectMove, ReturnProject, ReturnReport, Task, TaskState, UnmoveProject,
};
use utoipa::OpenApi;

use super::{db, ApiError, AppState};
use crate::project_export::{self, Sources};

const DEFAULT_WAIT: u64 = 300;

#[derive(OpenApi)]
#[openapi(
    paths(move_project, unmove_project, return_project, get_move),
    components(schemas(
        MoveProject,
        UnmoveProject,
        ReturnProject,
        MoveReport,
        ReturnReport,
        ProjectMove
    ))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route("/v1/projects/{id}/move", axum::routing::get(get_move))
}

/// The Project's latest move.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/move",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = ProjectMove), (status = 404, body = ErrorBody, description = "It never moved"))
)]
pub async fn get_move(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectMove>, ApiError> {
    db(&state, move |s| s.project_move(&id))
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// Move a Project to another Quark.
///
/// Refused while workers are still at work (they must reach review or be
/// cancelled first) or when preflight blocks the export. Sends the bundle
/// to `to`'s `/v1/projects/{id}/import` with `token` as a bearer token.
/// When the target reports the Project imported, the Project here is
/// frozen and the move recorded; when the target is still setting it up,
/// nothing here changes and moving again finishes it.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:move",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = MoveProject,
    responses(
        (status = 200, body = MoveReport),
        (status = 400, body = ErrorBody, description = "`to` is not an http(s) URL"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`moved` already, `workers_running`, `preflight` blocked, or still provisioning"),
        (status = 502, body = ErrorBody, description = "The target refused or could not be reached; nothing here changed")
    )
)]
pub async fn move_project(
    state: State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<MoveProject>,
) -> Result<Json<MoveReport>, ApiError> {
    let State(state) = state;
    let to = target_url(&input.to)?;
    let project = {
        let id = id.clone();
        db(&state, move |s| s.get_project(&id)).await?
    };
    if db(&state, {
        let id = id.clone();
        move |s| s.is_moved(&id)
    })
    .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "moved",
            "the Project has already moved; undo that move first",
        ));
    }
    let busy: Vec<String> = {
        let id = id.clone();
        db(&state, move |s| s.list_tasks(&id))
            .await?
            .into_iter()
            .filter(at_work)
            .map(|t| t.title)
            .collect()
    };
    if !busy.is_empty() {
        return Err(workers_running(&busy));
    }

    let root = tempfile::tempdir().map_err(internal)?;
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    let manifest = project_export::export(&src, &project, root.path()).await?;
    if let Some(block) = manifest
        .checks
        .iter()
        .find(|c| c.level == CheckLevel::Block)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "preflight",
            block.message.clone(),
        ));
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

    let wait = input.wait_secs.unwrap_or(DEFAULT_WAIT);
    let url = format!("{to}/v1/projects/{id}/import?wait_secs={wait}");
    let file = tokio::fs::File::open(packed.path())
        .await
        .map_err(internal)?;
    let len = file.metadata().await.map_err(internal)?.len();
    let body = reqwest::Body::wrap_stream(tokio_util_stream(file));
    let res = reqwest::Client::new()
        .post(&url)
        .bearer_auth(&input.token)
        .header("content-type", "application/gzip")
        .header("content-length", len)
        .timeout(Duration::from_secs(wait + 600))
        .body(body)
        .send()
        .await
        .map_err(|e| bad_gateway(format!("reaching {to}: {e}")))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let why = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or(text);
        return Err(bad_gateway(format!(
            "{to} refused the import ({status}): {why}"
        )));
    }
    let import: ProjectImportReport = serde_json::from_str(&text)
        .map_err(|e| bad_gateway(format!("{to} answered with no import report: {e}")))?;
    let done = import
        .targets
        .first()
        .is_some_and(|t| t.outcome == ImportOutcome::Imported);
    if !done {
        return Ok(Json(MoveReport {
            import,
            moved: None,
        }));
    }

    // Freeze: archived, coordinator stopped, the move recorded.
    super::lifecycle::archive(&state, &id).await?;
    if let Err(e) = super::lifecycle::stop_coordinator(&state, &id).await {
        tracing::warn!(project = %id, error = %e, "the moved Project's coordinator did not stop");
    }
    let moved = {
        let (id, to) = (id.clone(), to.clone());
        db(&state, move |s| s.record_move(&id, &to)).await?
    };
    tracing::info!(project = %id, to = %to, generation = moved.generation, "Project moved");
    Ok(Json(MoveReport {
        import,
        moved: Some(moved),
    }))
}

/// Undo a move.
///
/// Archives the Project's copy at the target with `token` (so the two copies
/// never both act), then unfreezes the Project here: it is unarchived and
/// its coordinator starts again in its latest conversation. Work done at
/// the target since the move is not brought back; Move back does that.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:unmove",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = UnmoveProject,
    responses(
        (status = 200, body = ProjectMove),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The Project has not moved"),
        (status = 502, body = ErrorBody, description = "The target's copy could not be archived; nothing here changed")
    )
)]
pub async fn unmove_project(
    state: State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UnmoveProject>,
) -> Result<Json<ProjectMove>, ApiError> {
    let State(state) = state;
    let current = {
        let id = id.clone();
        db(&state, move |s| s.project_move(&id)).await?
    };
    let Some(m) = current.filter(|m| m.returned_at.is_none()) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_moved",
            "the Project has not moved",
        ));
    };
    let url = format!("{}/v1/projects/{id}:archive", m.moved_to);
    let res = reqwest::Client::new()
        .post(&url)
        .bearer_auth(&input.token)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| bad_gateway(format!("reaching {}: {e}", m.moved_to)))?;
    // Gone there already is as good as archived.
    if !res.status().is_success() && res.status() != StatusCode::NOT_FOUND {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(bad_gateway(format!(
            "{} did not archive its copy ({status}): {text}",
            m.moved_to
        )));
    }
    let returned = {
        let id = id.clone();
        db(&state, move |s| {
            let r = s.record_return(&id)?;
            s.set_project_archived(&id, false)?;
            Ok(r)
        })
        .await?
    };
    state
        .beads
        .watch_project(state.store.clone(), state.layout.home.clone(), &id);
    tracing::info!(project = %id, "move undone");
    Ok(Json(returned))
}

/// Move back.
///
/// Archives the Project's copy at the target with `token`, so it stops
/// acting, exports it from there and imports it here over the frozen copy:
/// its Project repo, issues, memories, decision answers and memory
/// proposals come back. Then the Project here runs again. Refused while
/// workers are at work there. When anything fails after the copy there was
/// archived, it is unarchived again and nothing here changes.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:return",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = ReturnProject,
    responses(
        (status = 200, body = ReturnReport),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`not_moved`, or `workers_running` at the target"),
        (status = 502, body = ErrorBody, description = "The target refused or could not be reached, or its copy did not import here; nothing here changed")
    )
)]
pub async fn return_project(
    state: State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<ReturnProject>,
) -> Result<Json<ReturnReport>, ApiError> {
    let State(state) = state;
    let current = {
        let id = id.clone();
        db(&state, move |s| s.project_move(&id)).await?
    };
    let Some(m) = current.filter(|m| m.returned_at.is_none()) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_moved",
            "the Project has not moved",
        ));
    };
    let there = m.moved_to.clone();
    let client = reqwest::Client::new();
    let reach = |e: reqwest::Error| bad_gateway(format!("reaching {there}: {e}"));

    // Nothing may be at work there.
    let res = client
        .get(format!("{there}/v1/projects/{id}/tasks"))
        .bearer_auth(&input.token)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(reach)?;
    let res = refused(res, &there, "listed no tasks").await?;
    let tasks: Vec<Task> = res
        .json()
        .await
        .map_err(|e| bad_gateway(format!("{there} listed no tasks: {e}")))?;
    let busy: Vec<String> = tasks.into_iter().filter(at_work).map(|t| t.title).collect();
    if !busy.is_empty() {
        return Err(workers_running(&busy));
    }

    // Fence: the copy there stops before it is copied.
    let res = client
        .post(format!("{there}/v1/projects/{id}:archive"))
        .bearer_auth(&input.token)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(reach)?;
    refused(res, &there, "did not archive its copy").await?;

    let wait = input.wait_secs.unwrap_or(DEFAULT_WAIT);
    let brought = bring_back(&state, &client, &there, &id, &input.token, wait).await;
    let import = match brought {
        Ok(import) => import,
        Err(e) => {
            let undo = client
                .post(format!("{there}/v1/projects/{id}:unarchive"))
                .bearer_auth(&input.token)
                .timeout(Duration::from_secs(120))
                .send()
                .await;
            if !undo.as_ref().is_ok_and(|r| r.status().is_success()) {
                tracing::warn!(project = %id, to = %there, "the copy there stays archived after a failed Move back");
            }
            return Err(e);
        }
    };
    let returned = {
        let id = id.clone();
        db(&state, move |s| {
            let r = s.record_return(&id)?;
            s.set_project_archived(&id, false)?;
            Ok(r)
        })
        .await?
    };
    state
        .beads
        .watch_project(state.store.clone(), state.layout.home.clone(), &id);
    tracing::info!(project = %id, from = %there, "Project moved back");
    Ok(Json(ReturnReport {
        import,
        moved: returned,
    }))
}

/// Exports the Project from `there` and imports it here over the frozen
/// copy; an error when it did not fully import.
async fn bring_back(
    state: &AppState,
    client: &reqwest::Client,
    there: &str,
    id: &str,
    token: &str,
    wait: u64,
) -> Result<ProjectImportReport, ApiError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let res = client
        .get(format!("{there}/v1/projects/{id}/export"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(wait + 600))
        .send()
        .await
        .map_err(|e| bad_gateway(format!("reaching {there}: {e}")))?;
    let res = refused(res, there, "did not export its copy").await?;
    let work = tempfile::tempdir().map_err(internal)?;
    let bundle = work.path().join("bundle.tar.gz");
    let mut file = tokio::fs::File::create(&bundle).await.map_err(internal)?;
    let mut body = res.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| bad_gateway(format!("reading {there}'s export: {e}")))?;
        file.write_all(&chunk).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    drop(file);
    let q = super::project_import::ImportQuery {
        dry_run: false,
        wait_secs: Some(wait),
    };
    let import = super::project_import::import_bundle(
        state,
        &None,
        &q,
        Some(id.to_string()),
        true,
        work.path(),
        &bundle,
    )
    .await
    .map_err(|e| {
        bad_gateway(format!(
            "{there}'s copy did not import here: {}",
            e.message()
        ))
    })?;
    let t = import.targets.first();
    if !t.is_some_and(|t| t.outcome == ImportOutcome::Imported) {
        let why = t.and_then(|t| t.detail.clone()).unwrap_or_default();
        return Err(bad_gateway(format!(
            "{there}'s copy did not import here: {why}"
        )));
    }
    Ok(import)
}

/// A worker still at work: it must reach review or be cancelled before
/// its Project moves.
fn at_work(t: &Task) -> bool {
    matches!(
        t.state,
        TaskState::Queued
            | TaskState::Running
            | TaskState::NeedsDecision
            | TaskState::Blocked
            | TaskState::Paused
    )
}

fn workers_running(busy: &[String]) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "workers_running",
        format!(
            "wait for these workers to reach review, or cancel them: {}",
            busy.join(", ")
        ),
    )
}

/// `res` when it succeeded, else a 502 saying what `there` did not do.
async fn refused(
    res: reqwest::Response,
    there: &str,
    what: &str,
) -> Result<reqwest::Response, ApiError> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    let why = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or(text);
    Err(bad_gateway(format!("{there} {what} ({status}): {why}")))
}

/// `to` without a trailing slash, when it is an http(s) URL.
fn target_url(to: &str) -> Result<String, ApiError> {
    let to = to.trim().trim_end_matches('/');
    let ok = reqwest::Url::parse(to)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "https" | "http") && u.host().is_some());
    if !ok {
        return Err(ApiError::invalid(format!("{to:?} is not an http(s) URL")));
    }
    Ok(to.to_string())
}

fn tokio_util_stream(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buf = vec![0u8; 256 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(buf), Some(file)))
            }
            Err(e) => Some((Err(e), None)),
        }
    })
}

fn bad_gateway(why: String) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, "target_failed", why)
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(e.to_string())
}
