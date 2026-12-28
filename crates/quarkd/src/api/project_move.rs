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

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    CheckLevel, ErrorBody, ImportOutcome, MoveProject, MoveReport, MovedTarget, Project,
    ProjectImportReport, ProjectMove, ProjectStatus, ReturnProject, ReturnReport, SplitPlan, Task,
    TaskState, UnmoveProject,
};
use utoipa::OpenApi;

use super::{db, ApiError, AppState};
use crate::memory_guard::Claim;
use crate::project_export::{self, Sources};
use crate::runtime::DaemonRuntime;
use crate::store::StoreError;

const DEFAULT_WAIT: u64 = 300;

/// One move at a time: a move goes on when its caller leaves, so asking
/// again must wait for it and then find the Project moved.
static MOVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
/// alone. With `group` the office and all its teams move together, each
/// keeping its id, and freeze here once every one is imported. Refused while
/// workers are still at work (they must reach review or be cancelled first) or when preflight blocks the export. Sends the bundle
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
        (status = 502, body = ErrorBody, description = "The target refused or could not be reached; nothing here changed"),
        (status = 507, body = ErrorBody, description = "`low_memory`: it would not fit in the target's memory; nothing here changed")
    )
)]
pub async fn move_project(
    state: State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<MoveProject>,
) -> Result<Json<MoveReport>, ApiError> {
    let State(state) = state;
    let to = target_url(&input.to)?;
    let _one = MOVING.lock().await;
    let project = {
        let id = id.clone();
        db(&state, move |s| s.get_project(&id)).await?
    };
    if input.group && input.split.is_some() {
        return Err(ApiError::invalid("a split takes one Project, not a group"));
    }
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
    // The office and its teams, when the Project moves with its group.
    let group = if input.group {
        Some(group_of(&state, &project).await?).filter(|(_, teams)| !teams.is_empty())
    } else {
        not_in_group(&state, &project).await?;
        None
    };
    let members: Vec<Project> = match &group {
        Some((office, teams)) => std::iter::once(office).chain(teams).cloned().collect(),
        None => vec![project.clone()],
    };
    if let Some(p) = members
        .iter()
        .find(|p| p.status == ProjectStatus::Provisioning)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "provisioning",
            format!(
                "{} is still being set up; try again once it is ready",
                p.name
            ),
        ));
    }
    let busy: Vec<String> = {
        let ids: Vec<String> = members.iter().map(|p| p.id.clone()).collect();
        db(&state, move |s| {
            let mut all = Vec::new();
            for id in &ids {
                all.extend(s.list_tasks(id)?);
            }
            Ok(all)
        })
        .await?
        .into_iter()
        .filter(at_work)
        .map(|t| t.title)
        .collect()
    };
    if !busy.is_empty() {
        return Err(workers_running(&busy));
    }

    let coming = match &input.split {
        Some(spec) => spec.targets.len().max(1) as u64,
        None => members.len() as u64,
    };
    has_room(&to, &input.token, coming, 0).await?;

    let root = tempfile::tempdir().map_err(internal)?;
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    let manifest = match (&input.split, &group) {
        (_, Some((office, teams))) => {
            project_export::export_group(&src, office, teams, root.path()).await?
        }
        (Some(spec), None) => {
            project_export::export_split(&src, &project, spec, root.path()).await?
        }
        (None, None) => project_export::export(&src, &project, root.path()).await?,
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
    let targets = manifest.targets.len().max(1) as u64;
    // Several Projects go to the import of bundles; a whole Project keeps its id and goes to its own import.
    let url = if input.split.is_some() || group.is_some() {
        format!("{to}/v1/imports/project?moved=true&wait_secs={wait}&projects={targets}")
    } else {
        format!("{to}/v1/projects/{id}/import?moved=true&wait_secs={wait}&projects={targets}")
    };
    let file = tokio::fs::File::open(packed.path())
        .await
        .map_err(internal)?;
    let len = file.metadata().await.map_err(internal)?.len();
    has_room(&to, &input.token, targets, len).await?;
    let body = reqwest::Body::wrap_stream(tokio_util_stream(file));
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
    let import: ProjectImportReport = super::long_answer::parse(&text)
        .map_err(|why| bad_gateway(format!("{to} did not finish the import: {why}")))?;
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
    for p in &members {
        super::lifecycle::archive(&state, &p.id).await?;
        if let Err(e) = super::lifecycle::stop_coordinator(&state, &p.id).await {
            tracing::warn!(project = %p.id, error = %e, "the moved Project's coordinator did not stop");
        }
    }
    let moved = if let Some((office, _)) = group {
        let (id, to) = (id.clone(), to.clone());
        let ids: Vec<(String, bool)> = members
            .iter()
            .map(|p| (p.id.clone(), p.archived_at.is_some()))
            .collect();
        db(&state, move |s| {
            s.record_group_move(&office.id, &ids, &to)?;
            s.project_move(&id)?.ok_or(StoreError::NotFound)
        })
        .await?
    } else {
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
    let _one = MOVING.lock().await;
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
    let group = moved_group(&state, &m).await?;
    // A group's Projects there (a team may have joined it since), a
    // split's, or the Project's own copy.
    let there: Vec<String> = if let Some((office, members)) = &group {
        let mut ids: Vec<String> = members.iter().map(|(id, _)| id.clone()).collect();
        for p in teams_there(&m.moved_to, office, &input.token).await? {
            if !ids.contains(&p.id) {
                ids.push(p.id);
            }
        }
        ids
    } else if m.targets.is_empty() {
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
    let back = group.map_or_else(|| vec![(id.clone(), false)], |(_, members)| members);
    let returned = unfreeze(&state, &id, back).await?;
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
        (status = 502, body = ErrorBody, description = "The target refused or could not be reached, or its copy did not import here; nothing here changed"),
        (status = 507, body = ErrorBody, description = "`low_memory`: it would not fit in this Quark Cluster's memory")
    )
)]
pub async fn return_project(
    state: State<AppState>,
    axum::Extension(rt): axum::Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    Json(input): Json<ReturnProject>,
) -> Result<Json<ReturnReport>, ApiError> {
    let State(state) = state;
    let _one = MOVING.lock().await;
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
    let group = moved_group(&state, &m).await?;
    let there = m.moved_to.clone();
    // What comes back, and whether it was archived there: the group as it
    // is there now, or this Project's own copy.
    let mut copies = vec![(id.clone(), false)];
    let whole = group.as_ref().map(|(office, _)| office.clone());
    if let Some(office) = &whole {
        copies = vec![(office.clone(), false)];
        copies.extend(
            teams_there(&there, office, &input.token)
                .await?
                .into_iter()
                .map(|p| (p.id, p.archived_at.is_some())),
        );
    }
    let client = quark_client::http_builder().build().map_err(internal)?;
    let reach = |e: reqwest::Error| bad_gateway(format!("reaching {there}: {e}"));

    // Nothing may be at work there.
    let mut busy: Vec<String> = Vec::new();
    for (pid, _) in &copies {
        let res = client
            .get(format!("{there}/v1/projects/{pid}/tasks"))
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
        busy.extend(tasks.into_iter().filter(at_work).map(|t| t.title));
    }
    if !busy.is_empty() {
        return Err(workers_running(&busy));
    }

    let room = rt.memory.as_ref().map(|m| m.claim(copies.len() as u64, 0));
    let room = room.transpose()?;

    // Fence: the copies there stop before they are copied.
    let live: Vec<&String> = copies.iter().filter(|(_, a)| !a).map(|(p, _)| p).collect();
    let fence = async {
        for pid in &live {
            let res = client
                .post(format!("{there}/v1/projects/{pid}:archive"))
                .bearer_auth(&input.token)
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(reach)?;
            refused(res, &there, "did not archive its copy").await?;
        }
        Ok::<_, ApiError>(())
    }
    .await;

    let wait = input.wait_secs.unwrap_or(DEFAULT_WAIT);
    let from = whole.as_deref().unwrap_or(&id);
    let brought = match fence {
        Ok(()) => {
            bring_back(
                &state,
                &client,
                &there,
                from,
                whole.is_some(),
                &input.token,
                wait,
                room,
            )
            .await
        }
        Err(e) => Err(e),
    };
    let import = match brought {
        Ok(import) => import,
        Err(e) => {
            for pid in &live {
                let undo = client
                    .post(format!("{there}/v1/projects/{pid}:unarchive"))
                    .bearer_auth(&input.token)
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await;
                if !undo.as_ref().is_ok_and(|r| r.status().is_success()) {
                    tracing::warn!(project = %pid, to = %there, "the copy there stays archived after a failed Move back");
                }
            }
            return Err(e);
        }
    };
    let returned = unfreeze(&state, &id, copies).await?;
    tracing::info!(project = %id, from = %there, "Project moved back");
    Ok(Json(ReturnReport {
        import,
        moved: returned,
    }))
}

