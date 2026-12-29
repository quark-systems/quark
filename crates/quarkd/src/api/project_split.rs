//! Splitting a Project into teams where it lives (quark#614):
//! `GET`, `PUT` and `DELETE /v1/projects/{id}/split`, and its preview.
//!
//! The plan is a [`quark_systems::SplitSpec`] kept with a revision, so the
//! coordinator and people can both change it. The Project itself becomes the
//! program office and keeps what no team takes.
//!
//! `POST /v1/projects/{id}:split` applies it. The teams are imported from a
//! bundle of the Project, as a move does, then the Project gives up what
//! they took: issues are closed, not deleted, so their history and every
//! reference to them stay. The bundle and what was taken are kept while a
//! split is applied, and each step can run again, so a split that stopped
//! goes on where it was. `POST /v1/projects/{id}:unsplit` undoes it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_auth::Claims;
use quark_core::ProjectId;
use quark_systems::{
    ApplySplit, BundleManifest, CheckLevel, ErrorBody, ImportOutcome, Project, ProjectImportReport,
    ProjectLink, ProjectSplit, SaveProjectSplit, SplitItem, SplitItemKind, SplitPreview,
    SplitReport, SplitSpec, SplitState, TeamWork, UndoSplit, UndoSplitPreview,
};
use utoipa::OpenApi;

use super::beads::issues;
use super::project_import::{import_bundle, target_id, ImportQuery};
use super::{db, ApiError, AppState};
use crate::beads::BeadsError;
use crate::memory_guard::Claim;
use crate::project_export::{self, Sources};
use crate::project_repo::paths_of as repo;
use crate::runtime::DaemonRuntime;
use crate::store::project_splits::{SplitRecord, TakenTeam};
use crate::store::LinkKey;

#[derive(OpenApi)]
#[openapi(
    paths(
        get_split,
        save_split,
        discard_split,
        preview_split,
        apply_split,
        preview_undo,
        undo_split
    ),
    components(schemas(
        ProjectSplit,
        SaveProjectSplit,
        SplitState,
        ApplySplit,
        UndoSplit,
        SplitReport,
        SplitPreview,
        SplitItem,
        SplitItemKind,
        UndoSplitPreview,
        TeamWork
    ))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/v1/projects/{id}/split",
            axum::routing::get(get_split)
                .put(save_split)
                .delete(discard_split),
        )
        .route(
            "/v1/projects/{id}/split/preview",
            axum::routing::get(preview_split),
        )
        .route(
            "/v1/projects/{id}/split/undo",
            axum::routing::get(preview_undo),
        )
}

/// The plan to split the Project into teams.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectSplit),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn get_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectSplit>, ApiError> {
    plan(&state, &id).await.map(Json)
}

/// Write the plan to split the Project, or change it.
///
/// Each target becomes a team with the repos, issues (by id or label),
/// memories and library artifacts it names; the Project keeps the rest and
/// becomes their program office. `revision` is the plan this changes, 0 for
/// a first one. The plan is checked against the Project before it is saved.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SaveProjectSplit,
    responses(
        (status = 200, body = ProjectSplit),
        (status = 400, body = ErrorBody, description = "A team names something the Project does not have, two teams take the same item, or this Project cannot be split"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The plan changed since `revision`, or is applied (`already_split`)")
    )
)]
pub async fn save_split(
    State(state): State<AppState>,
    claims: Option<axum::Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<SaveProjectSplit>,
) -> Result<Json<ProjectSplit>, ApiError> {
    let by =
        super::owners::caller_as_owner(claims.as_deref(), None).map_or("you".into(), |o| o.name);
    let (project, now) = db(&state, {
        let id = id.clone();
        move |s| Ok((s.get_project(&id)?, s.project_split(&id)?))
    })
    .await?;
    if now.is_some_and(|p| p.state != SplitState::Proposed) {
        return Err(conflict(
            "already_split",
            "this split is applied; undo it, or discard its record to plan another",
        ));
    }
    check(&state, &project, &input.spec).await?;
    db(&state, move |s| {
        s.save_project_split(&id, input.revision, &input.spec, &by)
    })
    .await
    .map(Json)
}

