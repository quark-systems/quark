//! Handing work from one Project to another that exists, and merging a
//! Project into another, where both live (quark#614):
//! `GET`, `PUT` and `DELETE /v1/projects/{id}/transfer`, its preview, and
//! `POST /v1/projects/{id}:transfer` and `:untransfer`.
//!
//! The plan is kept with a revision, as a split's is
//! ([`super::project_split`]), and only a person applies it. Applying and
//! undoing are one operation in two directions, [`carry`]: issues, memories
//! and library files arrive in one Project, links between Projects follow
//! them, and the other closes, forgets or removes its copy. So undoing also
//! brings back the work done on them since. What is carried is written to
//! `<home>/transfers/<project>/` first and each step passes over what is
//! done, so one that stopped goes on where it was.
//!
//! A merge takes everything, adds the repos the other Project lacks, and
//! archives the emptied Project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path as FsPath, PathBuf};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use quark_auth::Claims;
use quark_systems::{
    ApplyTransfer, BundleLink, CheckLevel, DecisionState, ErrorBody, Issue, IssueLinkKind,
    PreflightCheck, Project, ProjectLink, ProjectStatus, ProjectTransfer, SaveProjectTransfer,
    SplitItemKind, SplitState, SplitTarget, TransferPreview, TransferSpec, UndoTransferPreview,
};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::beads::issues;
use super::project_split::{
    close_all, conflict, get, internal, library, moved_to, not_moved, note, repo, repoint, Working,
};
use super::{db, ApiError, AppState};
use crate::beads::BeadsError;
use crate::project_export::{self, target_dir_name, Sources};
use crate::store::project_transfers::{TakenArtifact, TakenMemory, TransferRecord};
use crate::store::ArtifactFilter;
use crate::store::StoreError;

/// How long a Project may take to have its Beads database or first repo.
const WAIT: Duration = Duration::from_secs(120);

#[derive(OpenApi)]
#[openapi(
    paths(
        get_transfer,
        save_transfer,
        discard_transfer,
        preview_transfer,
        apply_transfer,
        preview_undo,
        undo_transfer
    ),
    components(schemas(
        ProjectTransfer,
        TransferSpec,
        SaveProjectTransfer,
        ApplyTransfer,
        TransferPreview,
        UndoTransferPreview
    ))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/v1/projects/{id}/transfer",
            axum::routing::get(get_transfer)
                .put(save_transfer)
                .delete(discard_transfer),
        )
        .route(
            "/v1/projects/{id}/transfer/preview",
            axum::routing::get(preview_transfer),
        )
        .route(
            "/v1/projects/{id}/transfer/undo",
            axum::routing::get(preview_undo),
        )
}

/// The plan to hand work from the Project to another, or the last one
/// applied.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/transfer",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectTransfer),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn get_transfer(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectTransfer>, ApiError> {
    plan(&state, &id).await.map(Json)
}

/// Write the plan to hand work from the Project to another, or to merge it
/// into one, or change it.
///
/// `revision` is the plan this changes, 0 for a first one. The plan is
/// checked against both Projects before it is saved. One written over an
/// applied transfer gives up undoing that one.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/transfer",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = SaveProjectTransfer,
    responses(
        (status = 200, body = ProjectTransfer),
        (status = 400, body = ErrorBody, description = "It names something the Project does not have, or one of the Projects cannot take part"),
        (status = 403, body = ErrorBody, description = "The other Project is someone else's"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The plan changed since `revision`, or is being applied")
    )
)]
pub async fn save_transfer(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<SaveProjectTransfer>,
) -> Result<Json<ProjectTransfer>, ApiError> {
    let by = super::owners::caller_as_owner(claims.as_deref()).map_or("you".into(), |o| o.name);
    let project = get(&state, &id).await?;
    work_out(&state, &project, &input.spec).await?;
    super::routes::owner_or_admin(&state, claims.as_deref(), &input.spec.to).await?;
    db(&state, move |s| {
        s.save_project_transfer(&id, input.revision, &input.spec, &by)
    })
    .await
    .map(Json)
}

/// Discard the plan, or forget how to undo an applied one. One being
/// applied stays.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/transfer",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 204), (status = 404, body = ErrorBody))
)]
pub async fn discard_transfer(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if db(&state, move |s| s.discard_project_transfer(&id)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// What the plan would do now: what goes and what stays (`items`), the
/// dependencies that become links between the Projects (`links`), the links
/// that become ordinary dependencies (`joined`), and what stands in the way
/// or changes on the way (`checks`).
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/transfer/preview",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = TransferPreview),
        (status = 400, body = ErrorBody, description = "The plan no longer fits the Projects"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan")
    )
)]
pub async fn preview_transfer(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TransferPreview>, ApiError> {
    let plan = plan(&state, &id).await?;
    let project = get(&state, &id).await?;
    let out = work_out(&state, &project, &plan.spec).await?;
    Ok(Json(out.preview))
}

/// Apply the plan: hand the work over, or merge the Project.
///
/// Issues are closed here as moved, never deleted, and open there with
/// their history; memories and library files leave; answered decisions are
/// copied. A merge also archives this Project. One that stopped part way
/// stays `applying`; apply it again to finish.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:transfer",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = ApplyTransfer,
    responses(
        (status = 200, body = ProjectTransfer),
        (status = 400, body = ErrorBody, description = "The plan no longer fits the Projects"),
        (status = 403, body = ErrorBody, description = "One of the Projects is someone else's"),
        (status = 404, body = ErrorBody, description = "No Project, or no plan"),
        (status = 409, body = ErrorBody, description = "The plan changed since `revision` or is applied, `transfer_blocked`, `undo_stopped`, `moved` or `split_running`")
    )
)]
pub async fn apply_transfer(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
    Json(input): Json<ApplyTransfer>,
) -> Result<Json<ProjectTransfer>, ApiError> {
    let to = plan(&state, &id).await?.spec.to;
    super::routes::owner_or_admin(&state, claims.as_deref(), &to).await?;
    // On its own task, so it finishes when the caller goes away.
    tokio::spawn(async move {
        let _both = (Working::on(&id)?, Working::on(&to)?);
        apply(&state, &id, input.revision).await
    })
    .await
    .map_err(internal)?
    .map(Json)
}