/// The program office `project` is or belongs to, and its teams still here.
pub(super) async fn group_of(
    state: &AppState,
    project: &Project,
) -> Result<(Project, Vec<Project>), ApiError> {
    let office = project
        .parent_id
        .clone()
        .unwrap_or_else(|| project.id.clone());
    db(state, move |s| {
        let mut teams = Vec::new();
        for t in s.project_children(&office)? {
            if !s.is_moved(&t.id)? {
                teams.push(t);
            }
        }
        Ok((s.get_project(&office)?, teams))
    })
    .await
}

/// For a Project that moved with its group: the office's id, and every
/// member still frozen here with whether it was archived before. None once
/// the office is back, so a team left behind there is handled on its own.
async fn moved_group(
    state: &AppState,
    m: &ProjectMove,
) -> Result<Option<(String, Vec<(String, bool)>)>, ApiError> {
    let Some(office) = m.group.clone() else {
        return Ok(None);
    };
    let pid = office.clone();
    let members = db(state, move |s| s.group_moved(&pid)).await?;
    Ok(members
        .iter()
        .any(|(id, _)| *id == office)
        .then_some((office, members)))
}

/// The teams under `office` at `there`; none when the office is gone.
async fn teams_there(there: &str, office: &str, token: &str) -> Result<Vec<Project>, ApiError> {
    let res = quark_client::http_builder()
        .build()
        .map_err(internal)?
        .get(format!("{there}/v1/projects/{office}/children"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| bad_gateway(format!("reaching {there}: {e}")))?;
    if res.status() == StatusCode::NOT_FOUND {
        return Ok(Vec::new());
    }
    refused(res, there, "listed no teams")
        .await?
        .json()
        .await
        .map_err(|e| bad_gateway(format!("{there} listed no teams: {e}")))
}

/// Ends the move of each of `back`, which run here again unless they are
/// (`true`) archived. Answers `id`'s move.
async fn unfreeze(
    state: &AppState,
    id: &str,
    back: Vec<(String, bool)>,
) -> Result<ProjectMove, ApiError> {
    for (pid, archived) in back {
        let p = pid.clone();
        db(state, move |s| {
            // A team made there has no move to end.
            if s.is_moved(&p)? {
                s.record_return(&p)?;
            }
            s.set_project_archived(&p, archived)
        })
        .await?;
        if !archived {
            state
                .beads
                .watch_project(state.store.clone(), state.layout.home.clone(), &pid);
        }
    }
    let id = id.to_string();
    db(state, move |s| {
        s.project_move(&id)?.ok_or(StoreError::NotFound)
    })
    .await
}

/// Exports the Project, or with `group` the program office and its teams,
/// from `there` and imports it here over the frozen
/// copy; an error when it did not fully import.
#[allow(clippy::too_many_arguments)]
async fn bring_back(
    state: &AppState,
    client: &reqwest::Client,
    there: &str,
    id: &str,
    group: bool,
    token: &str,
    wait: u64,
    room: Option<Claim>,
) -> Result<ProjectImportReport, ApiError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let res = client
        .get(format!("{there}/v1/projects/{id}/export?group={group}"))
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
        moved: false,
        ..Default::default()
    };
    let import = super::project_import::import_bundle(
        state,
        &None,
        &q,
        (!group).then(|| id.to_string()),
        true,
        room,
        work.path(),
        &bundle,
        None,
    )
    .await
    .map_err(|e| {
        bad_gateway(format!(
            "{there}'s copy did not import here: {}",
            e.message()
        ))
    })?;
    if !imported(&import, 1) {
        let why = import
            .targets
            .iter()
            .find(|t| t.outcome != ImportOutcome::Imported)
            .and_then(|t| t.detail.clone())
            .unwrap_or_default();
        return Err(bad_gateway(format!(
            "{there}'s copy did not import here: {why}"
        )));
    }
    Ok(import)
}

