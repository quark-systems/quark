use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use quark_systems::{
    ActOnDecision, AgentRole, AnswerDecision, CoordinatorCommand, CoordinatorCommandRequest,
    CoordinatorMessage, CoordinatorMessageAccepted, CreateProject, Decision, DecisionState,
    DispatchRecord, EditOutboxMessage, ErrorBody, Health, OutboxMessage, OutboxState, Project,
    ProjectStatus, RelaunchTask, SendTaskMessage, SideChatBrief, Task, TaskBrief, TaskChanges,
    TaskDiff, TaskEvent, TaskMessage, TranscriptAvailability, TranscriptItem, TranscriptStatus,
    UpdateProject,
};
use std::path::PathBuf;

use crate::chat::{self, ChatError, Delivery};
use crate::store::{AnswerNote, TranscriptSource};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::accounts::Holder;
use crate::engine::{TaskControl, WorkspaceRef};
use crate::failover::Failover;
use crate::provision;

/// Note given to a relaunched worker when the client sends none.
const DEFAULT_RELAUNCH_NOTE: &str =
    "Relaunched from Quark. Pick up from the current state of the worktree and the task brief.";
use crate::worktree::{self, WorktreeError};

/// Daemon health and the latest event `seq`.
#[utoipa::path(
    get,
    path = "/v1/health",
    tag = "daemon",
    responses((status = 200, body = Health))
)]
pub async fn health(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<crate::runtime::DaemonRuntime>>,
) -> Result<Json<Health>, ApiError> {
    let last_seq = db(&state, |s| s.last_seq()).await?;
    Ok(Json(Health {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        build: Some(quark_build::VERSION.into()),
        commit: quark_build::build().commit,
        api_version: quark_systems::API_CONTRACT,
        api_min: quark_systems::API_CONTRACT_MIN,
        features: quark_systems::FEATURES
            .iter()
            .map(|f| f.to_string())
            .collect(),
        engine: state.engine.name().into(),
        last_seq,
        instance_id: rt.instance_id.clone(),
        hosted: rt.hosted,
        capabilities: rt.capabilities.clone(),
    }))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProjectQuery {
    /// Also list archived Projects (those with `archived_at`).
    #[serde(default)]
    pub include_archived: bool,
}

/// List Projects. Archived ones are left out unless `include_archived`.
#[utoipa::path(
    get,
    path = "/v1/projects",
    tag = "projects",
    params(ProjectQuery),
    responses((status = 200, body = Vec<Project>))
)]
pub async fn list_projects(
    State(state): State<AppState>,
    Query(q): Query<ProjectQuery>,
) -> Result<Json<Vec<Project>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            if q.include_archived {
                s.list_all_projects()
            } else {
                s.list_projects()
            }
        })
        .await?,
    ))
}

/// Create a Project.
///
/// With `repos`, returns at once with status `provisioning` and provisions in
/// the background: clones the repos into a new Project workspace, writes the
/// Project repo and starts the coordinator. `project.updated` events report
/// each step and the final `ready` or `failed` status. The Project's Beads
/// database is set up beside it; `beads.status` events report that.
///
/// The caller who created it becomes its owner when they were proven:
/// a Quark Cloud sign-in runs the work as their owner, and a person
/// proven by OIDC or by the gateway's note becomes an
/// accountable-only owner (`runs_work` false). A call without a
/// proven person creates a Project with no owner.
///
/// A Project needs at least one agent set up (a harness installed with an
/// enabled, signed-in account). A Project on the default dispatch preset
/// gets its own copy of the default rules, each rule's candidates filled
/// from the agents set up then.
#[utoipa::path(
    post,
    path = "/v1/projects",
    tag = "projects",
    request_body = CreateProject,
    responses(
        (status = 201, body = Project),
        (status = 400, body = ErrorBody),
        (status = 409, description = "No agent is set up to run the Project's work (`no_agent`): install a harness and sign in to an account first", body = ErrorBody),
        (status = 507, description = "`low_memory`: a Quark Cluster without the memory for one more Project", body = ErrorBody)
    )
)]
pub async fn create_project(
    State(state): State<AppState>,
    person: Option<axum::Extension<crate::person::Person>>,
    claims: Option<axum::Extension<quark_auth::Claims>>,
    access: Option<axum::Extension<crate::pairing::Access>>,
    axum::Extension(rt): axum::Extension<std::sync::Arc<crate::runtime::DaemonRuntime>>,
    Json(input): Json<CreateProject>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    // A token that stands for no person would leave the Project
    // without an owner; refuse before anything is created. The
    // `Person` extension is what the hosted and remote gates put
    // in; `Claims` alone is only what Quark Cloud's gate puts in,
    // and it is used here only for what concerns GitHub.
    if claims
        .as_deref()
        .is_some_and(|c| crate::person::Person::from_claims(c).is_none())
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "no_person",
            "creating a Project takes a signed-in person",
        ));
    }
    if let Some(m) = &rt.memory {
        m.room_for(1, 0)?;
    }
    // On a data plane its creator is accountable for its commits.
    let owner = super::owners::caller_as_owner(claims.as_deref(), person.as_deref());
    let changed_by = person.as_deref().cloned();
    let device = access.as_deref().map(|a| a.device.clone());
    Ok((
        StatusCode::CREATED,
        Json(create_and_provision_as(&state, None, input, owner, changed_by, device).await?),
    ))
}

/// Records the Project, starts provisioning it and sets up its Beads
/// database; what `POST /v1/projects` does.
pub(super) async fn create_and_provision(
    state: &AppState,
    input: CreateProject,
    owner: Option<crate::store::ProjectOwner>,
    changed_by: Option<crate::person::Person>,
) -> Result<Project, ApiError> {
    create_and_provision_as(state, None, input, owner, changed_by, None).await
}

/// [`create_and_provision`] under `id` when given, as a Project import that
/// keeps the Project's id does.
pub(super) async fn create_and_provision_as(
    state: &AppState,
    id: Option<String>,
    input: CreateProject,
    owner: Option<crate::store::ProjectOwner>,
    changed_by: Option<crate::person::Person>,
    device: Option<String>,
) -> Result<Project, ApiError> {
    let input = provision::normalize(input).map_err(ApiError::invalid)?;
    // A Project needs an agent to run its coordinator and workers.
    if !super::dispatch::defaults_source(state)
        .any_agent()
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_agent",
            crate::dispatch_defaults::NO_AGENT,
        ));
    }
    if let Some(agent) = &input.agent_config {
        check_coordinator_agent(state, agent).await?;
    }
    // The owner is recorded before provisioning starts its coordinator.
    let project = db(state, move |s| {
        let p = s.create_project_as(id, input)?;
        if let Some(o) = &owner {
            s.set_project_owner_by(&p.id, o, changed_by.as_ref())?;
        }
        // What started the Project and who is accountable, as a
        // creation snapshot; a later change of owner does not rewrite
        // it. `changed_by` is the verified person, when the gate
        // supplied one; on a Quark without sign-in a local call is
        // the declared person; the owner is the accountable fallback.
        let local = if changed_by.is_none() {
            s.local_person()?
        } else {
            None
        };
        let starter = changed_by.as_ref().or(local.as_ref());
        let accountable = crate::store::attribution::accountable_for(
            changed_by.as_ref(),
            owner.as_ref(),
            local.as_ref(),
        );
        // A paired device is recorded beside the person, never as
        // the subject.
        s.set_project_attribution(&p.id, starter, &accountable, device.as_deref())?;
        Ok(p)
    })
    .await?;
    // Re-read so the response carries the attribution just recorded.
    let project = db(state, move |s| s.get_project(&project.id)).await?;
    if project.status == ProjectStatus::Provisioning {
        start_provisioning(state, &project.id);
    }
    // Every Project has its Beads database from the start.
    if state.beads.auto_setup() {
        state
            .beads
            .start_setup(
                state.store.clone(),
                state.layout.home.clone(),
                project.clone(),
            )
            .await;
    }
    Ok(project)
}

pub(super) fn start_provisioning(state: &AppState, project_id: &str) {
    tokio::spawn(provision::provision(
        state.store.clone(),
        state.engine.clone(),
        state.accounts.clone(),
        state.layout.clone(),
        Some(super::dispatch::defaults_source(state)),
        project_id.to_string(),
    ));
}

/// Dispatches `POST /v1/projects/{id}:<action>`; `:move`, `:unmove`,
/// `:return`, `:split`, `:unsplit` and `:transfer` take a JSON body.
pub async fn project_action(
    state: State<AppState>,
    person: Option<axum::Extension<crate::person::Person>>,
    claims: Option<axum::Extension<quark_auth::Claims>>,
    rt: axum::Extension<std::sync::Arc<crate::runtime::DaemonRuntime>>,
    Path(target): Path<String>,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    fn json<T: serde::de::DeserializeOwned>(b: &[u8]) -> Result<T, ApiError> {
        serde_json::from_slice(b).map_err(|e| ApiError::invalid(format!("request body: {e}")))
    }
    if let Some((id, verb)) = target.rsplit_once(':') {
        if OWNER_VERBS.contains(&verb) {
            owner_or_admin(&state, claims.as_deref(), id).await?;
        }
    }
    match target.rsplit_once(':') {
        Some((id, "move")) => {
            let (id, input) = (Path(id.to_string()), Json(json(&body)?));
            Ok(super::long_answer::answer(async move {
                let Json(r) = super::project_move::move_project(state, id, input).await?;
                Ok(r)
            })
            .await)
        }
        Some((id, "unmove")) => Ok(super::project_move::unmove_project(
            state,
            Path(id.to_string()),
            Json(json(&body)?),
        )
        .await?
        .into_response()),
        Some((id, "return")) => {
            let (id, input) = (Path(id.to_string()), Json(json(&body)?));
            Ok(super::long_answer::answer(async move {
                let Json(r) = super::project_move::return_project(state, rt, id, input).await?;
                Ok(r)
            })
            .await)
        }
        Some((id, "split")) => Ok(super::project_split::apply_split(
            state,
            rt,
            person,
            Path(id.to_string()),
            Json(json(&body)?),
        )
        .await?
        .into_response()),
        Some((id, "unsplit")) => {
            Ok(
                super::project_split::undo_split(state, Path(id.to_string()), Json(json(&body)?))
                    .await?
                    .into_response(),
            )
        }
        Some((id, "transfer")) => Ok(super::project_transfer::apply_transfer(
            state,
            claims,
            Path(id.to_string()),
            Json(json(&body)?),
        )
        .await?
        .into_response()),
        Some((id, "untransfer")) => {
            Ok(
                super::project_transfer::undo_transfer(state, claims, Path(id.to_string()))
                    .await?
                    .into_response(),
            )
        }
        _ => project_lifecycle(state, target)
            .await
            .map(IntoResponse::into_response),
    }
}