/// Discard the plan to split the Project.
///
/// For an applied split this keeps the teams and forgets how to undo it, so
/// a new plan can be written. One being applied stays.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn discard_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if db(&state, move |s| s.discard_project_split(&id)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// What the plan would do now: each team's counts, the dependencies that
/// become links between Projects, what the Project keeps (`left_behind`),
/// what stands in the way (`checks`), and where every issue, memory and
/// library file goes (`items`).
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split/preview",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = SplitPreview),
        (status = 400, body = ErrorBody, description = "The plan no longer fits the Project"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn preview_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SplitPreview>, ApiError> {
    let plan = plan(&state, &id).await?;
    let project = db(&state, move |s| s.get_project(&id)).await?;
    check(&state, &project, &plan.spec).await.map(Json)
}

async fn plan(state: &AppState, id: &str) -> Result<ProjectSplit, ApiError> {
    let pid = id.to_string();
    let mut split = db(state, move |s| {
        s.get_project(&pid)?;
        s.project_split(&pid)
    })
    .await?
    .ok_or_else(ApiError::not_found)?;
    split.running = Working::has(id);
    Ok(split)
}

/// Works the split out without keeping it.
async fn check(
    state: &AppState,
    project: &Project,
    spec: &SplitSpec,
) -> Result<SplitPreview, ApiError> {
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    Ok(project_export::preview_teams(&src, project, spec).await?)
}

/// The Projects whose split or transfer is being applied or undone now, on
/// either side of it.
static WORKING: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());

/// Holds one Project in [`WORKING`].
pub(super) struct Working(String);

impl Working {
    pub(super) fn has(id: &str) -> bool {
        WORKING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    pub(super) fn on(id: &str) -> Result<Self, ApiError> {
        let mut busy = WORKING.lock().unwrap_or_else(|e| e.into_inner());
        if busy.insert(id.to_string()) {
            Ok(Self(id.to_string()))
        } else {
            Err(conflict(
                "split_running",
                "a split or transfer of this Project is being applied or undone; wait for it",
            ))
        }
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let mut busy = WORKING.lock().unwrap_or_else(|e| e.into_inner());
        busy.remove(&self.0);
    }
}

/// Apply the plan: make its teams, and make the Project their program
/// office.
///
/// Each team gets what the plan gives it and becomes a team of this
/// Project. Here, the issues it took are closed as moved, its memories
/// forgotten and its library files removed; dependencies across Projects
/// become links. Answers with state `applying` when a team is not set up in
/// time or this Quark could not make it; apply again to finish.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:split",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = ApplySplit,
    responses(
        (status = 200, body = SplitReport),
        (status = 400, body = ErrorBody, description = "The plan no longer fits the Project"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan"),
        (status = 409, body = ErrorBody, description = "The plan changed since `revision` or is applied, `split_blocked`, `moved` or `split_running`"),
        (status = 507, body = ErrorBody, description = "`low_memory`: the teams would not fit in this Quark Cluster's memory")
    )
)]
pub async fn apply_split(
    State(state): State<AppState>,
    axum::Extension(rt): axum::Extension<Arc<DaemonRuntime>>,
    person: Option<axum::Extension<crate::person::Person>>,
    Path(id): Path<String>,
    Json(input): Json<ApplySplit>,
) -> Result<Json<SplitReport>, ApiError> {
    // The request's Person travels through `apply` and `make_teams`
    // to `import_bundle`, where each team's new Project takes it
    // as its starter and accountable person.
    let changed_by = person.as_deref().cloned();
    // On its own task, so it finishes when the caller goes away.
    tokio::spawn(async move {
        let _one = Working::on(&id)?;
        apply(&state, &rt, &id, &input, changed_by).await
    })
    .await
    .map_err(internal)?
    .map(Json)
}

