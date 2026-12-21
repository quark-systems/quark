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
    CheckLevel, ErrorBody, ImportOutcome, MoveProject, MoveReport, MovedTarget, Project,
    ProjectImportReport, ProjectMove, ReturnProject, ReturnReport, SplitPlan, Task, TaskState,
    UnmoveProject,
};
use utoipa::OpenApi;

use super::{db, ApiError, AppState};
use crate::project_export::{self, Sources};

const DEFAULT_WAIT: u64 = 300;

#[derive(OpenApi)]
#[openapi(
    paths(move_project, unmove_project, return_project, get_move, split_plan),
    components(schemas(
        SplitPlan,
        MovedTarget,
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
    axum::Router::new()
        .route("/v1/projects/{id}/move", axum::routing::get(get_move))
        .route(
            "/v1/projects/{id}/split-plan",
            axum::routing::get(split_plan),
        )
}

/// Where a Project's coordinator keeps a split plan: `export/` in its
/// workspace, with one `teams/<team>/` folder per new Project.
pub const PLAN_DIR: &str = "export";

#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SplitPlanQuery {
    /// The program office: one more Project, of this name, that takes
    /// everything no team takes and that the teams belong to. Default
    /// `Program office`; empty for none.
    pub rest: Option<String>,
}

/// The Project's split plan, as the split a move takes.
///
/// Reads `export/teams/<team>/` in the Project's workspace (see `quarkd
/// export --split`). 404 when there is no plan.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split-plan",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), SplitPlanQuery),
    responses(
        (status = 200, body = SplitPlan),
        (status = 400, body = ErrorBody, description = "The plan is there but cannot be read"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn split_plan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<SplitPlanQuery>,
) -> Result<Json<SplitPlan>, ApiError> {
    let project = db(&state, move |s| s.get_project(&id)).await?;
    let Some(dir) = project
        .workspace_path
        .as_deref()
        .map(|w| std::path::Path::new(w).join(PLAN_DIR))
        .filter(|d| d.join("teams").is_dir())
    else {
        return Err(ApiError::not_found());
    };
    let rest = match q.rest {
        Some(r) if r.trim().is_empty() => None,
        Some(r) => Some(r.trim().to_string()),
        None => Some(OFFICE.to_string()),
    };
    let read_dir = dir.clone();
    let (spec, notes) =
        tokio::task::spawn_blocking(move || crate::split_plan::read(&read_dir, rest.as_deref()))
            .await
            .map_err(internal)?
            .map_err(|e| ApiError::invalid(e.to_string()))?;
    Ok(Json(SplitPlan {
        dir: dir.to_string_lossy().into_owned(),
        spec,
        shared_memories: notes.shared_memories.len(),
        shared_artifacts: notes.shared_artifacts.len(),
        lenient: notes.lenient,
    }))
}

/// The default name of the Project a split's teams belong to.
pub const OFFICE: &str = "Program office";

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
/// Refused for a Project in a group (a team, or a program office with teams):
/// what a group shares only works inside one Quark, so none of it moves
/// alone. Refused while workers are still at work (they must reach review or be
/// cancelled first) or when preflight blocks the export. Sends the bundle
/// to `to`'s `/v1/projects/{id}/import` with `token` as a bearer token.
/// With `split` the Project moves as several (teams and their program
/// office, say): the split bundle goes to `to`'s `/v1/imports/project`.
/// When the target reports every Project imported, the Project here is
/// frozen and the move recorded; when the target is still setting one up,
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
        (status = 409, body = ErrorBody, description = "`moved` already, `in_group` (it has a program office or teams), `workers_running`, `preflight` blocked, or still provisioning"),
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
    not_in_group(&state, &project).await?;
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
    let manifest = match &input.split {
        Some(spec) => project_export::export_split(&src, &project, spec, root.path()).await?,
        None => project_export::export(&src, &project, root.path()).await?,
    };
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
    // A split makes new Projects there, so it goes to the import of
    // bundles; a whole Project keeps its id and goes to its own import.
    let url = if input.split.is_some() {
        format!("{to}/v1/imports/project?wait_secs={wait}")
    } else {
        format!("{to}/v1/projects/{id}/import?wait_secs={wait}")
    };
    let file = tokio::fs::File::open(packed.path())
        .await
        .map_err(internal)?;
    let len = file.metadata().await.map_err(internal)?.len();
    let body = reqwest::Body::wrap_stream(tokio_util_stream(file));
    let targets = manifest.targets.len().max(1) as u64;
    let res = quark_client::http_builder()
        .build()
        .map_err(internal)?
        .post(&url)
        .bearer_auth(&input.token)
        .header("content-type", "application/gzip")
        .header("content-length", len)
        .timeout(Duration::from_secs(wait * targets + 600))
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
    if !imported(&import, manifest.targets.len()) {
        return Ok(Json(MoveReport {
            import,
            moved: None,
        }));
    }
    let made: Vec<MovedTarget> = if input.split.is_some() {
        import
            .targets
            .iter()
            .map(|t| MovedTarget {
                project_id: t.project_id.clone(),
                name: t.name.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };

    // Freeze: archived, coordinator stopped, the move recorded.
    super::lifecycle::archive(&state, &id).await?;
    if let Err(e) = super::lifecycle::stop_coordinator(&state, &id).await {
        tracing::warn!(project = %id, error = %e, "the moved Project's coordinator did not stop");
    }
    let moved = {
        let (id, to) = (id.clone(), to.clone());
        db(&state, move |s| s.record_move(&id, &to, &made)).await?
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
    // A split's Projects there, or the Project's own copy.
    let there: Vec<String> = if m.targets.is_empty() {
        vec![id.clone()]
    } else {
        m.targets.iter().map(|t| t.project_id.clone()).collect()
    };
    for pid in &there {
        let url = format!("{}/v1/projects/{pid}:archive", m.moved_to);
        let res = quark_client::http_builder()
            .build()
            .map_err(internal)?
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
                "{} did not archive {pid} ({status}): {text}",
                m.moved_to
            )));
        }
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
        (status = 409, body = ErrorBody, description = "`not_moved`, `split_move` (it moved as several Projects), or `workers_running` at the target"),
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
    if !m.targets.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "split_move",
            "the Project moved as several Projects, so there is no one copy to bring back; undo the move instead, or move each one back on its own",
        ));
    }
    let there = m.moved_to.clone();
    let client = quark_client::http_builder().build().map_err(internal)?;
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