/// Project actions a member may take on their own Project (moving it,
/// and archiving it as a move does); remote_core lets members through and
/// [`owner_or_admin`] checks whose it is.
const OWNER_VERBS: [&str; 9] = [
    "move",
    "unmove",
    "return",
    "archive",
    "unarchive",
    "split",
    "unsplit",
    "transfer",
    "untransfer",
];

fn is_owner(
    owner: Option<crate::store::ProjectOwner>,
    person: &crate::person::Person,
    own_issuer: Option<&str>,
) -> bool {
    owner.is_some_and(|o| crate::person::person_match(&o.record(), person, own_issuer))
}

/// Refuses a signed-in caller who neither owns Project `id` nor is an
/// admin. Without a token (the Local quarkd) everyone may.
pub(super) async fn owner_or_admin(
    state: &AppState,
    claims: Option<&quark_auth::Claims>,
    id: &str,
) -> Result<(), ApiError> {
    let Some(c) = claims else {
        return Ok(());
    };
    if c.role == Some(quark_auth::Role::Admin) {
        return Ok(());
    }
    let pid = id.to_string();
    let owner = db(state, move |s| s.project_owner(&pid)).await?;
    // No person (a node or core token) means no match.
    let Some(person) = crate::person::Person::from_claims(c) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only the Project's owner or an admin may do that",
        ));
    };
    if is_owner(owner, &person, state.store.own_issuer().as_deref()) {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "forbidden",
        "only the Project's owner or an admin may do that",
    ))
}

async fn project_lifecycle(
    state: State<AppState>,
    target: String,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    match target.rsplit_once(':') {
        Some((id, "provision")) => provision_project(state, Path(id.to_string())).await,
        Some((id, "archive")) => {
            super::lifecycle::archive_project(state, Path(id.to_string())).await
        }
        Some((id, "unarchive")) => {
            super::lifecycle::unarchive_project(state, Path(id.to_string())).await
        }

        Some(_) => Err(ApiError::not_found()),
        None => Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST /v1/projects/{id}:provision, :archive, :unarchive, :move, :unmove, :split, :unsplit, :transfer or :untransfer",
        )),
    }
}

/// Retry provisioning a Project whose provisioning failed.
///
/// Every step is safe to repeat, so provisioning starts again from the first
/// step. Returns the Project with status `provisioning`.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:provision",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 202, body = Project),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The Project is not in a failed state")
    )
)]
pub async fn provision_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let project = db(&state, move |s| s.retry_provisioning(&id)).await?;
    start_provisioning(&state, &project.id);
    Ok((StatusCode::ACCEPTED, Json(project)))
}

/// Get one Project.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Project),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Project>, ApiError> {
    Ok(Json(db(&state, move |s| s.get_project(&id)).await?))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AgentGenerationQuery {
    /// Only generations of this task; absent lists the whole Project.
    pub task_id: Option<String>,
    /// At most this many entries (default 200, max 1000).
    pub limit: Option<u32>,
    /// The id of the oldest generation of the previous page;
    /// only generations older than it are listed.
    pub before: Option<String>,
}

/// Agent generations for a Project, newest first: what started
/// each one and who is accountable, as recorded at its launch.
/// Generations before the recording landed read as absent, never
/// back-filled.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/agents",
    tag = "projects",
    params(("id" = String, Path, description = "Project id"), AgentGenerationQuery),
    responses(
        (status = 200, body = Vec<quark_systems::AgentGeneration>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list_agent_generations(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<AgentGenerationQuery>,
) -> Result<Json<Vec<quark_systems::AgentGeneration>>, ApiError> {
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as usize;
    let task_id = q.task_id;
    let before = q.before;
    let gens = db(&state, move |s| {
        s.get_project(&id)?;
        s.list_agent_generations(&id, limit, before.as_deref(), task_id.as_deref())
    })
    .await?;
    Ok(Json(gens))
}

/// Records a start for a launch the caller is about to make
/// and returns its id, to carry into the launch. The starter
/// is the person on the request, else this Quark's declared
/// person, else not known. A failed record returns `None`:
/// the launch proceeds and reads as not known.
pub(crate) async fn note_generation_start(
    state: &AppState,
    project_id: &str,
    engine_id: &str,
    cause: quark_systems::GenerationCause,
    person: Option<axum::Extension<crate::person::Person>>,
    declared_fallback: bool,
) -> Option<String> {
    let person = person.map(|p| p.0);
    let (project_id, engine_id) = (project_id.to_owned(), engine_id.to_owned());
    let res = db(state, move |s| {
        s.record_generation_start_by_person(
            &project_id,
            &engine_id,
            cause,
            person.as_ref(),
            declared_fallback,
        )
    })
    .await;
    match res {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(?e, "recording a generation start failed");
            None
        }
    }
}

/// Records a coordinator start (a switch or a restart) and
/// returns its id. Accountable is the Project's owner, then
/// its recorded person, then the person who asked, then the
/// declared person. A failed record returns `None`.
pub(crate) async fn note_coordinator_generation_start(
    state: &AppState,
    project_id: &str,
    cause: quark_systems::GenerationCause,
    person: Option<axum::Extension<crate::person::Person>>,
    declared_fallback: bool,
) -> Option<String> {
    let person = person.map(|p| p.0);
    let project_id = project_id.to_owned();
    let res = db(state, move |s| {
        s.record_coordinator_start_by_person(&project_id, cause, person.as_ref(), declared_fallback)
    })
    .await;
    match res {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(?e, "recording a coordinator generation start failed");
            None
        }
    }
}

/// Configure a Project. Absent fields are left unchanged.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = UpdateProject,
    responses(
        (status = 200, body = Project),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "Standing approval needs the Project's workspace (`workspace_missing`), or a repo turned off still has open pull requests into other branches (`targets_in_use`)", body = ErrorBody),
        (status = 502, description = "The engine refused or failed the call", body = ErrorBody)
    )
)]
pub async fn update_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UpdateProject>,
) -> Result<Json<Project>, ApiError> {
    if let Some(on) = input.standing_approval {
        let pid = id.clone();
        let project = db(&state, move |s| s.get_project(&pid)).await?;
        set_standing_approval(&state, &project, on).await?;
    }
    if let Some(targets) = &input.merge_targets {
        targets.validate().map_err(ApiError::invalid)?;
        let pid = id.clone();
        let open = db(&state, move |s| s.open_on_other_branches(&pid)).await?;
        let orphaned: Vec<String> = open
            .into_iter()
            .filter(|(_, repo, _)| !targets.any_branch.contains(repo))
            .map(|(url, _, base)| format!("{url} (into {base})"))
            .collect();
        if !orphaned.is_empty() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "targets_in_use",
                format!(
                    "open pull requests still target a branch other than their default \
                     branch: {}. Change their base or close them first.",
                    orphaned.join(", ")
                ),
            ));
        }
    }
    Ok(Json(
        db(&state, move |s| s.update_project(&id, input)).await?,
    ))
}

/// Applies standing approval to the engine for the Project's repos, so its
/// coordinator merges green work too. A Project without repos has nothing
/// registered with the engine; the daemon alone applies it.
pub(super) async fn set_standing_approval(
    state: &AppState,
    project: &Project,
    on: bool,
) -> Result<(), ApiError> {
    let repos: Vec<String> = project
        .repos
        .iter()
        .filter_map(|r| r.name.clone())
        .collect();
    if !on {
        let pid = project.id.clone();
        let _ = db(state, move |s| s.clear_merge_waits_for_project(&pid)).await;
    }
    if repos.is_empty() || project.standing_approval == on {
        return Ok(());
    }
    let Some(root) = &project.workspace_path else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "workspace_missing",
            "the Project has no workspace yet; retry once it is provisioned",
        ));
    };
    let ws = WorkspaceRef {
        project_id: project.id.clone(),
        root: root.into(),
    };
    state.engine.set_standing_approval(&ws, &repos, on).await?;
    Ok(())
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TaskListQuery {
    /// Also list cleared tasks (those with `cleared_at`).
    #[serde(default)]
    pub include_cleared: bool,
}

/// The task board for one Project. Cleared tasks are left out unless
/// `include_cleared`.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/tasks",
    tag = "tasks",
    params(("id" = String, Path, description = "Project id"), TaskListQuery),
    responses(
        (status = 200, body = Vec<Task>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list_tasks(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TaskListQuery>,
) -> Result<Json<Vec<Task>>, ApiError> {
    let mut tasks = db(&state, move |s| s.list_tasks(&id)).await?;
    // A round of the review loop names its review task; `GET /v1/tasks/{id}`
    // has it.
    tasks.retain(|t| t.kind != Some(quark_systems::TaskKind::Review));
    if !q.include_cleared {
        tasks.retain(|t| t.cleared_at.is_none());
    }
    Ok(Json(tasks))
}

/// Task detail.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = Task),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Task>, ApiError> {
    Ok(Json(db(&state, move |s| s.get_task(&id)).await?))
}

/// The engine task id and workspace for an API task id.
async fn engine_target(state: &AppState, id: String) -> Result<(WorkspaceRef, String), ApiError> {
    let t = db(state, move |s| s.task_target(&id)).await?;
    let Some(root) = t.workspace_path else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "workspace_missing",
            "the task's Project has no workspace attached",
        ));
    };
    Ok((
        WorkspaceRef {
            project_id: t.project_id,
            root: root.into(),
        },
        t.engine_id,
    ))
}