/// What undoing the split would leave behind: work the teams did since, and
/// workers that must finish first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/split/undo",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = UndoSplitPreview),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`not_split`, or a team `moved`")
    )
)]
pub async fn preview_undo(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<UndoSplitPreview>, ApiError> {
    if plan(&state, &id).await?.state == SplitState::Proposed {
        return Err(conflict("not_split", "this split has not been applied"));
    }
    let record = record(&state, &id).await?;
    let teams = made(&state, &record).await?;
    left_by_undo(&state, &teams).await.map(Json)
}

/// Undo an applied split, or one that stopped part way.
///
/// The teams are archived, never deleted, and what they took is back in
/// this Project as it was. Work done in a team since stays there, so undoing
/// is refused when there is any, unless `discard_work` is set. The plan
/// stays, open to changes.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:unsplit",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = UndoSplit,
    responses(
        (status = 200, body = ProjectSplit),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`not_split`, `work_since`, `workers_running`, `moved` or `split_running`")
    )
)]
pub async fn undo_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UndoSplit>,
) -> Result<Json<ProjectSplit>, ApiError> {
    tokio::spawn(async move {
        let _one = Working::on(&id)?;
        undo(&state, &id, &input).await
    })
    .await
    .map_err(internal)?
    .map(Json)
}

async fn apply(
    state: &AppState,
    rt: &DaemonRuntime,
    id: &str,
    input: &ApplySplit,
    changed_by: Option<crate::person::Person>,
) -> Result<SplitReport, ApiError> {
    let split = plan(state, id).await?;
    if split.revision != input.revision {
        return Err(conflict(
            "conflict",
            "the split plan changed since you read it; read it again",
        ));
    }
    if split.state == SplitState::Applied {
        return Err(conflict("already_split", "this split is applied already"));
    }
    not_moved(state, id).await?;
    let project = get(state, id).await?;
    // One that is being applied may have made its teams; the import counts
    // those still to come.
    let proposed = split.state == SplitState::Proposed;
    let teams = if proposed {
        split.spec.targets.len()
    } else {
        0
    };
    let room = rt.memory.as_ref().map(|m| m.claim(teams as u64, 0));
    let room = room.transpose()?;
    if proposed {
        start(state, &project, &split).await?;
    }
    let import = make_teams(state, &project, input.wait_secs, room, changed_by).await?;
    let made = import
        .targets
        .iter()
        .all(|t| t.outcome == ImportOutcome::Imported);
    if made {
        let record = record(state, id).await?;
        give_up(state, &project, &record).await?;
        let pid = id.to_string();
        db(state, move |s| s.finish_split(&pid)).await?;
        let _ = std::fs::remove_file(bundle_path(state, id));
        tell(state, &project, &record).await;
    }
    Ok(SplitReport {
        split: finished(state, id).await?,
        import,
    })
}

/// Keeps the teams' bundle and what they take, from the Project as it is
/// now, and marks the split as being applied.
async fn start(state: &AppState, project: &Project, split: &ProjectSplit) -> Result<(), ApiError> {
    let root = tempfile::tempdir().map_err(internal)?;
    let src = Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    };
    let manifest = project_export::export_teams(&src, project, &split.spec, root.path()).await?;
    let blocks: Vec<&str> = manifest
        .checks
        .iter()
        .filter(|c| c.level == CheckLevel::Block)
        .map(|c| c.message.as_str())
        .collect();
    if !blocks.is_empty() {
        return Err(conflict("split_blocked", &blocks.join("; ")));
    }
    let taken = taken(project, &split.spec, &manifest, root.path())?;
    let to = bundle_path(state, &project.id);
    tokio::task::spawn_blocking(move || {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(internal)?;
        }
        project_export::pack(root.path(), &to).map_err(ApiError::from)
    })
    .await
    .map_err(internal)??;
    let (pid, revision) = (project.id.clone(), split.revision);
    db(state, move |s| s.start_split(&pid, revision, &taken)).await
}