/// What undoing the transfer finds: what must finish first, and what has
/// changed since and comes back as it is now.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/transfer/undo",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = UndoTransferPreview),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`not_transferred`, or a Project `moved`")
    )
)]
pub async fn preview_undo(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<UndoTransferPreview>, ApiError> {
    let (_, to, record) = applied(&state, &id).await?;
    let left = left_by_undo(&state, &id, &to, &record).await?;
    Ok(Json(left))
}

/// Undo an applied transfer, or one that stopped part way.
///
/// What was handed over comes back as it is now, with the work done on it
/// since. Refused while a worker is on one of its issues. A merged Project
/// is unarchived; the repos it brought stay with the other Project too. The
/// plan stays, open to changes.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:untransfer",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectTransfer),
        (status = 403, body = ErrorBody, description = "One of the Projects is someone else's"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`not_transferred`, `undo_blocked`, `moved` or `split_running`")
    )
)]
pub async fn undo_transfer(
    State(state): State<AppState>,
    claims: Option<Extension<Claims>>,
    Path(id): Path<String>,
) -> Result<Json<ProjectTransfer>, ApiError> {
    let to = plan(&state, &id).await?.spec.to;
    super::routes::owner_or_admin(&state, claims.as_deref(), &to).await?;
    tokio::spawn(async move {
        let _both = (Working::on(&id)?, Working::on(&to)?);
        undo(&state, &id).await
    })
    .await
    .map_err(internal)?
    .map(Json)
}

async fn plan(state: &AppState, id: &str) -> Result<ProjectTransfer, ApiError> {
    let pid = id.to_string();
    let mut t = db(state, move |s| {
        s.get_project(&pid)?;
        s.project_transfer(&pid)
    })
    .await?
    .ok_or_else(ApiError::not_found)?;
    t.running = t.state != SplitState::Proposed && Working::has(id);
    Ok(t)
}

/// The plan as it is once the work that asks is over.
async fn finished(state: &AppState, id: &str) -> Result<ProjectTransfer, ApiError> {
    let mut t = plan(state, id).await?;
    t.running = false;
    Ok(t)
}

/// What [`carry`] takes from one Project to another, as it was when it was
/// written down.
#[derive(Default, Serialize, Deserialize)]
struct Load {
    /// The commit of the Project repo library files come from.
    head: Option<String>,
    /// The issues as Beads exports them, without the dependencies that end
    /// outside them.
    issues: String,
    /// Each issue's status, by id.
    statuses: BTreeMap<String, String>,
    /// Issues the Project they go to has a closed copy of, from an earlier
    /// split or transfer, with when each was last updated there.
    had: BTreeMap<String, String>,
    /// Dependencies cut by the move, between issues still open.
    links: Vec<BundleLink>,
    memories: Vec<TakenMemory>,
    /// Keys of memories the Project they come from keeps as well.
    keep: BTreeSet<String>,
    artifacts: Vec<TakenArtifact>,
}

/// A plan worked out against both Projects as they are now.
struct WorkedOut {
    to: Project,
    preview: TransferPreview,
    load: Load,
    repos: Vec<(String, String)>,
    /// Open memory proposals, which only a merge takes.
    proposals: Vec<String>,
}

fn sources(state: &AppState) -> Sources<'_> {
    Sources {
        store: &state.store,
        beads: &state.beads,
        home: &state.layout.home,
    }
}

fn check(level: CheckLevel, code: &str, message: String) -> PreflightCheck {
    PreflightCheck {
        level,
        code: code.into(),
        target: None,
        message,
    }
}