/// Steer a task's worker.
///
/// The message is durably recorded for the worker before this returns; the
/// worker reads it on its next turn. A finished task whose worktree is
/// still there gets its worker started again with the message; a
/// cancelled, landed or cleared task, or one with no room for a worker,
/// is refused (400) with what to do instead, and nothing is recorded.
#[utoipa::path(
    post,
    path = "/v1/tasks/{id}/messages",
    tag = "tasks",
    params(
        ("id" = String, Path, description = "Task id"),
        ("Idempotency-Key" = Option<String>, Header, description = "Any text made up for this message. Sent again with the same key, it is not repeated: the first answer comes back")
    ),
    request_body = SendTaskMessage,
    responses(
        (status = 204, description = "Message recorded for the worker"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn send_task_message(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<crate::runtime::DaemonRuntime>>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    Json(input): Json<SendTaskMessage>,
) -> Result<StatusCode, ApiError> {
    if input.text.trim().is_empty() {
        return Err(ApiError::invalid("text is empty"));
    }
    rt.activity.record_activity();
    let (ws, task) = engine_target(&state, id).await?;
    let start_id = note_generation_start(
        &state,
        &ws.project_id,
        &task,
        quark_systems::GenerationCause::Wake,
        person,
        true,
    )
    .await;
    if input.interrupt {
        state
            .engine
            .send_message_now(&ws, &task, &input.text, start_id)
            .await?;
    } else {
        state
            .engine
            .send_message(&ws, &task, &input.text, start_id)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The steering messages sent to a task's worker, oldest first, and whether
/// the worker acknowledged each: `delivered` means it was typed into the
/// worker's session and the worker has not reacted since, so one that stays
/// `delivered` points at a stuck worker. Empty when the engine does not
/// track messages.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/messages",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = [TaskMessage]),
        (status = 404, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn list_task_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TaskMessage>>, ApiError> {
    let (ws, task) = engine_target(&state, id).await?;
    Ok(Json(state.engine.messages(&ws, &task).await?))
}

/// Take back a message no worker has received yet.
///
/// One already typed into the worker's session cannot be taken back, nor
/// can the answer to a worker's question.
#[utoipa::path(
    delete,
    path = "/v1/tasks/{id}/messages/{message}",
    tag = "tasks",
    params(
        ("id" = String, Path, description = "Task id"),
        ("message" = String, Path, description = "`TaskMessage.id`")
    ),
    responses(
        (status = 204, description = "The worker will not get the message"),
        (status = 400, description = "The worker already has it, or it answers a question", body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn withdraw_task_message(
    State(state): State<AppState>,
    Path((id, message)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (ws, task) = engine_target(&state, id).await?;
    state.engine.withdraw_message(&ws, &task, &message).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Dispatches `POST /v1/tasks/{id}:<action>`.
pub async fn task_action(
    state: State<AppState>,
    Path(target): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let Some((id, action)) = target.rsplit_once(':') else {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST /v1/tasks/{id}:cancel, :interrupt, :wake, :relaunch or :clear",
        ));
    };
    let id = Path(id.to_string());
    match action {
        "cancel" => cancel_task(state, id).await,
        "interrupt" => interrupt_task(state, id).await,
        "wake" => wake_task(state, id, person).await,
        "clear" => {
            let input = if body.iter().all(u8::is_ascii_whitespace) {
                None
            } else {
                Some(Json(serde_json::from_slice(&body).map_err(|e| {
                    ApiError::invalid(format!("invalid clear body: {e}"))
                })?))
            };
            super::clear::clear_task(state, id, input).await
        }
        "relaunch" => {
            // The body is optional, so an empty one is accepted whatever its
            // content type says.
            let input = if body.iter().all(u8::is_ascii_whitespace) {
                None
            } else {
                Some(Json(serde_json::from_slice(&body).map_err(|e| {
                    ApiError::invalid(format!("invalid relaunch body: {e}"))
                })?))
            };
            relaunch_task(state, id, person, input).await
        }
        _ => Err(ApiError::not_found()),
    }
}

/// Cancel a task's worker.
///
/// Stops the worker and keeps its worktree and every uncommitted change;
/// relaunch picks the task up again. The task's open questions are
/// withdrawn (`decision.answered`, with why), and it shows as `cancelled`.
#[utoipa::path(
    post,
    path = "/v1/tasks/{id}:cancel",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 204, description = "The worker is stopped"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn cancel_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (ws, task) = engine_target(&state, id.clone()).await?;
    state
        .engine
        .control(&ws, &task, &TaskControl::Cancel)
        .await?;
    // Its questions go with it: nobody answers them, and an answer must
    // not bring the worker back.
    db(&state, move |s| {
        s.withdraw_task_decisions(&id, "the task was cancelled")
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Interrupt a task's worker.
///
/// Presses its harness's interrupt key (Escape for every supported harness),
/// as Stop does in the app. The worker keeps running and reads the next
/// message.
#[utoipa::path(
    post,
    path = "/v1/tasks/{id}:interrupt",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 204, description = "The interrupt keys were sent"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The task has no running worker"),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn interrupt_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (ws, task) = engine_target(&state, id).await?;
    state
        .engine
        .control(&ws, &task, &TaskControl::Interrupt)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Wake a task's parked worker.
///
/// A worker that waited in review or on a decision with nothing to do is
/// parked: stopped, its worktree kept (`parked_at` on the task). This
/// starts it again now, resuming its conversation, to wait for a person's
/// message; the app calls it when the worker's terminal is opened. A
/// message wakes it too. A worker that is not parked is left as it is.
#[utoipa::path(
    post,
    path = "/v1/tasks/{id}:wake",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 204, description = "The worker is running, or was not parked"),
        (status = 404, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn wake_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
) -> Result<StatusCode, ApiError> {
    let (ws, task) = engine_target(&state, id).await?;
    let start_id = note_generation_start(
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
        .control(&ws, &task, &TaskControl::Wake { start_id })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Relaunch a task's worker in the same worktree.
#[utoipa::path(
    post,
    path = "/v1/tasks/{id}:relaunch",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    request_body = RelaunchTask,
    responses(
        (status = 204, description = "A new worker is running"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn relaunch_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    input: Option<Json<RelaunchTask>>,
) -> Result<StatusCode, ApiError> {
    let input = input.map(|Json(i)| i).unwrap_or_default();
    let (ws, task) = engine_target(&state, id.clone()).await?;
    // Refuse a queued task before leasing an account for it: the lease
    // is recorded on the task, and a queued task's account is
    // dispatch's to choose.
    if let Some(e) = state.engine.queued_refusal(&ws, &task).await? {
        return Err(e.into());
    }
    let account_env = relaunch_account(&state, &id, &input).await?;
    let start_id = note_generation_start(
        &state,
        &ws.project_id,
        &task,
        quark_systems::GenerationCause::Relaunch,
        person,
        true,
    )
    .await;
    let note = input
        .note
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELAUNCH_NOTE.into());
    let action = TaskControl::Relaunch {
        harness: input.harness,
        model: input.model,
        effort: input.effort,
        note,
        account_env,
        start_id,
    };
    state.engine.control(&ws, &task, &action).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The account a relaunched worker runs under: the task's own while it is
/// still usable (sticky), else one from `pool`, or from the Project's agent
/// config's pool when the worker keeps that harness. Recorded on the task.
async fn relaunch_account(
    state: &AppState,
    id: &str,
    input: &RelaunchTask,
) -> Result<Vec<(String, String)>, ApiError> {
    let task_id = id.to_string();
    let task = db(state, move |s| s.get_task(&task_id)).await?;
    let Some(harness) = input.harness.clone().or(task.harness) else {
        return Ok(Vec::new());
    };
    let pid = task.project_id.clone();
    let project = db(state, move |s| s.get_project(&pid)).await?;
    let same_harness = |a: &&quark_systems::AgentConfig| {
        state.harnesses.resolve(&a.harness).map(|h| h.id())
            == state.harnesses.resolve(&harness).map(|h| h.id())
    };
    let pool = input.pool.clone().or_else(|| {
        project
            .agent_config
            .as_ref()
            .filter(same_harness)
            .and_then(|a| a.pool.clone())
    });
    let config = quark_systems::AgentConfig {
        harness,
        model: None,
        effort: None,
        pool,
    };
    let lease = state
        .accounts
        .lease(&Holder::Task(id.to_string()), &config)
        .await?;
    let mut env = lease.map(|l| l.env).unwrap_or_default();
    // A relaunch's environment replaces the one the worker started with.
    env.extend(crate::cloud_credentials::env_for(&project.id));
    env.extend(crate::project_secrets::env_for(&project.id));
    Ok(env)
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TaskEventQuery {
    /// Only entries with a greater `id`; 0 or absent starts from the oldest.
    pub after: Option<i64>,
    /// At most this many entries (default 200, max 1000).
    pub limit: Option<u32>,
}

/// A task's activity log, oldest first. Live entries arrive on the event
/// stream as `task.event`.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/events",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id"), TaskEventQuery),
    responses(
        (status = 200, body = Vec<TaskEvent>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list_task_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TaskEventQuery>,
) -> Result<Json<Vec<TaskEvent>>, ApiError> {
    let after = q.after.unwrap_or(0);
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    Ok(Json(
        db(&state, move |s| s.list_task_events(&id, after, limit)).await?,
    ))
}

/// Why the task got its agent: one dispatch record per worker spawn, oldest
/// first (the first spawn, then each relaunch). Empty until the task's worker
/// has been spawned. Records outlive the task. New records arrive on the
/// event stream as `dispatch.recorded`.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/dispatch",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = Vec<DispatchRecord>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list_task_dispatch(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<DispatchRecord>>, ApiError> {
    Ok(Json(db(&state, move |s| s.list_dispatch(&id)).await?))
}

/// How and why the task's worker was dispatched: the issue it was started
/// for, the brief it received, and its delivery contract. It answers for
/// finished tasks too; parts the daemon has no record of are absent.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/brief",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = TaskBrief),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get_task_brief(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TaskBrief>, ApiError> {
    Ok(Json(crate::task_brief::read(&state, id).await?))
}

/// Files the task changed: its working tree, including uncommitted and
/// untracked work, against where it branched from the default branch.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/changes",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = TaskChanges),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The task has no readable working tree", body = ErrorBody)
    )
)]
pub async fn get_task_changes(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<crate::runtime::DaemonRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<TaskChanges>, ApiError> {
    let (dir, host) = task_worktree(&state, &rt, &id).await?;
    // Boxed, each: git's futures are deep, and both would sit in this one.
    let c = match host {
        None => Box::pin(worktree::changes(&dir)).await,
        Some(exec) => Box::pin(worktree::changes_on(exec, &dir)).await,
    }
    .map_err(worktree_error)?;
    Ok(Json(TaskChanges {
        task_id: id,
        base_ref: c.base_ref,
        base: c.base,
        head: c.head,
        files: c.files,
    }))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DiffQuery {
    /// One changed file, as listed by `/changes`; absent for the whole task.
    pub path: Option<String>,
}

/// Unified diff of the task's changes, or of one changed file.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/diff",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id"), DiffQuery),
    responses(
        (status = 200, body = TaskDiff),
        (status = 404, description = "Unknown task, or a path the task did not change", body = ErrorBody),
        (status = 409, description = "The task has no readable working tree", body = ErrorBody)
    )
)]
pub async fn get_task_diff(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<crate::runtime::DaemonRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<TaskDiff>, ApiError> {
    let (dir, host) = task_worktree(&state, &rt, &id).await?;
    let patch = match host {
        None => Box::pin(worktree::diff(&dir, q.path.as_deref())).await,
        Some(exec) => Box::pin(worktree::diff_on(exec, &dir, q.path.as_deref())).await,
    }
    .map_err(worktree_error)?;
    Ok(Json(TaskDiff {
        task_id: id,
        base: patch.base,
        path: q.path,
        patch: patch.text,
        truncated: patch.truncated,
    }))
}

/// The task's worktree, and the worker host it is on (`None` for this
/// machine), through which it is read.
async fn task_worktree(
    state: &AppState,
    rt: &crate::runtime::DaemonRuntime,
    id: &str,
) -> Result<(std::path::PathBuf, Option<Arc<dyn quark_runtime::Exec>>), ApiError> {
    let task = id.to_string();
    let (dir, host) = db(state, move |s| {
        Ok((s.task_worktree(&task)?, s.task_host(&task)?))
    })
    .await?;
    let dir: std::path::PathBuf = dir.map(Into::into).ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "no_worktree",
            "the task has no working tree on this machine",
        )
    })?;
    let Some(host) = host else {
        return Ok((dir, None));
    };
    let exec = rt
        .places
        .as_ref()
        .and_then(|p| p.exec(&quark_core::HostId::from(host.as_str())))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "worker_host_asleep",
                "the worker's host is asleep or reconnecting; its changes show once it is back",
            )
        })?;
    Ok((dir, Some(exec)))
}

fn worktree_error(e: WorktreeError) -> ApiError {
    match e {
        WorktreeError::NotChanged(_) => {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", e.to_string())
        }
        WorktreeError::Missing(_) | WorktreeError::NoBase => {
            ApiError::new(StatusCode::CONFLICT, "worktree_unavailable", e.to_string())
        }
        WorktreeError::Git { .. } | WorktreeError::Io(_) => {
            tracing::warn!(error = %e, "reading a task worktree failed");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "worktree_read_failed",
                e.to_string(),
            )
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DecisionQuery {
    /// Only decisions in this state.
    pub state: Option<DecisionState>,
    /// Only this Project's decisions.
    pub project_id: Option<String>,
}

/// The decision log: open, answered and acted-on decisions, oldest first,
/// across all Projects or one.
#[utoipa::path(
    get,
    path = "/v1/decisions",
    tag = "decisions",
    params(DecisionQuery),
    responses((status = 200, body = Vec<Decision>))
)]
pub async fn list_decisions(
    State(state): State<AppState>,
    Query(q): Query<DecisionQuery>,
) -> Result<Json<Vec<Decision>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.list_project_decisions(q.project_id.as_deref(), q.state)
        })
        .await?,
    ))
}