/// What each team in the bundle at `root` takes.
fn taken(
    project: &Project,
    spec: &SplitSpec,
    m: &BundleManifest,
    root: &FsPath,
) -> Result<SplitRecord, ApiError> {
    let library = match project.project_repo_path.as_deref().map(FsPath::new) {
        Some(bare) if bare.is_dir() => project_export::artifacts_of(bare, &project.id)?,
        _ => Vec::new(),
    };
    let repo_head = project
        .project_repo_path
        .as_deref()
        .map(FsPath::new)
        .filter(|b| b.is_dir())
        .and_then(|b| crate::project_repo::git(Some(b), &["rev-parse", "main"]).ok());
    let mut teams = Vec::new();
    for (t, s) in m.targets.iter().zip(&spec.targets) {
        let dir = root.join(project_export::TARGETS_DIR).join(&t.dir);
        let lines = |file: &str, key: &str, value: Option<&str>| {
            let text = std::fs::read_to_string(dir.join(file)).map_err(internal)?;
            let mut out = BTreeMap::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let v: serde_json::Value = serde_json::from_str(line).map_err(internal)?;
                let field = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                out.insert(field(key), value.map_or_else(|| line.to_string(), field));
            }
            Ok::<_, ApiError>(out)
        };
        teams.push(TakenTeam {
            project_id: target_id(m, t),
            name: t.name.clone(),
            issues: lines("issues.jsonl", "id", Some("status"))?,
            memories: lines("memories.jsonl", "key", None)?,
            artifacts: library
                .iter()
                .filter(|(id, slug)| s.artifacts.iter().any(|a| a == id || a == slug))
                .cloned()
                .collect(),
        });
    }
    Ok(SplitRecord { repo_head, teams })
}

/// Imports the kept bundle here; teams an earlier try made are only
/// finished.
async fn make_teams(
    state: &AppState,
    project: &Project,
    wait_secs: Option<u64>,
    room: Option<Claim>,
    changed_by: Option<crate::person::Person>,
) -> Result<ProjectImportReport, ApiError> {
    let work = tempfile::tempdir().map_err(internal)?;
    // The import consumes the file it is given.
    let bundle = work.path().join("bundle.tar.gz");
    tokio::fs::copy(bundle_path(state, &project.id), &bundle)
        .await
        .map_err(internal)?;
    let pid = project.id.clone();
    let owner = db(state, move |s| s.project_owner(&pid)).await?;
    let q = ImportQuery {
        wait_secs,
        in_place: true,
        ..Default::default()
    };
    import_bundle(
        state,
        &owner,
        &q,
        None,
        false,
        room,
        work.path(),
        &bundle,
        changed_by,
    )
    .await
}