/// `n` of `what`, in words.
fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Works out what `spec` takes from `from`, changing nothing. Refuses a
/// plan these Projects cannot carry out at all; what stands in its way for
/// now is a blocking check.
async fn work_out(
    state: &AppState,
    from: &Project,
    spec: &TransferSpec,
) -> Result<WorkedOut, ApiError> {
    let to = both(state, from, spec).await?;
    let (mut preview, mut load) = gather(state, from, &to, target(&to, spec)).await?;
    let checks = &mut preview.manifest.checks;
    let block = |code: &str, why: String| check(CheckLevel::Block, code, why);
    let warn = |code: &str, why: String| check(CheckLevel::Warn, code, why);

    // Beads keeps an issue's id, so two issues cannot share one.
    let there = issue_list(state, &to.id).await?;
    let here = issue_list(state, &from.id).await?;
    for i in here.iter().filter(|i| load.statuses.contains_key(&i.id)) {
        let Some(copy) = there.iter().find(|t| t.id == i.id) else {
            continue;
        };
        if copy.created_at != i.created_at {
            checks.push(block(
                "issue_id_taken",
                format!("{} has another issue called {}", to.name, i.id),
            ));
        } else if copy.status != "closed" {
            checks.push(block(
                "issue_id_taken",
                format!(
                    "{} is open in {} too; close one of them first",
                    i.id, to.name
                ),
            ));
        }
    }

    for m in load.memories.iter().filter(|m| !m.had && m.key != m.to_key) {
        checks.push(warn(
            "memory_renamed",
            format!(
                "{} has another memory called {}, so this one arrives as {}",
                to.name, m.key, m.to_key
            ),
        ));
    }
    for a in load.artifacts.iter().filter(|a| a.slug != a.to_slug) {
        checks.push(warn(
            "file_renamed",
            format!(
                "{} has another library file called {}, so this one arrives as {}, without its earlier versions",
                to.name, a.slug, a.to_slug
            ),
        ));
    }

    let (pid, merge) = (from.id.clone(), spec.merge);
    let (tasks, decisions, proposals, rules, teams) = db(state, move |s| {
        let teams: Vec<String> = s
            .list_projects()?
            .into_iter()
            .filter(|p| p.parent_id.as_deref() == Some(&pid) && p.archived_at.is_none())
            .map(|p| p.name)
            .collect();
        Ok((
            s.list_tasks(&pid)?,
            s.list_project_decisions(Some(&pid), None)?,
            s.list_memory_proposals(&pid, None)?,
            s.list_rules(Some(&pid), false)?.len(),
            teams,
        ))
    })
    .await?;
    let open: Vec<String> = decisions
        .iter()
        .filter(|d| d.state != DecisionState::Answered && (merge || spec.decisions.contains(&d.id)))
        .map(|d| format!("“{}”", d.question))
        .collect();
    if !open.is_empty() {
        checks.push(block(
            "decision_open",
            format!("answer first: {}", open.join(", ")),
        ));
    }
    let mut repos = Vec::new();
    let mut proposal_ids = Vec::new();
    if merge {
        if !teams.is_empty() {
            checks.push(block(
                "has_teams",
                format!(
                    "{} is the program office of {}; merge those or take them out first",
                    from.name,
                    teams.join(", ")
                ),
            ));
        }
        let busy: Vec<&str> = tasks
            .iter()
            .filter(|t| super::project_move::at_work(t))
            .map(|t| t.title.as_str())
            .collect();
        if !busy.is_empty() {
            checks.push(block(
                "workers_running",
                format!(
                    "{} at work ({}); let them finish or cancel them",
                    count(busy.len(), "worker"),
                    busy.join(", ")
                ),
            ));
        }
        repos = new_repos(from, &to);
        if !repos.is_empty() {
            let names: Vec<&str> = repos.iter().map(|(n, _)| n.as_str()).collect();
            checks.push(warn(
                "repos_added",
                format!("{} gets the repos {}", to.name, names.join(", ")),
            ));
        }
        checks.push(warn(
            "settings_stay",
            format!(
                "instructions, dispatch rules and settings{} stay in {}, archived; {} keeps its own",
                if rules > 0 {
                    format!(", with {},", count(rules, "standing rule"))
                } else {
                    String::new()
                },
                from.name,
                to.name
            ),
        ));
        proposal_ids = proposals
            .into_iter()
            .filter(|p| p.state.is_open())
            .map(|p| p.id)
            .collect();
    }

    load.had = copies(&there, &load.statuses);
    let joined = {
        let pid = from.id.clone();
        db(state, move |s| s.list_project_links(&pid)).await?
    }
    .into_iter()
    .filter(|l| l.resolved_at.is_none())
    .filter(|l| {
        (l.depends_on_project == to.id && load.statuses.contains_key(&l.issue_id))
            || (l.project_id == to.id && load.statuses.contains_key(&l.depends_on_issue))
    })
    .collect();
    Ok(WorkedOut {
        to,
        preview: TransferPreview {
            plan: preview,
            joined,
        },
        load,
        repos,
        proposals: proposal_ids,
    })
}

/// Checks that both Projects can take part, and returns the one that takes
/// the work.
async fn both(state: &AppState, from: &Project, spec: &TransferSpec) -> Result<Project, ApiError> {
    let refuse = |why: &str| Err(ApiError::invalid(why));
    let lists = [
        &spec.issues,
        &spec.labels,
        &spec.memories,
        &spec.decisions,
        &spec.artifacts,
    ];
    let empty = lists.iter().all(|l| l.is_empty());
    if spec.to == from.id {
        return refuse("choose another Project to take the work");
    }
    if spec.merge && !empty {
        return refuse("a merge takes everything; leave out what to take");
    }
    if !spec.merge && empty {
        return refuse("choose something to hand over");
    }
    let to = match get(state, &spec.to).await {
        Err(e) if e.code() == "not_found" => return refuse("there is no Project to take the work"),
        r => r?,
    };
    for p in [from, &to] {
        if p.archived_at.is_some() {
            return refuse(&format!("{} is archived", p.name));
        }
        if p.status != ProjectStatus::Ready {
            return refuse(&format!("{} is not set up yet", p.name));
        }
        let (id, name) = (p.id.clone(), p.name.clone());
        let (builtin, splitting) = db(state, move |s| {
            let splitting = s
                .project_split(&id)?
                .is_some_and(|x| x.state == SplitState::Applying);
            Ok((s.issue_tracking(&id)?.is_builtin(), splitting))
        })
        .await?;
        if !builtin {
            return refuse(&format!(
                "the issues of {name} live in another tracker, so it cannot take part yet"
            ));
        }
        if splitting {
            return refuse(&format!("the split of {name} is not finished"));
        }
    }
    Ok(to)
}

fn target(to: &Project, spec: &TransferSpec) -> SplitTarget {
    SplitTarget {
        name: to.name.clone(),
        issues: spec.issues.clone(),
        labels: spec.labels.clone(),
        memories: spec.memories.clone(),
        decisions: spec.decisions.clone(),
        artifacts: spec.artifacts.clone(),
        rest: spec.merge,
        ..Default::default()
    }
}

/// Repos of `from` that `to` lacks, under names free there.
fn new_repos(from: &Project, to: &Project) -> Vec<(String, String)> {
    let mut taken: Vec<String> = to.repos.iter().filter_map(|r| r.name.clone()).collect();
    let mut out = Vec::new();
    for r in &from.repos {
        if to.repos.iter().any(|t| t.url == r.url) {
            continue;
        }
        let name = r.name.clone().unwrap_or_else(|| "repo".into());
        let name = free(&name, &target_dir_name(&from.name), 64, |n| {
            taken.iter().any(|t| t == n)
        });
        taken.push(name.clone());
        out.push((name, r.url.clone()));
    }
    out
}