/// Dispatches `POST /v1/decisions/{id}:<action>`.
pub async fn decision_action(
    state: State<AppState>,
    Path(target): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    body: Bytes,
) -> Result<Json<Decision>, ApiError> {
    let Some((id, action)) = target.rsplit_once(':') else {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST /v1/decisions/{id}:answer or :act",
        ));
    };
    match action {
        "answer" => {
            let input = serde_json::from_slice(&body)
                .map_err(|e| ApiError::invalid(format!("invalid answer body: {e}")))?;
            answer_decision(state, Path(id.to_string()), person, Json(input)).await
        }
        "act" => {
            let input = serde_json::from_slice(&body)
                .map_err(|e| ApiError::invalid(format!("invalid act body: {e}")))?;
            act_on_decision(state, Path(id.to_string()), Json(input)).await
        }
        _ => Err(ApiError::not_found()),
    }
}

/// Longest `answered_by` accepted, in bytes.
pub(super) const MAX_ANSWERED_BY_BYTES: usize = 128;

/// Answer an open decision.
///
/// The engine records the answer with who gave it, which unblocks the task
/// that asked; a `why` goes with the answer as its reason. A decision the
/// daemon opened about a rate limit relaunches the task's worker instead,
/// with the answer as its note. The answered decision is returned and also
/// arrives as a `decision.answered` event. With `make_rule`, the answer also
/// becomes a standing rule (`rule.updated`).
#[utoipa::path(
    post,
    path = "/v1/decisions/{id}:answer",
    tag = "decisions",
    params(
        ("id" = String, Path, description = "Decision id"),
        ("Idempotency-Key" = Option<String>, Header, description = "Any text made up for this answer. Sent again with the same key, it gets the first response instead of a conflict")
    ),
    request_body = AnswerDecision,
    responses(
        (status = 200, body = Decision, description = "The answer is recorded"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`already_answered`, `stale_answer` (the pull request it is about has changed) or `workspace_missing`"),
        (status = 502, body = ErrorBody, description = "The engine refused or failed the call")
    )
)]
pub async fn answer_decision(
    State(state): State<AppState>,
    Path(id): Path<String>,
    caller: Option<axum::Extension<crate::person::Person>>,
    Json(input): Json<AnswerDecision>,
) -> Result<Json<Decision>, ApiError> {
    if input.answer.trim().is_empty() {
        return Err(ApiError::invalid("answer is empty"));
    }
    let answered_by = match input.answered_by.as_deref().map(str::trim) {
        Some(user) if !user.is_empty() => user.to_string(),
        _ => daemon_user(),
    };
    if answered_by.is_empty()
        || answered_by.len() > MAX_ANSWERED_BY_BYTES
        || answered_by.chars().any(char::is_control)
    {
        return Err(ApiError::invalid(
            "answered_by must be one line of at most 128 bytes",
        ));
    }
    let why = trimmed(input.why.as_deref());
    let rule = trimmed(input.make_rule.as_deref());
    if why.as_ref().is_some_and(|w| w.len() > MAX_WHY_BYTES)
        || rule.as_ref().is_some_and(|r| r.len() > MAX_WHY_BYTES)
    {
        return Err(ApiError::invalid(
            "why and make_rule must be at most 2048 bytes",
        ));
    }
    let via = trimmed(input.via.as_deref()).unwrap_or_else(|| "app".into());
    if !ANSWER_CHANNELS.contains(&via.as_str()) {
        return Err(ApiError::invalid("via must be app, phone or chat"));
    }
    let text = input.answer.clone();
    answer(&state, id.clone(), input, via, caller, true)
        .await
        .map(Json)
        .inspect_err(|e| {
            // The typed answer is in the log, so a refused one is not lost.
            tracing::warn!(decision = %id, code = e.code(), error = e.message(), answer = %text, "answering a decision failed");
        })
}

/// Answers an open decision through the engine and records it, from any
/// channel; `answer_decision` checks the request and the Beads mirror
/// answers with `via` "beads".
pub(crate) async fn answer(
    state: &AppState,
    id: String,
    input: AnswerDecision,
    via: String,
    caller: Option<axum::Extension<crate::person::Person>>,
    declared_fallback: bool,
) -> Result<Decision, ApiError> {
    if input.answer.trim().is_empty() {
        return Err(ApiError::invalid("answer is empty"));
    }
    let answered_by = match input.answered_by.as_deref().map(str::trim) {
        Some(user) if !user.is_empty() => user.to_string(),
        _ => daemon_user(),
    };
    let why = trimmed(input.why.as_deref());
    let rule = trimmed(input.make_rule.as_deref());
    // The asker reads the reason with the answer.
    let engine_answer = match &why {
        Some(w) => format!("{}\n\nWhy: {w}", input.answer.trim_end()),
        None => input.answer.clone(),
    };
    let target = {
        let id = id.clone();
        db(state, move |s| s.decision_target(&id)).await?
    };
    if !target.open {
        return Err(already_answered());
    }
    let ended = {
        let id = id.clone();
        db(state, move |s| s.decision_task_ended(&id)).await?
    };
    if let Some((task_id, reason)) = ended {
        // A question left over from a task that ended: an answer would
        // bring its worker back. Close what is left and say why.
        let why = reason.clone();
        db(state, move |s| s.withdraw_task_decisions(&task_id, &why)).await?;
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "task_ended",
            format!(
                "{}, so its questions are closed and nothing was sent.",
                capitalized(&reason)
            ),
        ));
    }
    let Some(root) = target.workspace_path else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "workspace_missing",
            "the decision's Project has no workspace attached",
        ));
    };
    let ws = WorkspaceRef {
        project_id: target.project_id,
        root: root.into(),
    };
    // A decision that stands in for a worker's (or the daemon's) question:
    // its answer goes to the worker, and the coordinator hears it as an FYI.
    let mut tell_coordinator = false;
    let mut tell_team = None;
    if let Some(team) = crate::store::coordinator_decision_key(&target.engine_id)
        .and_then(crate::store::child_of_decision_key)
    {
        // A team raised it in its parent (quark#614): both coordinators
        // hear the answer.
        tell_coordinator = true;
        tell_team = Some(team.to_string());
    } else if let Some(key) = crate::store::coordinator_decision_key(&target.engine_id) {
        // The native coordinator's own question: the answer wakes it
        // through the event log.
        quark_coordinator::events::record_answer(
            &state.events,
            crate::host(),
            &quark_core::ProjectId::new(ws.project_id.clone()),
            None,
            key,
            &id,
            &engine_answer,
            &answered_by,
        )
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, "engine_failed", e.to_string()))?;
    } else if let Some(key) = crate::store::coordinator_prompt_key(&target.engine_id) {
        // A prompt on the coordinator's screen: pick the choice there.
        // An agreement accepted there is kept for every host.
        let harness = {
            let pid = ws.project_id.clone();
            db(state, move |s| s.get_project(&pid))
                .await?
                .agent_config
                .map(|a| a.harness)
                .unwrap_or_else(|| crate::engine::native_project::COORDINATOR_HARNESS.to_string())
        };
        let consents_file = quark_harness::consents::path(&state.layout.home);
        let consenting =
            state
                .harnesses
                .get(&harness)
                .map(|h| crate::coordinator_prompt::Consenting {
                    harness: &harness,
                    consents: h.consents(),
                    path: &consents_file,
                    by: Some(answered_by.clone()),
                });
        let done = crate::coordinator_prompt::answer(
            &state.sessions,
            &ws.project_id,
            key,
            input.answer.trim(),
            consenting,
        )
        .await
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, "prompt_gone", e))?;
        tracing::info!(decision = %id, project = %ws.project_id, "{done} on the coordinator's screen");
    } else if crate::store::is_imported_decision(&target.engine_id) {
        // A question that came in with a Project import (quark#614): what
        // asked it stayed behind, so only the coordinator hears the answer.
        tell_coordinator = true;
    } else if let Some(pr) = crate::store::escalated_pull_request(&target.engine_id) {
        // The review loop's: the worker goes on, or the change is accepted.
        crate::review_loop::ReviewLoop::new(
            state.store.clone(),
            state.engine.clone(),
            state.forge.clone(),
        )
        .answer(pr, &input.answer, why.as_deref(), &answered_by)
        .await?;
        tell_coordinator = true;
    } else if crate::store::is_daemon_decision(&target.engine_id) {
        // The daemon's own question about a rate limit: the answer
        // relaunches the worker instead of going to the engine.
        let decision = {
            let id = id.clone();
            db(state, move |s| s.get_decision(&id)).await?
        };
        Failover::new(
            state.store.clone(),
            state.engine.clone(),
            state.accounts.clone(),
            state.harnesses.clone(),
        )
        .resume(&ws, &decision, &engine_answer)
        .await?;
        tell_coordinator = true;
    } else {
        // A worker reads the picked option with what it leads to, since
        // the coordinator may have reworded the worker's question.
        let decision = {
            let id = id.clone();
            db(state, move |s| s.get_decision(&id)).await?
        };
        let engine_answer = if quark_supervisor::prompt::is_permission_hold_id(&target.engine_id) {
            // A harness permission request: send the decision's name,
            // never the prose a framed question is relayed in.
            let engine_answer = permission_engine_answer(&decision, input.answer.trim())?;
            if engine_answer == "always" && (answered_by == "coordinator" || rule.is_some()) {
                // `always` saves an approval beyond this session: only
                // a person may choose it, and a standing rule made from
                // it would let a later non-person answer choose it too.
                return Err(ApiError::invalid(
                    "`always` saves an approval for the project beyond this session, so only \
                     the user may choose it; put it to the user with ask_user instead of \
                     answering it yourself",
                ));
            }
            engine_answer
        } else {
            worker_answer(&decision, input.answer.trim(), why.as_deref())
        };
        // The engine id is `task:key` for a worker's question;
        // the start is recorded against the task, while the
        // whole id goes to the engine.
        let task_id = target
            .engine_id
            .split_once(':')
            .map_or(target.engine_id.as_str(), |(task, _)| task);
        let start_id = note_generation_start(
            state,
            &ws.project_id,
            task_id,
            quark_systems::GenerationCause::Wake,
            caller,
            declared_fallback,
        )
        .await;
        state
            .engine
            .answer(
                &ws,
                &target.engine_id,
                &engine_answer,
                &answered_by,
                start_id,
            )
            .await?;
        tell_coordinator = true;
    }
    let note = AnswerNote {
        why,
        via: Some(via),
    };
    let decision = db(state, move |s| {
        let d = s.answer_decision_with(&id, &input.answer, &answered_by, &note)?;
        match rule {
            Some(text) => {
                s.make_rule(&d.id, &text, &answered_by)?;
                s.get_decision(&d.id)
            }
            None => Ok(d),
        }
    })
    .await
    .map_err(|e| match e.code() {
        "conflict" => already_answered(),
        _ => e,
    })?;
    if tell_coordinator {
        tell_coordinator_decided(state, &ws.project_id, &decision).await;
    }
    if let Some(team) = tell_team {
        tell_coordinator_decided(state, &team, &decision).await;
    }
    Ok(decision)
}