/// Makes the teams this Project's, and takes out of it what they took.
async fn give_up(
    state: &AppState,
    project: &Project,
    record: &SplitRecord,
) -> Result<(), ApiError> {
    let (pid, teams) = (project.id.clone(), record.teams.clone());
    db(state, move |s| {
        for t in &teams {
            s.set_project_parent(&t.project_id, Some(&pid))?;
        }
        Ok(())
    })
    .await?;

    let (home, store, beads) = (&state.layout.home, &state.store, &state.beads);
    let list = issues(state).provider(&project.id).list().await?;
    let new_home = |issue: &str| {
        record
            .teams
            .iter()
            .find(|t| t.issues.contains_key(issue))
            .map(|t| t.project_id.clone())
    };
    // An issue that stays and waits for one that went is held by a link;
    // closing the one here would free it.
    for i in list.iter().filter(|i| i.status != "closed") {
        if new_home(&i.id).is_some() {
            continue;
        }
        for on in &i.blocked_by {
            let (Some(team), Some(blocker)) = (new_home(on), list.iter().find(|x| x.id == *on))
            else {
                continue;
            };
            if blocker.status == "closed" {
                continue;
            }
            let (pid, issue, on) = (project.id.clone(), i.id.clone(), on.clone());
            db(state, move |s| {
                s.add_project_link(&pid, &issue, &team, &on, crate::cross_links::KIND)
            })
            .await?;
        }
    }
    // Links with other Projects follow their issue.
    repoint(state, &project.id, |p, issue| {
        if p == project.id {
            new_home(issue)
        } else {
            None
        }
    })
    .await?;
    crate::cross_links::reconcile(&issues(state), store, None).await;

    let taken = list
        .iter()
        .filter(|i| i.status != "closed")
        .filter_map(|i| {
            let t = record.teams.iter().find(|t| t.issues.contains_key(&i.id))?;
            Some((i.id.clone(), moved_to(&t.name)))
        })
        .collect();
    close_all(state, &project.id, taken).await?;
    for t in &record.teams {
        for key in t.memories.keys() {
            match beads.forget(store, home, &project.id, key).await {
                Ok(()) | Err(BeadsError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    let slugs: Vec<String> = record.teams.iter().flat_map(library_paths).collect();
    if let Some((bare, checkout)) = repo(project) {
        let names: Vec<&str> = record
            .teams
            .iter()
            .filter(|t| !t.artifacts.is_empty())
            .map(|t| t.name.as_str())
            .collect();
        let message = format!("Move library files to {}", names.join(", "));
        let _one = crate::project_repo::COMMITTING.lock().await;
        tokio::task::spawn_blocking(move || {
            crate::project_repo::remove_paths(&bare, &checkout, &slugs, &message)
        })
        .await
        .map_err(internal)?
        .map_err(library)?;
    }
    for t in &record.teams {
        let (team, ids) = (t.project_id.clone(), t.artifacts.keys().cloned().collect());
        db(state, move |s| {
            let ids: Vec<String> = ids;
            s.take_artifacts(&team, &ids)
        })
        .await?;
    }
    Ok(())
}

/// Closes `issues` (id and reason) of Project `id`, which live in another
/// Project now. Children close before the issues above them, which Beads
/// keeps open for them: goes round until a pass closes nothing. What is
/// left has a child that did not go along, and is closed all the same.
pub(super) async fn close_all(
    state: &AppState,
    id: &str,
    issues: Vec<(String, String)>,
) -> Result<(), ApiError> {
    let mut left = issues;
    while !left.is_empty() {
        let (n, mut again, mut why) = (left.len(), Vec::new(), None);
        for (issue, reason) in left {
            let closed = state
                .beads
                .close_issue(&state.store, &state.layout.home, id, &issue, &reason)
                .await;
            if let Err(e) = closed {
                again.push((issue, reason));
                why = Some(e);
            }
        }
        if let (true, Some(e)) = (again.len() == n, why) {
            tracing::info!(project = %id, issues = again.len(), error = %e, "closing moved issues whose children stay open here");
            for (issue, reason) in again {
                state
                    .beads
                    .close_moved(&state.store, &state.layout.home, id, &issue, &reason)
                    .await?;
            }
            return Ok(());
        }
        left = again;
    }
    Ok(())
}

/// The teams that were made: a split that stopped early may lack some.
async fn made<'a>(
    state: &AppState,
    record: &'a SplitRecord,
) -> Result<Vec<(Project, &'a TakenTeam)>, ApiError> {
    let mut teams = Vec::new();
    for t in &record.teams {
        let tid = t.project_id.clone();
        let found = db(state, move |s| match s.get_project(&tid) {
            Ok(p) => Ok(Some(p)),
            Err(crate::store::StoreError::NotFound) => Ok(None),
            Err(e) => Err(e),
        })
        .await?;
        if let Some(p) = found {
            not_moved(state, &p.id).await?;
            teams.push((p, t));
        }
    }
    Ok(teams)
}

/// What the teams did since the split, and what is still at work in them.
async fn left_by_undo(
    state: &AppState,
    teams: &[(Project, &TakenTeam)],
) -> Result<UndoSplitPreview, ApiError> {
    let mut left = UndoSplitPreview::default();
    for (p, t) in teams {
        let tid = p.id.clone();
        let tasks = db(state, move |s| s.list_tasks(&tid)).await?;
        left.at_work.extend(
            tasks
                .iter()
                .filter(|t| super::project_move::at_work(t))
                .map(|t| t.title.clone()),
        );
        // A team that has no Beads yet has no work in it either.
        let changed = match issues(state).provider(&p.id).list().await {
            Ok(now) => now
                .iter()
                .filter(|i| i.issue_type != "gate" && t.issues.get(&i.id) != Some(&i.status))
                .count(),
            Err(_) => 0,
        };
        if tasks.len() + changed > 0 {
            left.since.push(TeamWork {
                project_id: p.id.clone(),
                name: p.name.clone(),
                tasks: tasks.len(),
                issues: changed,
            });
        }
    }
    Ok(left)
}

async fn undo(state: &AppState, id: &str, input: &UndoSplit) -> Result<ProjectSplit, ApiError> {
    let split = plan(state, id).await?;
    if split.state == SplitState::Proposed {
        return Err(conflict("not_split", "this split has not been applied"));
    }
    not_moved(state, id).await?;
    let project = get(state, id).await?;
    let record = record(state, id).await?;
    let teams = made(state, &record).await?;
    let left = left_by_undo(state, &teams).await?;
    if !left.at_work.is_empty() {
        return Err(super::project_move::workers_running(&left.at_work));
    }
    if !left.since.is_empty() && !input.discard_work {
        let since: Vec<String> = left
            .since
            .iter()
            .map(|t| {
                format!(
                    "{}: {} tasks, {} issues new or changed",
                    t.name, t.tasks, t.issues
                )
            })
            .collect();
        return Err(conflict(
            "work_since",
            &format!(
                "the teams have work that would stay behind in them, archived ({})",
                since.join("; ")
            ),
        ));
    }

    // The teams stop first, so nothing new starts in them.
    for (p, _) in &teams {
        super::lifecycle::archive(state, &p.id).await?;
        if let Err(e) = super::lifecycle::stop_coordinator(state, &p.id).await {
            tracing::warn!(project = %p.id, error = %e, "the archived team's coordinator did not stop");
        }
    }
    let (home, store, beads) = (&state.layout.home, &state.store, &state.beads);
    let here = issues(state).provider(&project.id).list().await?;
    for t in &record.teams {
        for (issue, status) in t.issues.iter().filter(|(_, s)| *s != "closed") {
            if here.iter().any(|i| i.id == *issue && i.status == "closed") {
                beads
                    .set_issue_status(store, home, &project.id, issue, status)
                    .await?;
            }
        }
    }
    let memories: Vec<&str> = record
        .teams
        .iter()
        .flat_map(|t| t.memories.values().map(String::as_str))
        .collect();
    if !memories.is_empty() {
        let file = tempfile::NamedTempFile::new().map_err(internal)?;
        std::fs::write(file.path(), memories.join("\n") + "\n").map_err(internal)?;
        beads
            .import_jsonl(home, &project.id, file.path(), true)
            .await?;
        crate::beads::memories_changed(store, &project.id);
    }
    if let (Some((bare, checkout)), Some(head)) = (repo(&project), record.repo_head.clone()) {
        let paths: Vec<String> = record.teams.iter().flat_map(library_paths).collect();
        let _one = crate::project_repo::COMMITTING.lock().await;
        tokio::task::spawn_blocking(move || {
            crate::project_repo::restore_paths(
                &bare,
                &checkout,
                &head,
                &paths,
                "Undo the split: put its library files back",
            )
        })
        .await
        .map_err(internal)?
        .map_err(library)?;
    }
    let ids: Vec<String> = record
        .teams
        .iter()
        .flat_map(|t| t.artifacts.keys().cloned())
        .collect();
    let pid = project.id.clone();
    db(state, move |s| s.take_artifacts(&pid, &ids)).await?;

    // Links follow the issues back; one a team made for an issue of its own
    // goes, as its Project stops.
    for (p, t) in &teams {
        repoint(state, &p.id, |at, issue| {
            (at == p.id && t.issues.contains_key(issue)).then(|| project.id.clone())
        })
        .await?;
        let tid = p.id.clone();
        for l in db(state, move |s| s.list_project_links(&tid)).await? {
            crate::cross_links::unlink(&issues(state), store, &LinkKey::from(&l)).await?;
        }
    }
    crate::cross_links::reconcile(&issues(state), store, None).await;
    let ids: Vec<String> = teams.iter().map(|(p, _)| p.id.clone()).collect();
    let pid = project.id.clone();
    db(state, move |s| {
        for id in &ids {
            s.set_project_parent(id, None)?;
        }
        s.reopen_split(&pid)
    })
    .await?;
    let _ = std::fs::remove_file(bundle_path(state, id));
    note(
        state,
        &project.id,
        "The split was undone. This Project has its issues, memories and library files back, and the teams are archived.".into(),
    )
    .await;
    finished(state, id).await
}

/// The plan as it is once the work that asks is over.
async fn finished(state: &AppState, id: &str) -> Result<ProjectSplit, ApiError> {
    let mut split = plan(state, id).await?;
    split.running = false;
    Ok(split)
}

/// Repoints every link of Project `id` whose waiting or blocking issue has
/// a new Project, as `new_home(project, issue)` names it.
pub(super) async fn repoint(
    state: &AppState,
    id: &str,
    new_home: impl Fn(&str, &str) -> Option<String>,
) -> Result<(), ApiError> {
    let pid = id.to_string();
    let links: Vec<ProjectLink> = db(state, move |s| s.list_project_links(&pid)).await?;
    for l in links {
        let waiting = new_home(&l.project_id, &l.issue_id);
        let blocker = new_home(&l.depends_on_project, &l.depends_on_issue);
        if waiting.is_none() && blocker.is_none() {
            continue;
        }
        let to = LinkKey {
            project_id: waiting.unwrap_or_else(|| l.project_id.clone()),
            issue_id: l.issue_id.clone(),
            depends_on_project: blocker.unwrap_or_else(|| l.depends_on_project.clone()),
            depends_on_issue: l.depends_on_issue.clone(),
        };
        crate::cross_links::repoint(&issues(state), &state.store, &l, &to).await?;
    }
    Ok(())
}

/// Tells the coordinator what its Project is now.
async fn tell(state: &AppState, project: &Project, record: &SplitRecord) {
    let teams: Vec<String> = record
        .teams
        .iter()
        .map(|t| {
            format!(
                "{} ({} issues, {} memories, {} library files)",
                t.name,
                t.issues.len(),
                t.memories.len(),
                t.artifacts.len()
            )
        })
        .collect();
    note(
        state,
        &project.id,
        format!(
            "The split was applied. This Project is now the program office of {}. Issues they took are closed here with \"Moved to\" and the team's name; `group` lists the teams, and `handoff` and `send_to_team` reach them.",
            teams.join(", ")
        ),
    )
    .await;
}

pub(super) async fn note(state: &AppState, id: &str, body: String) {
    let Some(engine) = &state.triggers else {
        return;
    };
    let message = quark_triggers::Inbound::note("Quark", body);
    if let Err(e) = engine.receive(&ProjectId::new(id), message).await {
        tracing::warn!(project = %id, error = %e, "the coordinator was not told about the change");
    }
}

pub(super) fn moved_to(team: &str) -> String {
    format!("Moved to {team}")
}

fn library_paths(t: &TakenTeam) -> impl Iterator<Item = String> + '_ {
    t.artifacts.values().map(|slug| format!("library/{slug}"))
}

/// Where the teams' bundle waits while a split is applied.
fn bundle_path(state: &AppState, id: &str) -> PathBuf {
    state
        .layout
        .home
        .join("splits")
        .join(format!("{id}.tar.gz"))
}

pub(super) async fn get(state: &AppState, id: &str) -> Result<Project, ApiError> {
    let id = id.to_string();
    db(state, move |s| s.get_project(&id)).await
}

async fn record(state: &AppState, id: &str) -> Result<SplitRecord, ApiError> {
    let id = id.to_string();
    db(state, move |s| s.split_record(&id))
        .await?
        .ok_or_else(ApiError::not_found)
}

pub(super) async fn not_moved(state: &AppState, id: &str) -> Result<(), ApiError> {
    let pid = id.to_string();
    if db(state, move |s| s.is_moved(&pid)).await? {
        return Err(conflict(
            "moved",
            "the Project has moved to another Quark; move it back first",
        ));
    }
    Ok(())
}

pub(super) fn library(e: crate::project_repo::RepoError) -> ApiError {
    match e {
        crate::project_repo::RepoError::Uncommitted(p) => conflict(
            "uncommitted",
            &format!("{p} has changes in the Project repo's checkout that are not committed; commit or discard them, then try again"),
        ),
        e => internal(e),
    }
}

pub(super) fn conflict(code: &'static str, why: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, code, why)
}

pub(super) fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(e.to_string())
}