/// `name`, or a name like it that is not `taken`.
fn free(name: &str, from: &str, most: usize, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let fit = |suffix: &str| {
        let keep: String = name
            .chars()
            .take(most.saturating_sub(suffix.len()))
            .collect();
        format!("{}{suffix}", keep.trim_end_matches('-'))
    };
    let from: String = from.chars().take(24).collect();
    let first = fit(&format!("-from-{}", from.trim_end_matches('-')));
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| fit(&format!("-{n}")))
        .find(|n| !taken(n))
        .expect("some number is free")
}

/// The Project's issues; none while it has no Beads database.
async fn issue_list(state: &AppState, id: &str) -> Result<Vec<Issue>, ApiError> {
    match state.beads.issues(&state.layout.home, id).await {
        Ok(l) => Ok(l),
        Err(BeadsError::Missing) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Which of `taken` are in `list`, with when each was last updated.
fn copies(list: &[Issue], taken: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    list.iter()
        .filter(|i| taken.contains_key(&i.id))
        .map(|i| (i.id.clone(), i.updated_at.clone()))
        .collect()
}

/// Reads what `target` takes from `from`, with names free in `to`.
async fn gather(
    state: &AppState,
    from: &Project,
    to: &Project,
    target: SplitTarget,
) -> Result<(quark_systems::SplitPreview, Load), ApiError> {
    let root = tempfile::tempdir().map_err(internal)?;
    let preview =
        project_export::export_transfer(&sources(state), from, target, root.path()).await?;
    let dir = &preview.manifest.targets[0].dir;
    let read = |file: &str| {
        let path = root.path().join(project_export::TARGETS_DIR).join(dir);
        std::fs::read_to_string(path.join(file)).map_err(internal)
    };
    let mut load = Load {
        issues: read("issues.jsonl")?,
        ..Default::default()
    };
    for line in load.issues.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(internal)?;
        let field = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        load.statuses.insert(field("id"), field("status"));
    }
    let open: BTreeSet<&str> = preview
        .items
        .iter()
        .filter(|i| i.kind == SplitItemKind::Issue && !i.closed)
        .map(|i| i.id.as_str())
        .collect();
    load.links = preview
        .manifest
        .links
        .iter()
        .filter(|l| open.contains(l.issue.as_str()) && open.contains(l.depends_on.as_str()))
        .cloned()
        .collect();

    let slug = target_dir_name(&from.name);
    let known: BTreeMap<String, String> = match state
        .beads
        .memories(&state.store, &state.layout.home, &to.id)
        .await
    {
        Ok(m) => m.into_iter().map(|m| (m.key, m.value)).collect(),
        Err(BeadsError::Missing) => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    for line in read("memories.jsonl")?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let v: serde_json::Value = serde_json::from_str(line).map_err(internal)?;
        let key = v["key"].as_str().unwrap_or_default().to_string();
        let had = known.get(&key).map(String::as_str) == v["value"].as_str();
        let to_key = if had {
            key.clone()
        } else {
            free(&key, &slug, 200, |k| {
                known.contains_key(k) || load.memories.iter().any(|m| m.to_key == k)
            })
        };
        load.memories.push(TakenMemory {
            key,
            to_key,
            had,
            line: line.to_string(),
        });
    }

    let there = library_of(to)?;
    if let Some((bare, _)) = repo(from) {
        load.head = crate::project_repo::git(Some(&bare), &["rev-parse", "main"]).ok();
    }
    let mine = library_of(from)?;
    for i in &preview.items {
        if i.kind != SplitItemKind::Artifact || i.target.is_none() {
            continue;
        }
        let Some((id, from_slug)) = mine.iter().find(|(id, _)| *id == i.id) else {
            continue;
        };
        let to_slug = free(from_slug, &slug, crate::artifacts::MAX_SLUG, |s| {
            there.iter().any(|(other, t)| t == s && other != id)
                || load.artifacts.iter().any(|a| a.to_slug == s)
        });
        load.artifacts.push(TakenArtifact {
            id: id.clone(),
            slug: from_slug.clone(),
            to_slug,
        });
    }
    Ok((preview, load))
}

/// The library artifacts of `p`, id and slug.
fn library_of(p: &Project) -> Result<Vec<(String, String)>, ApiError> {
    match repo(p) {
        Some((bare, _)) => Ok(project_export::artifacts_of(&bare, &p.id)?),
        None => Ok(Vec::new()),
    }
}

/// Takes `load` from `from` to `to`: everything arrives before anything
/// leaves, and each step passes over what is done.
async fn carry(
    state: &AppState,
    from: &Project,
    to: &Project,
    load: &Load,
    reason: &str,
) -> Result<(), ApiError> {
    let (home, store, beads) = (&state.layout.home, &state.store, &state.beads);
    let tracked = !(load.statuses.is_empty() && load.memories.is_empty());
    if tracked {
        super::project_import::beads_ready(state, &to.id, Instant::now() + WAIT)
            .await
            .map_err(|why| conflict("beads", &format!("{}: {why}", to.name)))?;
        arrive(state, to, load).await?;
    }
    if !load.artifacts.is_empty() {
        bring_files(state, from, to, load, reason).await?;
    }
    if !load.statuses.is_empty() {
        relink(state, from, to, load).await?;
        crate::cross_links::reconcile(&issues(state), store, None).await;
        let open = issue_list(state, &from.id)
            .await?
            .into_iter()
            .filter(|i| i.status != "closed" && load.statuses.contains_key(&i.id))
            .map(|i| (i.id, reason.to_string()))
            .collect();
        close_all(state, &from.id, open).await?;
    }
    for m in load.memories.iter().filter(|m| !load.keep.contains(&m.key)) {
        match beads.forget(store, home, &from.id, &m.key).await {
            Ok(()) | Err(BeadsError::NotFound(_) | BeadsError::Missing) => {}
            Err(e) => return Err(e.into()),
        }
    }
    if let (Some((bare, checkout)), false) = (repo(from), load.artifacts.is_empty()) {
        let paths: Vec<String> = load
            .artifacts
            .iter()
            .map(|a| format!("library/{}", a.slug))
            .collect();
        let message = format!("Library files: {}", lower(reason));
        let _one = crate::project_repo::COMMITTING.lock().await;
        tokio::task::spawn_blocking(move || {
            crate::project_repo::remove_paths(&bare, &checkout, &paths, &message)
        })
        .await
        .map_err(internal)?
        .map_err(library)?;
    }
    Ok(())
}

fn lower(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| {
        f.to_lowercase().collect::<String>() + c.as_str()
    })
}