/// Tell the Project's coordinator that `d`, a decision standing in for a
/// worker's question, was answered. The worker already has the answer, so
/// this is only so the coordinator does not think the question is still
/// open. Best effort: the answer is recorded and delivered either way.
async fn tell_coordinator_decided(state: &AppState, project: &str, d: &quark_systems::Decision) {
    // Wake items name a task by the engine's id, as workers' own do.
    let task = match d.task_id.clone() {
        Some(id) => db(state, move |s| s.task_target(&id))
            .await
            .ok()
            .map(|t| quark_core::TaskId::new(t.engine_id)),
        None => None,
    };
    let answer = match d.answer_why.as_deref() {
        Some(w) => format!(
            "{}\n\nWhy: {w}",
            d.answer.as_deref().unwrap_or("").trim_end()
        ),
        None => d.answer.clone().unwrap_or_default(),
    };
    if let Err(e) = quark_coordinator::events::record_decided(
        &state.events,
        crate::host(),
        &quark_core::ProjectId::new(project.to_string()),
        task,
        &d.id,
        d.number,
        &d.question,
        &answer,
        d.answered_by.as_deref().unwrap_or("the user"),
    )
    .await
    {
        tracing::warn!(decision = %d.id, error = %e, "could not tell the coordinator a decision was answered");
    }
}

/// What the engine is sent for `answer` to `d`, then the user's reason. A
/// worker's question the coordinator framed also carries the question as
/// the user saw it and the picked option's consequence, since the worker
/// asked it in other words.
fn worker_answer(d: &quark_systems::Decision, answer: &str, why: Option<&str>) -> String {
    let framed = d.task_id.is_some() && d.brief.asked_by.as_deref() == Some("coordinator");
    let mut out = String::new();
    if framed {
        out.push_str(&format!(
            "The user was asked: {}\nThey answered: ",
            d.question.trim()
        ));
    }
    out.push_str(answer);
    if let Some(c) = framed
        .then_some(d)
        .into_iter()
        .flat_map(|d| d.brief.options.iter())
        .find(|o| o.label.trim() == answer)
        .and_then(|o| o.consequence.as_deref())
    {
        out.push_str(&format!(" ({})", c.trim()));
    }
    if let Some(w) = why {
        out.push_str(&format!("\n\nWhy: {w}"));
    }
    out
}

/// The decision name (`once`, `always` or `reject`) of the choice
/// `answer` picks among the options `d` shows, for a harness permission
/// request: its position in the list as shown (`2`, `2.`, `2. Allow
/// always`), its exact label, its short name (`Allow once`, `Allow
/// always`, `Reject`) or decision name — case, surrounding spaces,
/// quotes and one final full stop aside. Never a position: the worker
/// reads the decision against the original list, which a rewrite may
/// have reordered. A shown list that cannot be mapped to the original
/// choices (an unmappable, duplicated or extra option, no Reject) is
/// refused too, so a rewritten question already open before the mapping
/// check is never guessed at. Anything else is refused, so the question
/// stays open and the answerer is told which choices there are.
fn permission_engine_answer(d: &quark_systems::Decision, answer: &str) -> Result<String, ApiError> {
    let shown: Vec<String> = if !d.brief.options.is_empty() {
        d.brief.options.iter().map(|o| o.label.clone()).collect()
    } else {
        // Unframed: the choices are the question's own `Choices:` list.
        let Some(decisions) = quark_supervisor::prompt::permission_original_decisions(&d.question)
        else {
            return Err(ApiError::invalid(
                "this permission question shows no choices to answer",
            ));
        };
        // Keep the full labels as shown (the `always` one carries its
        // consequence), so an answer may use them as it did before the
        // relay sent the decision name; short names are a fallback.
        quark_supervisor::prompt::permission_original_options(&d.question).unwrap_or_else(|| {
            decisions
                .iter()
                .map(|d| match *d {
                    "once" => "Allow once",
                    "always" => "Allow always",
                    _ => "Reject",
                })
                .map(str::to_string)
                .collect()
        })
    };
    let original = quark_supervisor::prompt::permission_original_decisions(&d.question)
        .unwrap_or_else(|| {
            // Already rewritten: the original choices are what the shown
            // labels map to, checked strictly below; fall back to all
            // three so a shown `always` is still caught by the
            // supervisor, which knows what the harness offered.
            vec!["once", "always", "reject"]
        });
    let mapped =
        quark_supervisor::prompt::map_permission_options(&shown, &original).map_err(|why| {
            ApiError::invalid(format!(
                "this permission question's options cannot be mapped to the original choices \
                 ({why}); the shown choices are: {}",
                shown
                    .iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}. {o}", i + 1))
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        })?;
    let a = answer.trim().trim_matches(['"', '\'']).trim();
    let a = a.strip_suffix('.').map(str::trim).unwrap_or(a);
    let refused = || {
        ApiError::invalid(format!(
            "\"{answer}\" names none of the choices: {}",
            shown
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{}. {o}", i + 1))
                .collect::<Vec<_>>()
                .join("; ")
        ))
    };
    let digits: String = a.chars().take_while(char::is_ascii_digit).collect();
    if !digits.is_empty() {
        let rest = a[digits.len()..].trim_start();
        if rest.is_empty() || rest.starts_with(['.', ')']) {
            let n: usize = digits.parse().map_err(|_| refused())?;
            if (1..=shown.len()).contains(&n) {
                let label = rest.trim_start_matches(['.', ')']).trim();
                if label.is_empty()
                    || label.eq_ignore_ascii_case(&shown[n - 1])
                    || short_name_for(mapped[n - 1]).eq_ignore_ascii_case(label)
                {
                    return Ok(mapped[n - 1].to_string());
                }
            }
        }
    }
    for (i, o) in shown.iter().enumerate() {
        if a.eq_ignore_ascii_case(o) || short_name_for(mapped[i]).eq_ignore_ascii_case(a) {
            return Ok(mapped[i].to_string());
        }
    }
    for d in &mapped {
        if a.eq_ignore_ascii_case(d) {
            return Ok((*d).to_string());
        }
    }
    Err(refused())
}

/// The short name of a decision (`Allow once`, `Allow always`, `Reject`).
fn short_name_for(decision: &str) -> &'static str {
    match decision {
        "once" => "Allow once",
        "always" => "Allow always",
        _ => "Reject",
    }
}

/// Where an answer can come from.
const ANSWER_CHANNELS: &[&str] = &["app", "phone", "chat"];

/// Longest `why`, `make_rule` or `outcome` accepted, in bytes.
pub(super) const MAX_WHY_BYTES: usize = 2048;

/// `s` trimmed, or `None` when blank.
pub(super) fn trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Record what was done with an answer.
///
/// The asker (a coordinator, or a client acting for one) says what
/// happened next; the decision moves to `acted` and also arrives as a
/// `decision.acted` event. Recording again replaces the outcome.
#[utoipa::path(
    post,
    path = "/v1/decisions/{id}:act",
    tag = "decisions",
    params(("id" = String, Path, description = "Decision id")),
    request_body = ActOnDecision,
    responses(
        (status = 200, body = Decision, description = "The outcome is recorded"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`conflict`: the decision has no answer yet")
    )
)]
pub async fn act_on_decision(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<ActOnDecision>,
) -> Result<Json<Decision>, ApiError> {
    let Some(outcome) = trimmed(Some(&input.outcome)) else {
        return Err(ApiError::invalid("outcome is empty"));
    };
    if outcome.len() > MAX_WHY_BYTES {
        return Err(ApiError::invalid("outcome must be at most 2048 bytes"));
    }
    Ok(Json(
        db(&state, move |s| s.act_on_decision(&id, &outcome)).await?,
    ))
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn already_answered() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "already_answered",
        "the decision is already answered",
    )
}

/// Who answers when the client names no one: the user running the daemon.
pub(super) fn daemon_user() -> String {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|u| !u.trim().is_empty()))
        .map(|u| u.trim().to_string())
        .unwrap_or_else(|| "local".into())
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TranscriptQuery {
    /// Only entries with `id` greater than this, oldest first. Without it,
    /// the newest `limit` entries.
    pub after: Option<i64>,
    /// At most this many entries (default and maximum 1000).
    pub limit: Option<u32>,
}

impl TranscriptQuery {
    fn bounds(&self) -> (Option<i64>, u32) {
        (self.after, self.limit.unwrap_or(1000).clamp(1, 1000))
    }
}