/// Refuses a team, or a program office with teams still here: moved alone it
/// would lose its office, and issues across the group would wait forever.
async fn not_in_group(state: &AppState, project: &Project) -> Result<(), ApiError> {
    let (id, parent) = (project.id.clone(), project.parent_id.clone());
    let (office, teams) = db(state, move |s| {
        let office = parent.map(|p| s.get_project(&p)).transpose()?;
        let mut teams = Vec::new();
        for t in s.project_children(&id)? {
            if !s.is_moved(&t.id)? {
                teams.push(t.name);
            }
        }
        Ok((office, teams))
    })
    .await?;
    let why = if let Some(office) = office {
        format!(
            "{} is a team in {}, so it cannot move alone; take it out of {} first",
            project.name, office.name, office.name
        )
    } else if !teams.is_empty() {
        format!(
            "{} is the program office of {}, so it cannot move without them; take them out of it first",
            project.name,
            teams.join(", ")
        )
    } else {
        return Ok(());
    };
    Err(ApiError::new(StatusCode::CONFLICT, "in_group", why))
}

/// Whether the target imported every one of the `expected` Projects.
fn imported(r: &ProjectImportReport, expected: usize) -> bool {
    r.targets.len() >= expected.max(1)
        && r.targets
            .iter()
            .all(|t| t.outcome == ImportOutcome::Imported)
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