/// Adds the load's issues and memories to `to`. An issue already there is
/// left as it is, unless it is the closed copy an earlier split or transfer
/// left.
async fn arrive(state: &AppState, to: &Project, load: &Load) -> Result<(), ApiError> {
    let (home, store, beads) = (&state.layout.home, &state.store, &state.beads);
    let import = |text: String| async move {
        let file = tempfile::NamedTempFile::new().map_err(internal)?;
        std::fs::write(file.path(), text).map_err(internal)?;
        beads
            .import_jsonl(home, &to.id, file.path(), true)
            .await
            .map_err(ApiError::from)
    };
    let there = copies(&issue_list(state, &to.id).await?, &load.statuses);
    let (mut text, mut new) = (String::new(), Vec::new());
    for line in load.issues.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(internal)?;
        let id = v["id"].as_str().unwrap_or_default().to_string();
        if there.contains_key(&id) && there.get(&id) != load.had.get(&id) {
            continue;
        }
        text.push_str(line);
        text.push('\n');
        new.push(id);
    }
    if !new.is_empty() {
        import(text).await?;
        // An import over a closed copy may leave it closed.
        let now = issue_list(state, &to.id).await?;
        let mut close = Vec::new();
        for i in now.iter().filter(|i| new.contains(&i.id)) {
            match load.statuses.get(&i.id) {
                Some(want) if *want == i.status => {}
                Some(want) if want == "closed" => close.push((i.id.clone(), "Done".to_string())),
                Some(want) => {
                    beads
                        .set_issue_status(store, home, &to.id, &i.id, want)
                        .await?
                }
                None => {}
            }
        }
        close_all(state, &to.id, close).await?;
    }
    let mut text = String::new();
    for m in load.memories.iter().filter(|m| !m.had) {
        let mut v: serde_json::Value = serde_json::from_str(&m.line).map_err(internal)?;
        v["key"] = m.to_key.clone().into();
        text.push_str(&v.to_string());
        text.push('\n');
    }
    if !text.is_empty() {
        import(text).await?;
        crate::beads::memories_changed(store, &to.id);
    }
    Ok(())
}

/// Brings the load's library files into `to`'s Project repo and index.
async fn bring_files(
    state: &AppState,
    from: &Project,
    to: &Project,
    load: &Load,
    reason: &str,
) -> Result<(), ApiError> {
    let (Some((source, _)), Some((bare, checkout)), Some(head)) =
        (repo(from), repo(to), load.head.clone())
    else {
        return Err(conflict(
            "no_library",
            &format!("{} has no Project repo to keep library files in", to.name),
        ));
    };
    let folders: Vec<(String, String)> = load
        .artifacts
        .iter()
        .map(|a| (a.slug.clone(), a.to_slug.clone()))
        .collect();
    let message = format!("Library files: {}, from {}", lower(reason), from.name);
    {
        let _one = crate::project_repo::COMMITTING.lock().await;
        tokio::task::spawn_blocking(move || {
            project_export::copy_lfs(&source, &bare.join("lfs").join("objects"))?;
            crate::project_repo::graft_library(&bare, &checkout, &source, &head, &folders, &message)
                .map_err(library)
        })
        .await
        .map_err(internal)??;
    }
    let (id, files) = (
        to.id.clone(),
        load.artifacts
            .iter()
            .map(|a| (a.id.clone(), a.to_slug.clone()))
            .collect::<Vec<_>>(),
    );
    db(state, move |s| s.rehome_artifacts(&id, &files)).await?;
    super::project_import::reindex_library(state, to).await;
    Ok(())
}

/// Dependencies the move cuts become links between the two Projects, links
/// that now start and end in `to` become ordinary dependencies, and links
/// with any other Project follow their issue.
async fn relink(
    state: &AppState,
    from: &Project,
    to: &Project,
    load: &Load,
) -> Result<(), ApiError> {
    for l in &load.links {
        // An empty target is the Project the work comes from.
        let (waiting, on) = if l.target.is_empty() {
            (from.id.clone(), to.id.clone())
        } else {
            (to.id.clone(), from.id.clone())
        };
        let l = l.clone();
        db(state, move |s| {
            s.add_project_link(&waiting, &l.issue, &on, &l.depends_on, &l.kind)
        })
        .await?;
    }
    let new_home = |p: &str, issue: &str| {
        if p == from.id && load.statuses.contains_key(issue) {
            to.id.clone()
        } else {
            p.to_string()
        }
    };
    let pid = from.id.clone();
    let links: Vec<ProjectLink> = db(state, move |s| s.list_project_links(&pid)).await?;
    let there = issue_list(state, &to.id).await?;
    for l in &links {
        let inside = new_home(&l.project_id, &l.issue_id) == to.id
            && new_home(&l.depends_on_project, &l.depends_on_issue) == to.id;
        if !inside || l.resolved_at.is_some() {
            continue;
        }
        let has = there
            .iter()
            .any(|i| i.id == l.issue_id && i.blocked_by.contains(&l.depends_on_issue));
        if has {
            continue;
        }
        let kind = match l.kind.as_str() {
            "blocks" => IssueLinkKind::BlockedBy,
            "parent-child" => IssueLinkKind::Parent,
            _ => IssueLinkKind::Related,
        };
        let linked = state
            .beads
            .link(
                &state.store,
                &state.layout.home,
                &to.id,
                &l.issue_id,
                kind,
                &l.depends_on_issue,
            )
            .await;
        match linked {
            Ok(()) => {}
            // Only a wait must not be lost; the rest may be there already.
            Err(e) if kind != IssueLinkKind::BlockedBy => {
                tracing::info!(project = %to.id, issue = %l.issue_id, error = %e, "issue link not added");
            }
            Err(e) => return Err(e.into()),
        }
    }
    repoint(state, &from.id, |p, issue| {
        let home = new_home(p, issue);
        (home != p).then_some(home)
    })
    .await
}