/// A worker's transcript so far, read from its harness session log. New
/// entries arrive as `worker.transcript` events.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/transcript",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id"), TranscriptQuery),
    responses(
        (status = 200, body = Vec<TranscriptItem>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn task_transcript(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptQuery>,
) -> Result<Json<Vec<TranscriptItem>>, ApiError> {
    let (after, limit) = q.bounds();
    Ok(Json(
        db(&state, move |s| {
            s.get_task(&id)?;
            s.transcript(&TranscriptSource::Task { task_id: id }, after, limit)
        })
        .await?,
    ))
}

/// Whether a worker's transcript can be read, for one that is empty or
/// stands still.
#[utoipa::path(
    get,
    path = "/v1/tasks/{id}/transcript/status",
    tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses(
        (status = 200, body = TranscriptStatus),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn task_transcript_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TranscriptStatus>, ApiError> {
    use crate::transcripts::Reader;
    let availability = db(&state, move |s| {
        let task = s.get_task(&id)?;
        Ok(match task.harness.as_deref().map(Reader::for_harness) {
            Some(None) => TranscriptAvailability::Unsupported,
            // The one reader that says when it fails.
            Some(Some(Reader::OpenCode))
                if s.transcript_unreadable(&TranscriptSource::Task { task_id: id })? =>
            {
                TranscriptAvailability::Unreadable
            }
            _ => TranscriptAvailability::Available,
        })
    })
    .await?;
    Ok(Json(TranscriptStatus { availability }))
}

/// A Project coordinator's conversation so far. The coordinator id is the
/// Project id. New entries arrive as `coordinator.message` events.
#[utoipa::path(
    get,
    path = "/v1/coordinators/{id}/messages",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)"), TranscriptQuery),
    responses(
        (status = 200, body = Vec<TranscriptItem>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn coordinator_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptQuery>,
) -> Result<Json<Vec<TranscriptItem>>, ApiError> {
    let (after, limit) = q.bounds();
    Ok(Json(
        db(&state, move |s| {
            s.get_project(&id)?;
            s.transcript(
                &TranscriptSource::Coordinator { project_id: id },
                after,
                limit,
            )
        })
        .await?,
    ))
}

/// Send a message to a Project's coordinator.
///
/// The coordinator id is the Project id. The daemon records the message
/// (its `message_id`), then types it into the coordinator's live session and
/// adds it to the transcript where it was sent: a `coordinator.message`
/// `user` entry carrying the `message_id`. The harness's own copy of it is
/// not shown again. The reply arrives as later `coordinator.message` events.
///
/// With `queue`, a message sent while the coordinator is working waits as
/// `queued` (202 with `state: queued`) until its turn ends; it can be
/// edited, cancelled or sent at once until then. `coordinator.outbox`
/// events follow it.
///
/// `briefs` adds side chat briefs after the text; the text may be empty
/// then. A draft among them is recorded as sent once the message goes, and
/// stays a draft when it does not.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}/messages",
    tag = "coordinators",
    params(
        ("id" = String, Path, description = "Coordinator id (the Project id)"),
        ("Idempotency-Key" = Option<String>, Header, description = "Any text made up for this message. Sent again with the same key, it is not repeated: the first answer comes back")
    ),
    request_body = CoordinatorMessage,
    responses(
        (status = 202, body = CoordinatorMessageAccepted),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The Project has no workspace yet", body = ErrorBody),
        (status = 502, description = "Typing into the session failed", body = ErrorBody),
        (status = 503, description = "No live coordinator session", body = ErrorBody)
    )
)]
pub async fn send_coordinator_message(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<crate::runtime::DaemonRuntime>>,
    Path(id): Path<String>,
    Json(input): Json<CoordinatorMessage>,
) -> Result<(StatusCode, Json<CoordinatorMessageAccepted>), ApiError> {
    let (text, drafts) = if input.briefs.is_empty() {
        (input.text, Vec::new())
    } else {
        let (briefs, drafts) = super::side_chats::chats(&state)?
            .attach(&id, &input.briefs)
            .await?;
        let text = format!("{}\n\n{briefs}", input.text.trim());
        (text.trim_start().to_string(), drafts)
    };
    chat::validate(&text).map_err(ApiError::invalid)?;
    rt.activity.record_activity();
    if let Some(command) = CoordinatorCommand::from_slash(&text) {
        return run_command(&state, &id, command).await;
    }
    let project_id = id.clone();
    let project = db(&state, move |s| s.get_project(&project_id)).await?;
    if project.workspace_path.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_workspace",
            "the Project has no workspace, so it has no coordinator yet",
        ));
    }
    // Queued only while the coordinator is busy: a message for a quiet one,
    // or one behind nothing, goes in at once.
    let pid = project.id.clone();
    let wait = input.queue
        && db(&state, move |s| {
            Ok(s.coordinator_outbox(&pid)?
                .iter()
                .any(|m| m.state == OutboxState::Queued || m.state == OutboxState::Sending)
                || !crate::outbox::quiet(s, &pid)?
                || crate::coordinator_prompt::waiting(&pid))
        })
        .await?;
    let pid = project.id.clone();
    let state_now = if wait {
        OutboxState::Queued
    } else {
        OutboxState::Sending
    };
    let m = db(&state, move |s| {
        s.new_outbox_message(&pid, &text, state_now)
    })
    .await?;
    if wait {
        briefs_went(&state, drafts, &m).await;
        return Ok((StatusCode::ACCEPTED, Json(accepted(&m))));
    }
    let (m, error) = crate::outbox::deliver(state.store.clone(), state.chat.clone(), m).await?;
    if let Some(e) = error {
        // The sender gets the error and keeps the text; nothing waits.
        let (mid, why) = (m.id.clone(), e.to_string());
        db(&state, move |s| s.abandon_outbox_message(&mid, &why)).await?;
        return Err(chat_error(&id, e));
    }
    briefs_went(&state, drafts, &m).await;
    Ok((StatusCode::ACCEPTED, Json(accepted(&m))))
}

/// Records the drafts message `m` carried as sent. The message went either
/// way, so a failure here is only logged.
async fn briefs_went(state: &AppState, drafts: Vec<SideChatBrief>, m: &OutboxMessage) {
    let Some(chats) = state.side_chats.as_ref().filter(|_| !drafts.is_empty()) else {
        return;
    };
    if let Err(e) = chats.attached(drafts, &m.id).await {
        tracing::warn!(message = %m.id, error = %e, "attached briefs not recorded as sent");
    }
}

fn accepted(m: &OutboxMessage) -> CoordinatorMessageAccepted {
    CoordinatorMessageAccepted {
        coordinator_id: m.coordinator_id.clone(),
        confirmed: m.state == OutboxState::Sent,
        accepted_at: m.created_at.clone(),
        command: None,
        message_id: Some(m.id.clone()),
        state: Some(m.state),
    }
}

fn chat_error(id: &str, e: ChatError) -> ApiError {
    match e {
        ChatError::Unavailable(m) => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "session_unavailable", m)
        }
        ChatError::Failed(m) => {
            tracing::warn!(coordinator = %id, error = %m, "coordinator message not delivered");
            ApiError::new(StatusCode::BAD_GATEWAY, "delivery_failed", m)
        }
    }
}

/// The message `mid` when it was sent to coordinator `id`.
async fn outbox_message_of(
    state: &AppState,
    id: &str,
    mid: &str,
) -> Result<OutboxMessage, ApiError> {
    let mid = mid.to_string();
    let m = db(state, move |s| s.outbox_message(&mid)).await?;
    if m.coordinator_id != id {
        return Err(crate::store::StoreError::NotFound.into());
    }
    Ok(m)
}

/// Messages sent to a coordinator that aren't in its transcript yet:
/// queued, being typed in, or failed. Oldest first.
#[utoipa::path(
    get,
    path = "/v1/coordinators/{id}/outbox",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    responses((status = 200, body = Vec<OutboxMessage>), (status = 404, body = ErrorBody))
)]
pub async fn coordinator_outbox(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<OutboxMessage>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.get_project(&id)?;
            s.coordinator_outbox(&id)
        })
        .await?,
    ))
}

/// Change a queued message's text.
#[utoipa::path(
    patch,
    path = "/v1/coordinators/{id}/messages/{message_id}",
    tag = "coordinators",
    params(
        ("id" = String, Path, description = "Coordinator id (the Project id)"),
        ("message_id" = String, Path, description = "The sent message's id")
    ),
    request_body = EditOutboxMessage,
    responses(
        (status = 200, body = OutboxMessage),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The message is no longer queued", body = ErrorBody)
    )
)]
pub async fn edit_coordinator_message(
    State(state): State<AppState>,
    Path((id, mid)): Path<(String, String)>,
    Json(input): Json<EditOutboxMessage>,
) -> Result<Json<OutboxMessage>, ApiError> {
    chat::validate(&input.text).map_err(ApiError::invalid)?;
    outbox_message_of(&state, &id, &mid).await?;
    Ok(Json(
        db(&state, move |s| s.edit_outbox_message(&mid, &input.text)).await?,
    ))
}

/// Cancel a queued (or failed) message, so it is never typed in.
#[utoipa::path(
    delete,
    path = "/v1/coordinators/{id}/messages/{message_id}",
    tag = "coordinators",
    params(
        ("id" = String, Path, description = "Coordinator id (the Project id)"),
        ("message_id" = String, Path, description = "The sent message's id")
    ),
    responses(
        (status = 200, body = OutboxMessage),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The message was already typed in", body = ErrorBody)
    )
)]
pub async fn cancel_coordinator_message(
    State(state): State<AppState>,
    Path((id, mid)): Path<(String, String)>,
) -> Result<Json<OutboxMessage>, ApiError> {
    outbox_message_of(&state, &id, &mid).await?;
    Ok(Json(
        db(&state, move |s| s.cancel_outbox_message(&mid)).await?,
    ))
}

/// Type a queued message in now, without waiting for the turn to end, or
/// try a failed one again. The custom method
/// `/v1/coordinators/{id}/messages/{message_id}:send`.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}/messages/{message_id}:send",
    tag = "coordinators",
    params(
        ("id" = String, Path, description = "Coordinator id (the Project id)"),
        ("message_id" = String, Path, description = "The sent message's id")
    ),
    responses(
        (status = 200, body = OutboxMessage),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The message is not queued or failed", body = ErrorBody),
        (status = 502, description = "Typing into the session failed", body = ErrorBody),
        (status = 503, description = "No live coordinator session", body = ErrorBody)
    )
)]
pub async fn coordinator_message_action(
    State(state): State<AppState>,
    Path((id, target)): Path<(String, String)>,
) -> Result<Json<OutboxMessage>, ApiError> {
    let Some((mid, "send")) = target.rsplit_once(':') else {
        return Err(crate::store::StoreError::NotFound.into());
    };
    outbox_message_of(&state, &id, mid).await?;
    let mid = mid.to_string();
    let m = db(&state, move |s| s.claim_outbox_message(&mid)).await?;
    let (m, error) = crate::outbox::deliver(state.store.clone(), state.chat.clone(), m).await?;
    match error {
        // It stays in the outbox as failed, to try again or cancel.
        Some(e) => Err(chat_error(&id, e)),
        None => Ok(Json(m)),
    }
}