/// Asks `to` whether `projects` more Projects and a bundle of `bytes` fit
/// in its memory, so a move that can't finish never starts. Only a clear no
/// (507) stops it: an older Quark has no such route, and one that can't be
/// reached is reported by the move itself.
async fn has_room(to: &str, token: &str, projects: u64, bytes: u64) -> Result<(), ApiError> {
    let res = quark_client::http_builder()
        .build()
        .map_err(internal)?
        .get(format!(
            "{to}/v1/imports/room?projects={projects}&bytes={bytes}"
        ))
        .bearer_auth(token)
        .timeout(Duration::from_secs(30))
        .send()
        .await;
    match res {
        Ok(r) if r.status() == StatusCode::INSUFFICIENT_STORAGE => {
            let e: Option<ErrorBody> = r.json().await.ok();
            Err(ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "low_memory",
                e.map(|e| e.error.message)
                    .unwrap_or_else(|| "Quark there does not have enough memory".into()),
            ))
        }
        _ => Ok(()),
    }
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
            "{} is a team in {}, so it cannot move alone; move the whole group, or take it out of {} first",
            project.name, office.name, office.name
        )
    } else if !teams.is_empty() {
        format!(
            "{} is the program office of {}, so it cannot move without them; move the whole group",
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
pub(crate) fn at_work(t: &Task) -> bool {
    matches!(
        t.state,
        TaskState::Queued
            | TaskState::Running
            | TaskState::NeedsDecision
            | TaskState::Blocked
            | TaskState::Paused
    )
}

pub(super) fn workers_running(busy: &[String]) -> ApiError {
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