async fn apply(state: &AppState, id: &str, revision: i64) -> Result<ProjectTransfer, ApiError> {
    let t = plan(state, id).await?;
    if t.revision != revision {
        return Err(conflict(
            "conflict",
            "the transfer plan changed since you read it; read it again",
        ));
    }
    if t.state == SplitState::Applied {
        return Err(conflict(
            "already_transferred",
            "this transfer is applied already",
        ));
    }
    not_moved(state, id).await?;
    not_moved(state, &t.spec.to).await?;
    if kept(state, id, UNDO).exists() {
        return Err(conflict(
            "undo_stopped",
            "undoing this transfer stopped part way; undo it again to finish",
        ));
    }
    let from = get(state, id).await?;
    if t.state == SplitState::Proposed {
        start(state, &from, &t).await?;
    }
    let mut record = record(state, id).await?;
    let load = read_load(&kept(state, id, APPLY))?;
    let mut to = get(state, &record.to).await?;
    for (name, url) in &record.repos {
        if to.repos.iter().any(|r| r.url == *url) {
            continue;
        }
        let add = quark_systems::RepoSource {
            name: Some(name.clone()),
            url: url.clone(),
        };
        let Json(_) =
            super::project_repos::add(State(state.clone()), Path(to.id.clone()), Json(add)).await?;
        to = super::project_import::ready(state, &to.id, Instant::now() + WAIT)
            .await
            .map_err(|why| conflict("not_ready", &format!("{}: {why}", to.name)))?;
    }
    carry(state, &from, &to, &load, &moved_to(&record.to_name)).await?;
    {
        let (pid, to, copies, proposals) = (
            from.id.clone(),
            to.id.clone(),
            record.decisions.clone(),
            record.proposals.clone(),
        );
        db(state, move |s| {
            for d in s.list_project_decisions(Some(&pid), None)? {
                if let Some(copy) = copies.get(&d.id) {
                    s.copy_decision(&to, copy, &d)?;
                }
            }
            s.rehome_proposals(&to, &proposals)
        })
        .await?;
    }
    if record.merge {
        super::lifecycle::archive(state, &from.id).await?;
        if let Err(e) = super::lifecycle::stop_coordinator(state, &from.id).await {
            tracing::warn!(project = %from.id, error = %e, "the merged Project's coordinator did not stop");
        }
    }
    record.arrived = copies(&issue_list(state, &to.id).await?, &record.issues);
    let (pid, r) = (from.id.clone(), record.clone());
    db(state, move |s| s.finish_transfer(&pid, &r)).await?;
    let _ = std::fs::remove_dir_all(dir(state, id));

    let what = format!(
        "{}, {}, {} and {}",
        count(record.issues.len(), "issue"),
        match record.memories.len() {
            1 => "1 memory".to_string(),
            n => format!("{n} memories"),
        },
        count(record.artifacts.len(), "library file"),
        count(record.decisions.len(), "decision"),
    );
    let done = if record.merge {
        format!("{} was merged into this Project: {what}", from.name)
    } else {
        note(
            state,
            &from.id,
            format!(
                "{what} went from this Project to {}. The issues are closed here with \"Moved to\" and its name.",
                to.name
            ),
        )
        .await;
        format!("{} handed this Project {what}", from.name)
    };
    note(
        state,
        &to.id,
        format!("{done}. The issues keep their ids; look over the open ones and go on with them."),
    )
    .await;
    finished(state, id).await
}

/// Writes down what the transfer takes, from the Projects as they are now,
/// and marks it as being applied.
async fn start(state: &AppState, from: &Project, t: &ProjectTransfer) -> Result<(), ApiError> {
    let out = work_out(state, from, &t.spec).await?;
    let blocks: Vec<&str> = out
        .preview
        .plan
        .manifest
        .checks
        .iter()
        .filter(|c| c.level == CheckLevel::Block)
        .map(|c| c.message.as_str())
        .collect();
    if !blocks.is_empty() {
        return Err(conflict("transfer_blocked", &blocks.join("; ")));
    }
    let decisions = out
        .preview
        .plan
        .items
        .iter()
        .filter(|i| i.kind == SplitItemKind::Decision && i.target.is_some())
        .map(|i| {
            let copy = format!("dec_{}", uuid::Uuid::now_v7().simple());
            (i.id.clone(), copy)
        })
        .collect();
    let record = TransferRecord {
        to: out.to.id.clone(),
        to_name: out.to.name.clone(),
        merge: t.spec.merge,
        repo_head: out.load.head.clone(),
        issues: out.load.statuses.clone(),
        had: out.load.had.clone(),
        arrived: BTreeMap::new(),
        memories: out.load.memories.clone(),
        artifacts: out.load.artifacts.clone(),
        decisions,
        proposals: out.proposals,
        repos: out.repos,
    };
    write_load(&kept(state, &from.id, APPLY), &out.load)?;
    let (pid, revision) = (from.id.clone(), t.revision);
    db(state, move |s| s.start_transfer(&pid, revision, &record)).await
}