/// Ask a Project's coordinator for a catch up, a status report or a wrap up.
///
/// The same as sending the command's slash command (`/catchup`, `/status`,
/// `/wrapup`, or firstmate's `/ahoy`, `/bearings`, `/stow`) as a message.
/// The engine types the request into the coordinator's session with the
/// facts it needs: for a catch up, everything notable logged since the
/// user's last message and the open decisions; for a status report, every
/// task's live status and the open decisions. A catch up with no earlier
/// message runs as a status report, and `command` says which ran.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}:run",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    request_body = CoordinatorCommandRequest,
    responses(
        (status = 202, body = CoordinatorMessageAccepted),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The Project has no workspace yet", body = ErrorBody),
        (status = 502, description = "Typing into the session failed", body = ErrorBody),
        (status = 503, description = "No live coordinator session", body = ErrorBody)
    )
)]
pub async fn run_coordinator_command(
    State(state): State<AppState>,
    Path(target): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    body: Bytes,
) -> Result<axum::response::Response, ApiError> {
    let id = match target.rsplit_once(':') {
        Some((id, "run")) => id,
        Some((id, "compact")) => {
            return compact_coordinator(State(state), Path(id.to_string()))
                .await
                .map(IntoResponse::into_response)
        }
        Some((id, "interrupt")) => {
            return interrupt_coordinator(State(state), Path(id.to_string()))
                .await
                .map(IntoResponse::into_response)
        }
        Some((id, "restart")) => {
            return restart_coordinator(State(state), Path(id.to_string()), person)
                .await
                .map(IntoResponse::into_response)
        }
        _ => {
            return Err(ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "use POST /v1/coordinators/{id}:run, :compact, :interrupt or :restart",
            ))
        }
    };
    let input: CoordinatorCommandRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::invalid(format!("invalid command: {e}")))?;
    run_command(&state, id, input.command)
        .await
        .map(IntoResponse::into_response)
}

/// A Project coordinator's harness, model and effort, how full its context
/// is, and when its conversation is compacted.
///
/// The context is the input of its last turn's last model call, read from
/// its session log; it is unknown before the first turn and after a
/// compaction until the next turn ends. `window_tokens` is absent when
/// Quark does not know the model's window.
#[utoipa::path(
    get,
    path = "/v1/coordinators/{id}/context",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    responses(
        (status = 200, body = quark_systems::CoordinatorContext),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn coordinator_context(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<quark_systems::CoordinatorContext>, ApiError> {
    let compactor = state.compaction.clone();
    Ok(Json(
        db(&state, move |s| {
            let project = s.get_project(&id)?;
            compactor.context(s, &project)
        })
        .await?,
    ))
}

/// Whether `agent` can run a coordinator, and its pool has accounts.
pub(super) async fn check_coordinator_agent(
    state: &AppState,
    agent: &quark_systems::AgentConfig,
) -> Result<(), ApiError> {
    let check = state.harnesses.validate(agent, AgentRole::Coordinator);
    if !check.valid {
        let msgs: Vec<_> = check.errors.into_iter().map(|e| e.message).collect();
        return Err(ApiError::invalid(format!(
            "agent_config: {}",
            msgs.join("; ")
        )));
    }
    if let Some(pool) = &agent.pool {
        let accounts = state.accounts.list().await?;
        if !accounts
            .iter()
            .any(|a| a.harness == agent.harness && a.pools.contains(pool))
        {
            return Err(ApiError::invalid(format!(
                "agent_config: pool `{pool}` has no {} accounts",
                agent.harness
            )));
        }
    }
    Ok(())
}

/// Change a Project coordinator's harness, model, effort or pool.
///
/// Starts a switch and answers at once; `GET /v1/coordinators/{id}/context`
/// shows how far it got under `switch`. On the same harness the coordinator
/// continues its conversation with the new agent (`resume`). On another
/// harness the old coordinator first writes a handoff brief, then the new
/// one starts fresh with it (`handoff`). A new agent that does not start
/// puts the old one back. See `docs/engine/coordinator-switch.md`.
#[utoipa::path(
    put,
    path = "/v1/coordinators/{id}/agent",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    request_body = quark_systems::AgentConfig,
    responses(
        (status = 202, body = quark_systems::CoordinatorSwitch),
        (status = 400, description = "The agent cannot run a coordinator, or is the one it runs", body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "A switch is under way, or the Project has no running coordinator", body = ErrorBody)
    )
)]
pub async fn switch_coordinator_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
    Json(mut to): Json<quark_systems::AgentConfig>,
) -> Result<(StatusCode, Json<quark_systems::CoordinatorSwitch>), ApiError> {
    use crate::coordinator_http::{Wiring, COORDINATOR_HARNESSES};
    if !state.engine.switches_coordinators() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "unsupported",
            "only the native engine can change a coordinator's agent",
        ));
    }
    // Blank model or effort means the harness's default.
    to.model = to.model.filter(|m| !m.trim().is_empty());
    to.effort = to.effort.filter(|e| !e.trim().is_empty());
    to.pool = to.pool.filter(|p| !p.trim().is_empty());
    check_coordinator_agent(&state, &to).await?;
    let harness = |name: &str| state.harnesses.resolve(name).map(|h| h.id().to_string());
    let to_harness = harness(&to.harness);
    if to_harness
        .as_deref()
        .and_then(Wiring::for_harness)
        .is_none()
    {
        return Err(ApiError::invalid(format!(
            "the native coordinator runs on {} only so far \
             (its tools and turn-end hook are wired for them alone), not {}",
            COORDINATOR_HARNESSES.join(", "),
            to.harness
        )));
    }
    let pid = id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    if project.status != ProjectStatus::Ready || project.workspace_path.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_ready",
            "the Project has no running coordinator to switch",
        ));
    }
    let same = project
        .agent_config
        .as_ref()
        .is_some_and(|a| harness(&a.harness) == to_harness);
    let kind = if same {
        quark_systems::SwitchKind::Resume
    } else {
        quark_systems::SwitchKind::Handoff
    };
    let start_id = note_coordinator_generation_start(
        &state,
        &id,
        quark_systems::GenerationCause::Relaunch,
        person,
        true,
    )
    .await;
    let switch = db(&state, move |s| {
        s.start_switch(&id, &to, kind, start_id.as_deref())
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(switch)))
}

/// Restart a Project coordinator in the same conversation.
///
/// Served as `POST /v1/coordinators/{id}:restart`, with no body. Starts a
/// `resume` switch to the agent the coordinator already runs: its session
/// is closed and started again with the harness's resume, and told why.
/// For a session that stopped taking input. Answers at once; `GET
/// /v1/coordinators/{id}/context` shows how far it got under `switch`.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}:restart",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    responses(
        (status = 202, body = quark_systems::CoordinatorSwitch),
        (status = 404, body = ErrorBody),
        (status = 409, description = "A switch is under way, or the Project has no running coordinator", body = ErrorBody)
    )
)]
pub async fn restart_coordinator(
    State(state): State<AppState>,
    Path(id): Path<String>,
    person: Option<axum::Extension<crate::person::Person>>,
) -> Result<(StatusCode, Json<quark_systems::CoordinatorSwitch>), ApiError> {
    if !state.engine.switches_coordinators() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "unsupported",
            "only the native engine can restart a coordinator",
        ));
    }
    let pid = id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    if project.status != ProjectStatus::Ready || project.workspace_path.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_ready",
            "the Project has no running coordinator to restart",
        ));
    }
    let start_id = note_coordinator_generation_start(
        &state,
        &id,
        quark_systems::GenerationCause::Relaunch,
        person,
        true,
    )
    .await;
    let switch = db(&state, move |s| s.restart_switch(&id, start_id.as_deref())).await?;
    Ok((StatusCode::ACCEPTED, Json(switch)))
}

/// Compact a Project coordinator's conversation now.
///
/// Served as `POST /v1/coordinators/{id}:compact`, with no body. Types the
/// harness's `/compact` into the coordinator's session, with what the
/// summary must keep where the harness takes instructions (Codex and Kiro
/// do not), and answers at once: the compaction shows in the conversation
/// when the session log records it, and the command is typed once more if
/// it does not. No wrap up comes first; ask for one before when the
/// conversation holds something unsaved.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}:compact",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    responses(
        (status = 202, body = CoordinatorMessageAccepted),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The Project has no workspace yet", body = ErrorBody)
    )
)]
pub async fn compact_coordinator(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<CoordinatorMessageAccepted>), ApiError> {
    use crate::coordinator_commands::CommandError;
    match crate::compaction::compact_now(
        state.compaction.clone(),
        state.store.clone(),
        state.chat.clone(),
        id.clone(),
    )
    .await
    {
        Ok(()) => {}
        Err(CommandError::Store(e)) => return Err(e.into()),
        Err(CommandError::NoWorkspace) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "no_workspace",
                CommandError::NoWorkspace.to_string(),
            ))
        }
        Err(CommandError::Chat(e)) => return Err(ApiError::internal(e.to_string())),
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(CoordinatorMessageAccepted {
            coordinator_id: id,
            confirmed: false,
            accepted_at: crate::now_rfc3339(),
            command: None,
            message_id: None,
            state: None,
        }),
    ))
}

/// Stop what a Project coordinator is doing.
///
/// Served as `POST /v1/coordinators/{id}:interrupt`, with no body. Presses
/// the harness's interrupt key in the coordinator's session and closes its
/// open turn, so what woke it is not delivered again. The session keeps
/// running and reads the next message.
#[utoipa::path(
    post,
    path = "/v1/coordinators/{id}:interrupt",
    tag = "coordinators",
    params(("id" = String, Path, description = "Coordinator id (the Project id)")),
    responses(
        (status = 202, body = CoordinatorMessageAccepted),
        (status = 404, body = ErrorBody),
        (status = 409, description = "The Project has no workspace yet", body = ErrorBody),
        (status = 502, description = "Pressing the key failed", body = ErrorBody),
        (status = 503, description = "No live coordinator session", body = ErrorBody)
    )
)]
pub async fn interrupt_coordinator(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<CoordinatorMessageAccepted>), ApiError> {
    let store = state.store.clone();
    let pid = id.clone();
    let project = tokio::task::spawn_blocking(move || store.get_project(&pid))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
    let Some(root) = project.workspace_path else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_workspace",
            "the Project has no workspace, so it has no coordinator yet",
        ));
    };
    let ws = WorkspaceRef {
        project_id: project.id,
        root: PathBuf::from(root),
    };
    match state.chat.interrupt(&ws).await {
        Ok(()) => {}
        Err(ChatError::Unavailable(m)) => {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_unavailable",
                m,
            ))
        }
        Err(ChatError::Failed(m)) => {
            tracing::warn!(coordinator = %id, error = %m, "coordinator not interrupted");
            return Err(ApiError::new(StatusCode::BAD_GATEWAY, "delivery_failed", m));
        }
    }
    if let Some(coordinator) = &state.coordinator {
        let project = quark_core::ProjectId::new(id.as_str());
        if let Err(e) = coordinator.turn_stopped(&project).await {
            tracing::warn!(coordinator = %id, error = %e, "could not close the stopped turn");
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(CoordinatorMessageAccepted {
            coordinator_id: id,
            confirmed: true,
            accepted_at: crate::now_rfc3339(),
            command: None,
            message_id: None,
            state: None,
        }),
    ))
}

async fn run_command(
    state: &AppState,
    id: &str,
    command: CoordinatorCommand,
) -> Result<(StatusCode, Json<CoordinatorMessageAccepted>), ApiError> {
    use crate::coordinator_commands::{run, Asked, CommandError};
    let ran = run(
        &state.store,
        &state.events,
        state.chat.as_ref(),
        id,
        command,
        Asked::User,
    )
    .await;
    let (command, delivery) = match ran {
        Ok(r) => r,
        Err(CommandError::Store(e)) => return Err(e.into()),
        Err(CommandError::NoWorkspace) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "no_workspace",
                CommandError::NoWorkspace.to_string(),
            ))
        }
        Err(CommandError::Chat(ChatError::Unavailable(m))) => {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_unavailable",
                m,
            ))
        }
        Err(CommandError::Chat(ChatError::Failed(m))) => {
            tracing::warn!(coordinator = %id, error = %m, "coordinator command not delivered");
            return Err(ApiError::new(StatusCode::BAD_GATEWAY, "delivery_failed", m));
        }
    };
    Ok((
        StatusCode::ACCEPTED,
        Json(CoordinatorMessageAccepted {
            coordinator_id: id.to_string(),
            confirmed: delivery == Delivery::Confirmed,
            accepted_at: crate::now_rfc3339(),
            command: Some(command),
            message_id: None,
            state: None,
        }),
    ))
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        health,
        list_projects,
        create_project,
        get_project,
        update_project,
        provision_project,
        list_tasks,
        list_agent_generations,
        get_task,
        send_task_message,
        list_task_messages,
        withdraw_task_message,
        cancel_task,
        interrupt_task,
        wake_task,
        relaunch_task,
        list_task_events,
        list_task_dispatch,
        get_task_brief,
        get_task_changes,
        get_task_diff,
        list_decisions,
        answer_decision,
        act_on_decision,
        task_transcript,
        task_transcript_status,
        coordinator_messages,
        send_coordinator_message,
        coordinator_outbox,
        edit_coordinator_message,
        cancel_coordinator_message,
        coordinator_message_action,
        run_coordinator_command,
        coordinator_context,
        compact_coordinator,
        interrupt_coordinator,
        restart_coordinator,
        switch_coordinator_agent
    ),
    components(schemas(
        quark_systems::TaskState,
        quark_systems::TaskKind,
        quark_systems::TaskDelivery,
        quark_systems::DispatchBrief,
        quark_systems::TaskEvent,
        quark_systems::FileChangeStatus,
        quark_systems::DecisionState,
        quark_systems::ProjectStatus,
        quark_systems::DeliveryPolicy,
        quark_systems::DispatchPreset,
        quark_systems::TranscriptEntry,
        quark_systems::TranscriptRole,
        quark_systems::CompactionInfo,
        quark_systems::CompactionTrigger,
        quark_systems::ToolInfo,
        quark_systems::ToolKind,
        quark_systems::ToolDiffLine,
        quark_systems::ToolDiffLineKind,
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, patch, post, put};
    axum::Router::new()
        .route("/v1/health", get(health))
        .route("/v1/projects", get(list_projects).post(create_project))
        // POST serves the custom methods `/v1/projects/{id}:provision`,
        // `:archive` and `:unarchive`.
        .route(
            "/v1/projects/{id}",
            get(get_project)
                .patch(update_project)
                .post(project_action)
                .delete(super::lifecycle::delete_project),
        )
        .route("/v1/projects/{id}/tasks", get(list_tasks))
        .route("/v1/projects/{id}/agents", get(list_agent_generations))
        // POST serves the custom methods `/v1/tasks/{id}:cancel`,
        // `:relaunch` and `:clear`; the router allows one parameter per
        // segment.
        .route("/v1/tasks/{id}", get(get_task).post(task_action))
        .route(
            "/v1/tasks/{id}/messages",
            get(list_task_messages).post(send_task_message),
        )
        .route(
            "/v1/tasks/{id}/messages/{message}",
            axum::routing::delete(withdraw_task_message),
        )
        .route("/v1/tasks/{id}/transcript", get(task_transcript))
        .route(
            "/v1/tasks/{id}/transcript/status",
            get(task_transcript_status),
        )
        .route("/v1/tasks/{id}/events", get(list_task_events))
        .route("/v1/tasks/{id}/dispatch", get(list_task_dispatch))
        .route("/v1/tasks/{id}/brief", get(get_task_brief))
        .route("/v1/tasks/{id}/changes", get(get_task_changes))
        .route("/v1/tasks/{id}/diff", get(get_task_diff))
        .route("/v1/decisions", get(list_decisions))
        // POST serves the custom methods `/v1/decisions/{id}:answer` and `:act`.
        .route(
            "/v1/decisions/{id}",
            get(super::decisions::get_decision).post(decision_action),
        )
        .route(
            "/v1/coordinators/{id}/messages",
            get(coordinator_messages).post(send_coordinator_message),
        )
        .route("/v1/coordinators/{id}/outbox", get(coordinator_outbox))
        // POST serves the custom method `…/messages/{message_id}:send`.
        .route(
            "/v1/coordinators/{id}/messages/{message_id}",
            patch(edit_coordinator_message)
                .delete(cancel_coordinator_message)
                .post(coordinator_message_action),
        )
        .route("/v1/coordinators/{id}/context", get(coordinator_context))
        .route("/v1/coordinators/{id}/agent", put(switch_coordinator_agent))
        // POST serves the custom methods `/v1/coordinators/{id}:run` and
        // `:compact`.
        .route("/v1/coordinators/{id}", post(run_coordinator_command))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::{Decision, DecisionBrief, DecisionOption};

    fn framed(labels: &[&str]) -> Decision {
        Decision {
            brief: DecisionBrief {
                options: labels
                    .iter()
                    .map(|l| DecisionOption {
                        label: (*l).into(),
                        consequence: None,
                    })
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn an_oidc_or_declared_person_with_the_owners_id_is_not_the_owner() {
        let owner = Some(crate::store::ProjectOwner::from_github(
            "https://cp.example",
            "usr_1",
            Some("Ada"),
            "1",
            "ada",
        ));
        let person = |issuer: &str, proof: crate::person::Proof| crate::person::Person {
            issuer: issuer.into(),
            subject: "usr_1".into(),
            name: None,
            email: None,
            proof,
        };
        assert!(is_owner(
            owner.clone(),
            &person("https://cp.example", crate::person::Proof::QuarkCloud),
            Some("https://cp.example")
        ));
        assert!(!is_owner(
            owner.clone(),
            &person("https://id.example", crate::person::Proof::Oidc),
            Some("https://cp.example")
        ));
        assert!(!is_owner(
            owner.clone(),
            &person("https://cp.example", crate::person::Proof::Declared),
            Some("https://cp.example")
        ));
        assert!(!is_owner(
            None,
            &person("https://cp.example", crate::person::Proof::QuarkCloud),
            Some("https://cp.example")
        ));
    }

    #[test]
    fn a_rewritten_permission_question_sends_the_decision_name_not_a_position() {
        // The original prompt offered Allow once (1), Allow always (2),
        // Reject (3). The coordinator rewrote it with Reject first.
        // Picking "Reject" must reach OpenCode as `reject`, never as the
        // rewritten position 1, which the supervisor would read as
        // "Allow once" in the original list.
        let d = framed(&["Reject", "Allow once"]);
        assert_eq!(permission_engine_answer(&d, "1").unwrap(), "reject");
        assert_eq!(permission_engine_answer(&d, "Reject").unwrap(), "reject");
        assert_eq!(permission_engine_answer(&d, "1. Reject").unwrap(), "reject");
        assert_eq!(permission_engine_answer(&d, "Allow once").unwrap(), "once");
        assert_eq!(permission_engine_answer(&d, "2").unwrap(), "once");
        // The rewritten list dropped `always`, so it is not offered.
        assert!(permission_engine_answer(&d, "always").is_err());
    }

    #[test]
    fn a_permission_relay_sends_only_the_chosen_name() {
        let d = framed(&["Allow once", "Allow always", "Reject"]);
        for (answer, want) in [
            ("1", "once"),
            ("2.", "always"),
            ("1. Allow once", "once"),
            ("Allow once", "once"),
            ("allow always", "always"),
            ("Reject", "reject"),
            ("once", "once"),
            ("always", "always"),
            ("reject", "reject"),
            ("\"Allow once.\"", "once"),
        ] {
            assert_eq!(
                permission_engine_answer(&d, answer).unwrap(),
                want,
                "{answer}"
            );
        }
        // No `always` in the options: it is refused, as is a sentence.
        let no_save = framed(&["Allow once", "Reject"]);
        assert_eq!(permission_engine_answer(&no_save, "2").unwrap(), "reject");
        assert!(permission_engine_answer(&no_save, "always").is_err());
        assert!(permission_engine_answer(&no_save, "2. Allow always").is_err());
        // Renamed with an annotation, and reordered: the name, not the
        // position, is sent.
        let renamed = framed(&["Reject (recommended)", "Allow once — reads .env this time"]);
        assert_eq!(permission_engine_answer(&renamed, "1").unwrap(), "reject");
        assert_eq!(
            permission_engine_answer(&renamed, "2. Allow once").unwrap(),
            "once"
        );
        // Duplicated, extra or unmappable shown options are refused.
        for bad in [
            vec!["Reject", "Reject"],
            vec!["Allow once", "Yes please", "Reject"],
            vec!["Allow once is not safe: reject", "Reject"],
        ] {
            let d = framed(&bad);
            assert!(
                permission_engine_answer(&d, "1").is_err(),
                "{bad:?} must be refused"
            );
        }
        for refused in [
            "allow",
            "They answered: Allow once",
            "I won't allow once",
            "Should I allow once?",
            "Do not allow always",
            "1. Reject",
            "4",
        ] {
            let err = permission_engine_answer(&d, refused).unwrap_err();
            assert!(
                err.message().contains("1. Allow once"),
                "{refused}: {}",
                err.message()
            );
        }
    }
}