/// An applied or stopped transfer: both Projects and what it took.
async fn applied(
    state: &AppState,
    id: &str,
) -> Result<(Project, Project, TransferRecord), ApiError> {
    if plan(state, id).await?.state == SplitState::Proposed {
        return Err(conflict(
            "not_transferred",
            "this transfer has not been applied",
        ));
    }
    let record = record(state, id).await?;
    not_moved(state, id).await?;
    let to = match get(state, &record.to).await {
        Err(e) if e.code() == "not_found" => {
            return Err(conflict(
                "gone",
                &format!(
                    "{} was deleted, and what it was given with it",
                    record.to_name
                ),
            ))
        }
        r => r?,
    };
    not_moved(state, &to.id).await?;
    Ok((get(state, id).await?, to, record))
}

/// What stops undoing `record`, the transfer from Project `home`, and what
/// has changed since in `to`.
async fn left_by_undo(
    state: &AppState,
    home: &str,
    to: &Project,
    record: &TransferRecord,
) -> Result<UndoTransferPreview, ApiError> {
    let mut left = UndoTransferPreview {
        repos_stay: record.repos.iter().map(|(n, _)| n.clone()).collect(),
        ..Default::default()
    };
    let (tid, taken, home) = (to.id.clone(), record.clone(), home.to_string());
    // How much of what it took is among what a later one took.
    let went = move |issue: &dyn Fn(&str) -> bool,
                     memory: &dyn Fn(&str) -> bool,
                     file: &dyn Fn(&str) -> bool| {
        [
            taken.issues.keys().filter(|i| issue(i)).count(),
            taken
                .memories
                .iter()
                .filter(|m| !m.had && memory(&m.to_key))
                .count(),
            taken.artifacts.iter().filter(|a| file(&a.id)).count(),
        ]
    };
    let taken = record.issues.clone();
    let files: BTreeSet<String> = record.artifacts.iter().map(|a| a.id.clone()).collect();
    left.blocked = db(state, move |s| {
        let mut why: Vec<String> = s
            .open_task_issues(&tid)?
            .into_iter()
            .filter(|l| taken.contains_key(&l.issue_id))
            .map(|l| match l.pull_request_url {
                Some(url) => format!("{} has a pull request open ({url})", l.issue_id),
                None => format!("{} has a worker on it", l.issue_id),
            })
            .collect();
        // Handed on since: that has to come back first. A split or transfer
        // from before this one is why the issue could come back.
        let at = s.project_transfer(&home)?.map(|t| t.updated_at);
        let later = |t: Option<String>| t > at;
        let split = later(s.project_split(&tid)?.map(|x| x.updated_at))
            .then(|| s.split_record(&tid))
            .transpose()?
            .flatten();
        let transfer = later(s.project_transfer(&tid)?.map(|x| x.updated_at))
            .then(|| s.transfer_record(&tid))
            .transpose()?
            .flatten();
        let mut on: Vec<(String, [usize; 3])> = Vec::new();
        for t in split.into_iter().flat_map(|r| r.teams) {
            let n = went(
                &|i| t.issues.contains_key(i),
                &|k| t.memories.contains_key(k),
                &|a| t.artifacts.contains_key(a),
            );
            on.push((t.name, n));
        }
        if let Some(r) = transfer {
            let n = went(
                &|i| r.issues.contains_key(i),
                &|k| r.memories.iter().any(|m| m.key == k),
                &|a| r.artifacts.iter().any(|x| x.id == a),
            );
            on.push((r.to_name, n));
        }
        // A later plan forgets who took a file, but the file is still there.
        if on.iter().all(|(_, [_, _, n])| *n == 0) {
            for archived in [false, true] {
                let filter = ArtifactFilter {
                    archived,
                    ..Default::default()
                };
                for x in s.list_all_artifacts(&filter)? {
                    if files.contains(&x.id) && x.project_id != tid && x.project_id != home {
                        on.push((s.get_project(&x.project_id)?.name, [0, 0, 1]));
                    }
                }
            }
        }
        for (name, [issues, memories, files]) in on {
            let what: Vec<String> = [
                (issues, "issue"),
                (memories, "memory"),
                (files, "library file"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| match (n, what) {
                (1, _) | (_, "issue" | "library file") => count(n, what),
                _ => format!("{n} memories"),
            })
            .collect();
            if !what.is_empty() {
                why.push(format!(
                    "{} went on to {name}; undo that first",
                    what.join(", ")
                ));
            }
        }
        Ok(why)
    })
    .await?;
    if !record.arrived.is_empty() {
        left.changed = issue_list(state, &to.id)
            .await?
            .into_iter()
            .filter(|i| {
                record
                    .arrived
                    .get(&i.id)
                    .is_some_and(|at| *at != i.updated_at)
            })
            .map(|i| format!("{} {}", i.id, i.title))
            .collect();
    }
    Ok(left)
}

async fn undo(state: &AppState, id: &str) -> Result<ProjectTransfer, ApiError> {
    let (home, to, record) = applied(state, id).await?;
    let path = kept(state, id, UNDO);
    if !path.exists() {
        let left = left_by_undo(state, id, &to, &record).await?;
        if !left.blocked.is_empty() {
            return Err(conflict("undo_blocked", &left.blocked.join("; ")));
        }
        write_load(&path, &back(state, &home, &to, &record).await?)?;
    }
    let load = read_load(&path)?;
    if record.merge {
        let pid = home.id.clone();
        db(state, move |s| s.set_project_archived(&pid, false)).await?;
        state
            .beads
            .watch_project(state.store.clone(), state.layout.home.clone(), &home.id);
    }
    carry(
        state,
        &to,
        &home,
        &load,
        &format!("Moved back to {}", home.name),
    )
    .await?;
    // A library file gone from the other Project comes back as it was.
    let gone: Vec<&TakenArtifact> = record
        .artifacts
        .iter()
        .filter(|a| !load.artifacts.iter().any(|l| l.id == a.id))
        .collect();
    if let (Some((bare, checkout)), Some(head), false) =
        (repo(&home), record.repo_head.clone(), gone.is_empty())
    {
        let paths: Vec<String> = gone.iter().map(|a| format!("library/{}", a.slug)).collect();
        let _one = crate::project_repo::COMMITTING.lock().await;
        tokio::task::spawn_blocking(move || {
            crate::project_repo::restore_paths(
                &bare,
                &checkout,
                &head,
                &paths,
                "Undo the transfer: put its library files back",
            )
        })
        .await
        .map_err(internal)?
        .map_err(library)?;
    }
    super::project_import::reindex_library(state, &home).await;
    let (pid, copies, proposals) = (
        home.id.clone(),
        record.decisions.values().cloned().collect::<Vec<_>>(),
        record.proposals.clone(),
    );
    db(state, move |s| {
        s.drop_decision_copies(&copies)?;
        s.rehome_proposals(&pid, &proposals)?;
        s.reopen_transfer(&pid)
    })
    .await?;
    let _ = std::fs::remove_dir_all(dir(state, id));
    note(
        state,
        &home.id,
        format!(
            "The transfer to {} was undone. This Project has its issues, memories and library files back, with the work done on them since.",
            to.name
        ),
    )
    .await;
    note(
        state,
        &to.id,
        format!(
            "What {} handed this Project went back to it. Those issues are closed here with \"Moved back to\" and its name.",
            home.name
        ),
    )
    .await;
    finished(state, id).await
}

/// What the Project remembers, by key; nothing while it has no Beads
/// database.
async fn remembered(state: &AppState, id: &str) -> Result<BTreeMap<String, String>, ApiError> {
    let (store, home) = (&state.store, &state.layout.home);
    match state.beads.memories(store, home, id).await {
        Ok(m) => Ok(m.into_iter().map(|m| (m.key, m.value)).collect()),
        Err(BeadsError::Missing) => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

/// What goes back to `home` from `to`: everything `record` lists, as it is
/// there now.
async fn back(
    state: &AppState,
    home: &Project,
    to: &Project,
    record: &TransferRecord,
) -> Result<Load, ApiError> {
    // One that had not arrived is still here.
    let issues: Vec<String> = copies(&issue_list(state, &to.id).await?, &record.issues)
        .into_iter()
        .filter(|(id, at)| record.had.get(id) != Some(at))
        .map(|(id, _)| id)
        .collect();
    let known = remembered(state, &to.id).await?;
    let there = library_of(to)?;
    let target = SplitTarget {
        name: home.name.clone(),
        issues,
        memories: record
            .memories
            .iter()
            .filter(|m| !m.had && known.contains_key(&m.to_key))
            .map(|m| m.to_key.clone())
            .collect(),
        artifacts: record
            .artifacts
            .iter()
            .filter(|a| there.iter().any(|(id, _)| *id == a.id))
            .map(|a| a.id.clone())
            .collect(),
        ..Default::default()
    };
    let (_, mut load) = gather(state, to, home, target).await?;
    load.had = copies(&issue_list(state, &home.id).await?, &load.statuses);
    // Each memory takes its own key again. One the other Project forgot, or
    // had before, comes back as it was.
    let now: BTreeMap<String, TakenMemory> = std::mem::take(&mut load.memories)
        .into_iter()
        .map(|m| (m.key.clone(), m))
        .collect();
    // One written here under that key since keeps it.
    let ours = remembered(state, &home.id).await?;
    for m in &record.memories {
        let line = now
            .get(&m.to_key)
            .filter(|_| !m.had)
            .map_or_else(|| m.line.clone(), |n| n.line.clone());
        let v: serde_json::Value = serde_json::from_str(&line).map_err(internal)?;
        let same = ours.get(&m.key).map(String::as_str) == v["value"].as_str();
        let to_key = if same {
            m.key.clone()
        } else {
            free(&m.key, &target_dir_name(&to.name), 200, |k| {
                ours.contains_key(k) || load.memories.iter().any(|l| l.to_key == k)
            })
        };
        load.memories.push(TakenMemory {
            key: m.to_key.clone(),
            to_key,
            had: false,
            line,
        });
        if m.had {
            load.keep.insert(m.to_key.clone());
        }
    }
    let mine = library_of(home)?;
    for a in &mut load.artifacts {
        if let Some(was) = record.artifacts.iter().find(|r| r.id == a.id) {
            if !mine
                .iter()
                .any(|(id, slug)| *slug == was.slug && *id != a.id)
            {
                a.to_slug = was.slug.clone();
            }
        }
    }
    Ok(load)
}

async fn record(state: &AppState, id: &str) -> Result<TransferRecord, ApiError> {
    let id = id.to_string();
    db(state, move |s| {
        s.transfer_record(&id)?.ok_or(StoreError::NotFound)
    })
    .await
}

const APPLY: &str = "apply.json";
const UNDO: &str = "undo.json";

/// Where what a transfer carries waits until it is done.
fn dir(state: &AppState, id: &str) -> PathBuf {
    state.layout.home.join("transfers").join(id)
}

fn kept(state: &AppState, id: &str, file: &str) -> PathBuf {
    dir(state, id).join(file)
}

/// Writes `load` in one step, so a stop never leaves half of it.
fn write_load(path: &FsPath, load: &Load) -> Result<(), ApiError> {
    let dir = path.parent().expect("in a folder");
    std::fs::create_dir_all(dir).map_err(internal)?;
    let part = path.with_extension("part");
    std::fs::write(&part, serde_json::to_vec(load).map_err(internal)?).map_err(internal)?;
    std::fs::rename(&part, path).map_err(internal)
}

fn read_load(path: &FsPath) -> Result<Load, ApiError> {
    let text = std::fs::read(path).map_err(internal)?;
    serde_json::from_slice(&text).map_err(internal)
}
