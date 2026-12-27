//! Beads: the Project's Beads database (`crate::beads`), its issues and
//! memories, and the New issue side chat in which the coordinator drafts
//! beads before any exist.

use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    AcceptIssueDraft, ArchivedMemory, BeadsMemory, BeadsState, BeadsStatus, DraftMessage,
    DraftRole, DraftText, ErrorBody, Issue, IssueDetail, IssueDraft, IssueDraftState, IssueLink,
    IssueMigration, IssueMigrationReport, IssuePatch, IssueProviderKind, IssueRelabel,
    IssueRelabelReport, IssueTracking, IssueTrackingStatus, MemoryArchiveReason, MemoryMap,
    NewIssue, NewIssueComment, SyncDirection, SyncRule, TrackerHealth, UpdateMemoryDetails,
    WriteIssueDraft, WriteSyncRules,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::beads::{validate_drafts, BeadsError};
use crate::chat::MAX_MESSAGE_BYTES;
use crate::engine::WorkspaceRef;
use crate::issues::{create_one, Authorship, IssueError, Issues};

impl From<BeadsError> for ApiError {
    fn from(e: BeadsError) -> Self {
        let message = e.to_string();
        match e {
            BeadsError::Missing => ApiError::new(StatusCode::CONFLICT, "no_beads", message),
            BeadsError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "beads_unavailable",
                message,
            ),
            BeadsError::Bd { .. } => {
                ApiError::new(StatusCode::BAD_GATEWAY, "beads_failed", message)
            }
            BeadsError::NotFound(_) => ApiError::new(StatusCode::NOT_FOUND, "not_found", message),
            BeadsError::Invalid(m) => ApiError::invalid(m),
        }
    }
}

impl From<IssueError> for ApiError {
    fn from(e: IssueError) -> Self {
        let message = e.to_string();
        match e {
            IssueError::Missing(_) => ApiError::new(StatusCode::CONFLICT, "no_beads", message),
            IssueError::Unavailable(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "issues_unavailable",
                message,
            ),
            IssueError::Failed(_) => {
                ApiError::new(StatusCode::BAD_GATEWAY, "issues_failed", message)
            }
            IssueError::NotFound(_) => ApiError::new(StatusCode::NOT_FOUND, "not_found", message),
            IssueError::Invalid(m) => ApiError::invalid(m),
        }
    }
}

/// Where the Project's issues are read and written.
pub(super) fn issues(state: &AppState) -> Issues {
    Issues::new(
        state.beads.clone(),
        state.store.clone(),
        state.layout.home.clone(),
    )
    .with_credentials(state.accounts.credentials().clone())
}

/// The Project, or 404.
async fn project(state: &AppState, id: &str) -> Result<quark_systems::Project, ApiError> {
    let id = id.to_string();
    db(state, move |s| s.get_project(&id)).await
}

/// The Project's Beads database.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/beads",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = BeadsStatus), (status = 404, body = ErrorBody))
)]
pub async fn get_beads(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<BeadsStatus>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(state.beads.status(&state.layout.home, &id).await))
}

/// Create the Project's Beads database in server mode.
///
/// Projects get one when they are created and at daemon start, so this
/// retries a failed or unavailable setup. The database lives under Quark's
/// home, outside every repo. Returns at once with `setting_up`; progress and the outcome arrive as
/// `beads.status` events. A Project that already has one gets its status.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/beads:setup",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = BeadsStatus), (status = 404, body = ErrorBody))
)]
pub async fn setup_beads(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<BeadsStatus>, ApiError> {
    let p = project(&state, &id).await?;
    Ok(Json(
        state
            .beads
            .start_setup(state.store.clone(), state.layout.home.clone(), p)
            .await,
    ))
}

/// Run the Project's enabled sync rules now.
///
/// Each rule pulls its tracker's issues, pushes its own issues, or both;
/// decisions never leave Beads. Uses `GITHUB_TOKEN`, else the token `gh` is
/// signed in with. Each rule's outcome is kept on the rule, and the run's
/// as `last_sync`, failed or not.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/beads:sync",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = BeadsStatus, description = "Synced, or `last_sync` says why not"),
        (status = 400, body = ErrorBody, description = "No sync rule is turned on"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn sync_beads(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<BeadsStatus>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(
        state
            .beads
            .sync(&state.store, &state.layout.home, &id)
            .await?,
    ))
}

/// Replace the Project's sync rules: which trackers its Beads database
/// syncs with, which way, and which issues each one carries.
///
/// An empty list turns sync off, as it is for a new Project. Answers with
/// the database's status, rules included, and sends it as `beads.status`.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/beads/sync-rules",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = WriteSyncRules,
    responses(
        (status = 200, body = BeadsStatus),
        (status = 400, body = ErrorBody, description = "A rule is not valid"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn put_sync_rules(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<WriteSyncRules>,
) -> Result<Json<BeadsStatus>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(
        state
            .beads
            .set_sync_rules(&state.store, &state.layout.home, &id, body.rules)
            .await?,
    ))
}

#[derive(Debug, Clone, Copy, Default, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueFilter {
    /// Open, with nothing it waits for still open.
    Ready,
    InProgress,
    /// Waiting for an open issue, or marked blocked.
    Blocked,
    Closed,
    /// Everything not closed.
    Open,
    #[default]
    All,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct IssueQuery {
    /// Default `all`.
    #[param(inline)]
    pub filter: Option<IssueFilter>,
}

fn keep(filter: IssueFilter, i: &Issue) -> bool {
    match filter {
        IssueFilter::Ready => i.ready,
        IssueFilter::InProgress => i.status == "in_progress",
        IssueFilter::Blocked => i.blocked && i.status != "closed",
        IssueFilter::Closed => i.status == "closed",
        IssueFilter::Open => i.status != "closed",
        IssueFilter::All => true,
    }
}

/// The Project's issues: open ones first, then by priority, newest first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/issues",
    tag = "beads",
    params(("id" = String, Path, description = "Project id"), IssueQuery),
    responses(
        (status = 200, body = Vec<Issue>),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn list_issues(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<IssueQuery>,
) -> Result<Json<Vec<Issue>>, ApiError> {
    project(&state, &id).await?;
    let filter = q.filter.unwrap_or_default();
    let issues = issues(&state);
    let provider = issues.provider(&id);
    let mut all = provider.list().await?;
    // Decisions stay in Beads whichever tracker holds the issues.
    if provider.kind() != IssueProviderKind::Builtin {
        if let Ok(beads) = issues.builtin(&id).list().await {
            all.extend(
                beads
                    .into_iter()
                    .filter(|i| i.issue_type == "decision" || i.issue_type == "gate"),
            );
        }
    }
    Ok(Json(all.into_iter().filter(|i| keep(filter, i)).collect()))
}

/// One issue with what blocks it, what it blocks, its links and comments.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/issues/{issue_id}",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("issue_id" = String, Path, description = "Bead id, e.g. `qk-44`")
    ),
    responses(
        (status = 200, body = IssueDetail),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn get_issue(
    State(state): State<AppState>,
    Path((id, issue)): Path<(String, String)>,
) -> Result<Json<IssueDetail>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(issues(&state).provider(&id).get(&issue).await?))
}

/// Where the Project keeps its issues: built in (its Beads database) or
/// one external tracker.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/issue-tracking",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = IssueTrackingStatus), (status = 404, body = ErrorBody))
)]
pub async fn get_issue_tracking(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<IssueTrackingStatus>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(IssueTrackingStatus {
        tracking: issues(&state).tracking(&id),
        health: None,
    }))
}

/// Set where the Project keeps its issues. The tracker is checked first.
/// Moving to another tracker while the current one still holds open
/// issues is refused (`issues_to_move`): those issues have to move with a
/// migration, so nothing is left behind.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/issue-tracking",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = IssueTracking,
    responses(
        (status = 200, body = IssueTrackingStatus),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`issues_to_move`: the current tracker has open issues"),
        (status = 503, body = ErrorBody, description = "`issues_unavailable`: the tracker cannot be used")
    )
)]
pub async fn put_issue_tracking(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(wanted): Json<IssueTracking>,
) -> Result<Json<IssueTrackingStatus>, ApiError> {
    project(&state, &id).await?;
    wanted.validate().map_err(ApiError::invalid)?;
    let wanted = wanted.normalized();
    let issues = issues(&state);
    let current = issues.tracking(&id);
    if current == wanted {
        return get_issue_tracking(State(state), Path(id)).await;
    }
    // Other settings for the same tracker (a status mapping) move nothing.
    let open = if current.same_place(&wanted) {
        0
    } else {
        match issues.provider(&id).list().await {
            Ok(all) => all
                .iter()
                .filter(|i| {
                    i.status != "closed" && i.issue_type != "decision" && i.issue_type != "gate"
                })
                .count(),
            // A built-in Project without its Beads database has nothing to move.
            Err(IssueError::Missing(_)) if current.is_builtin() => 0,
            Err(e) => return Err(e.into()),
        }
    };
    if open > 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "issues_to_move",
            format!("the Project's current tracker has {open} open issues; move them with a migration first"),
        ));
    }
    let message = issues.check(&id, &wanted).await?;
    {
        let (pid, t) = (id.clone(), wanted.clone());
        db(&state, move |s| s.set_issue_tracking(&pid, &t)).await?;
    }
    changed_issues(&state, &id);
    Ok(Json(IssueTrackingStatus {
        tracking: wanted,
        health: Some(TrackerHealth {
            ok: true,
            message,
            checked_at: crate::now_rfc3339(),
        }),
    }))
}

/// Check whether Quark can use the Project's tracker now.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issue-tracking:check",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = IssueTrackingStatus), (status = 404, body = ErrorBody))
)]
pub async fn check_issue_tracking(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<IssueTrackingStatus>, ApiError> {
    project(&state, &id).await?;
    let issues = issues(&state);
    let tracking = issues.tracking(&id);
    let (ok, message) = match issues.check(&id, &tracking).await {
        Ok(m) => (true, m),
        Err(e) => (false, e.to_string()),
    };
    Ok(Json(IssueTrackingStatus {
        tracking,
        health: Some(TrackerHealth {
            ok,
            message,
            checked_at: crate::now_rfc3339(),
        }),
    }))
}

/// Move the Project's open issues to another tracker, once, and switch to
/// it. Built in → GitHub closes each bead with "Moved to <url>"; GitHub →
/// built in leaves the GitHub issues open unless `close_source`. Tasks
/// linked to a moved issue follow it. Decisions stay in Beads. Safe to run
/// again after a failure; `dry_run` only reports.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issue-tracking:migrate",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = IssueMigration,
    responses(
        (status = 200, body = IssueMigrationReport),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "`issues_failed`: the tracker refused a write; run it again"),
        (status = 503, body = ErrorBody, description = "`issues_unavailable`: the tracker cannot be used")
    )
)]
pub async fn migrate_issue_tracking(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(m): Json<IssueMigration>,
) -> Result<Json<IssueMigrationReport>, ApiError> {
    project(&state, &id).await?;
    let report = issues(&state).migrate(&id, &m).await?;
    if !report.dry_run {
        changed_issues(&state, &id);
    }
    Ok(Json(report))
}

/// Puts the issue labels in the Project's GitHub repository in Quark's
/// current scheme: GitHub's own `bug` and `enhancement`, single-name
/// labels for the rest; old-form labels (`type::feature`,
/// `status:in-progress`…) are replaced and then deleted.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issue-tracking:relabel",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = IssueRelabel,
    responses(
        (status = 200, body = IssueRelabelReport),
        (status = 400, body = ErrorBody, description = "The Project doesn't keep its issues in GitHub Issues"),
        (status = 404, body = ErrorBody),
        (status = 502, body = ErrorBody, description = "`issues_failed`: GitHub refused a write; run it again"),
        (status = 503, body = ErrorBody, description = "`issues_unavailable`: GitHub cannot be used")
    )
)]
pub async fn relabel_issue_tracking(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(r): Json<IssueRelabel>,
) -> Result<Json<IssueRelabelReport>, ApiError> {
    project(&state, &id).await?;
    let report = issues(&state).relabel(&id, r.dry_run).await?;
    if !report.dry_run && !report.issues.is_empty() {
        changed_issues(&state, &id);
    }
    Ok(Json(report))
}

/// Tells clients to read the Project's issues again.
fn changed_issues(state: &AppState, project_id: &str) {
    let payload = serde_json::to_value(quark_systems::BeadsChanged {
        project_id: project_id.to_string(),
        issue_id: None,
        op: "tracking".into(),
    })
    .unwrap_or_default();
    if let Err(e) = state.store.emit(
        Some(project_id),
        quark_systems::EventType::BeadsChanged,
        payload,
    ) {
        tracing::warn!(error = %e, "recording a beads.changed event failed");
    }
}

/// Who a person's write in the app is recorded as: the Project's owner,
/// when it has one, else the tracker's own credential.
pub(super) fn by_person(state: &AppState, project_id: &str) -> Authorship {
    Authorship::person(issues(state).owner(project_id))
}

/// File a new issue.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issues",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = NewIssue,
    responses(
        (status = 201, body = IssueDetail),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn create_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(new): Json<NewIssue>,
) -> Result<(StatusCode, Json<IssueDetail>), ApiError> {
    project(&state, &id).await?;
    validate_drafts(&[crate::issues::draft_of(&new)]).map_err(ApiError::invalid)?;
    let provider = issues(&state).provider(&id);
    let issue = create_one(provider.as_ref(), &new, &by_person(&state, &id)).await?;
    Ok((StatusCode::CREATED, Json(provider.get(&issue).await?)))
}

/// Change an issue: its fields, its status, a comment, or close it with a
/// reason.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/issues/{issue_id}",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("issue_id" = String, Path, description = "Issue id, e.g. `qk-44`")
    ),
    request_body = IssuePatch,
    responses(
        (status = 200, body = IssueDetail),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn update_issue(
    State(state): State<AppState>,
    Path((id, issue)): Path<(String, String)>,
    Json(patch): Json<IssuePatch>,
) -> Result<Json<IssueDetail>, ApiError> {
    project(&state, &id).await?;
    crate::beads::validate_patch(&patch).map_err(ApiError::invalid)?;
    let provider = issues(&state).provider(&id);
    provider.get(&issue).await?;
    provider
        .update(&issue, &patch, &by_person(&state, &id))
        .await?;
    Ok(Json(provider.get(&issue).await?))
}

/// Comment on an issue.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issues/{issue_id}/comments",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("issue_id" = String, Path, description = "Issue id")
    ),
    request_body = NewIssueComment,
    responses(
        (status = 200, body = IssueDetail),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn comment_issue(
    State(state): State<AppState>,
    Path((id, issue)): Path<(String, String)>,
    Json(c): Json<NewIssueComment>,
) -> Result<Json<IssueDetail>, ApiError> {
    let patch = IssuePatch {
        comment: Some(c.text),
        ..Default::default()
    };
    update_issue(State(state), Path((id, issue)), Json(patch)).await
}

/// Link an issue to another: it waits for it, it is its parent, or they
/// are related.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issues/{issue_id}/links",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("issue_id" = String, Path, description = "Issue id")
    ),
    request_body = IssueLink,
    responses(
        (status = 200, body = IssueDetail),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn link_issue(
    State(state): State<AppState>,
    Path((id, issue)): Path<(String, String)>,
    Json(link): Json<IssueLink>,
) -> Result<Json<IssueDetail>, ApiError> {
    project(&state, &id).await?;
    let provider = issues(&state).provider(&id);
    provider.get(&issue).await?;
    provider.get(link.to.trim()).await?;
    provider.link(&issue, link.kind, link.to.trim()).await?;
    Ok(Json(provider.get(&issue).await?))
}

/// Remove the link from an issue to another.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/issues/{issue_id}/links/{to}",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("issue_id" = String, Path, description = "Issue id"),
        ("to" = String, Path, description = "The linked issue's id")
    ),
    responses(
        (status = 200, body = IssueDetail),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn unlink_issue(
    State(state): State<AppState>,
    Path((id, issue, to)): Path<(String, String, String)>,
) -> Result<Json<IssueDetail>, ApiError> {
    project(&state, &id).await?;
    let provider = issues(&state).provider(&id);
    provider.unlink(&issue, &to).await?;
    Ok(Json(provider.get(&issue).await?))
}

/// The Project's Beads memories, which `bd prime` gives every agent.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/beads/memories",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Vec<BeadsMemory>),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn list_memories(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<BeadsMemory>>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(
        state
            .beads
            .memories(&state.store, &state.layout.home, &id)
            .await?,
    ))
}

/// Forget one of the Project's Beads memories.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/beads/memories/{key}",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("key" = String, Path, description = "Memory key")
    ),
    responses(
        (status = 204),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn forget_memory(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    project(&state, &id).await?;
    crate::memory_book::put_away(
        &state.beads,
        &state.store,
        &state.layout.home,
        &id,
        &key,
        MemoryArchiveReason::Forgotten,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Correct what Quark takes one of the Project's memories to be: its kind,
/// which decides how fast it fades, and its topic.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/beads/memories/{key}",
    tag = "beads",
    params(
        ("id" = String, Path, description = "Project id"),
        ("key" = String, Path, description = "Memory key")
    ),
    request_body = UpdateMemoryDetails,
    responses(
        (status = 200, body = BeadsMemory),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn update_memory(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
    Json(input): Json<UpdateMemoryDetails>,
) -> Result<Json<BeadsMemory>, ApiError> {
    project(&state, &id).await?;
    let topic = input.topic.map(|t| t.trim().to_string());
    if topic
        .as_ref()
        .is_some_and(|t| t.chars().count() > 60 || t.chars().any(char::is_control))
    {
        return Err(ApiError::invalid(
            "a topic is one line of at most 60 characters",
        ));
    }
    let list = || state.beads.memories(&state.store, &state.layout.home, &id);
    if !list().await?.iter().any(|m| m.key == key) {
        return Err(ApiError::not_found());
    }
    {
        let (p, k) = (id.clone(), key.clone());
        db(&state, move |s| {
            s.set_memory_details(&p, &k, input.kind, topic.as_deref())
        })
        .await?;
    }
    crate::beads::memories_changed(&state.store, &id);
    let found = list().await?.into_iter().find(|m| m.key == key);
    found.map(Json).ok_or_else(ApiError::not_found)
}

/// The memories the Project no longer uses, the latest first: replaced by a
/// newer one, merged, expired, moved to the docs or forgotten. Nothing is
/// ever removed from here.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/memory/archive",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = Vec<ArchivedMemory>), (status = 404, body = ErrorBody))
)]
pub async fn memory_archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ArchivedMemory>>, ApiError> {
    project(&state, &id).await?;
    Ok(Json(
        db(&state, move |s| crate::memory_book::archive(s, &id)).await?,
    ))
}

/// Where the Project's memories stand on a map of what they say, for the
/// app's Atlas.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/memory/map",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = MemoryMap),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn memory_map(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<MemoryMap>, ApiError> {
    project(&state, &id).await?;
    // Also answers `no_beads`, and brings the book up to what Beads holds.
    state
        .beads
        .memories(&state.store, &state.layout.home, &id)
        .await?;
    let entries = db(&state, move |s| s.memory_book(&id)).await?;
    let map = tokio::task::spawn_blocking(move || {
        let live: Vec<_> = entries
            .into_iter()
            .filter(|e| e.archived.is_none())
            .collect();
        crate::memory_map::place(&live)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(map))
}

/// Put an archived memory back in force, as it was.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/memory/archive/{key}/restore",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Project id"),
        ("key" = String, Path, description = "Memory key")
    ),
    responses(
        (status = 204),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`")
    )
)]
pub async fn restore_memory(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    project(&state, &id).await?;
    crate::memory_book::restore(&state.beads, &state.store, &state.layout.home, &id, &key).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The Project's open New issue drafts, oldest first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/issue-drafts",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = Vec<IssueDraft>), (status = 404, body = ErrorBody))
)]
pub async fn list_drafts(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<IssueDraft>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.list_issue_drafts(&id, IssueDraftState::Open)
        })
        .await?,
    ))
}

fn message_text(input: &DraftText) -> Result<String, ApiError> {
    let text = input.text.trim();
    if text.is_empty() {
        return Err(ApiError::invalid("text must not be empty"));
    }
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::invalid(format!(
            "text is longer than {MAX_MESSAGE_BYTES} bytes"
        )));
    }
    Ok(text.to_string())
}

/// Start a New issue draft with the user's description of the work.
///
/// The draft runs in a side chat of its own, never in the coordinator's
/// main conversation; its drafts arrive as `issue_draft.updated` events
/// (`PUT /v1/issue-drafts/{id}` also writes them). Nothing is created in Beads until the draft
/// is accepted. When the coordinator cannot be reached the draft says so.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issue-drafts",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    request_body = DraftText,
    responses(
        (status = 200, body = IssueDraft),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn start_draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<DraftText>,
) -> Result<Json<IssueDraft>, ApiError> {
    let text = message_text(&input)?;
    let p = project(&state, &id).await?;
    let draft = {
        let (id, text) = (id.clone(), text.clone());
        db(&state, move |s| s.create_issue_draft(&id, &text)).await?
    };
    let hint = sync_hint(&state, &id).await;
    if let Some(chats) = &state.side_chats {
        return Ok(Json(in_side_chat(&state, chats, draft, &text, hint).await?));
    }
    let ask = first_ask(state.beads.api_base(), &draft.id, &text) + &hint;
    Ok(Json(send(&state, &p, draft, ask).await?))
}

/// Add a message to an open draft ("make the first one P0"); the
/// coordinator revises its drafts.
#[utoipa::path(
    post,
    path = "/v1/issue-drafts/{id}/messages",
    tag = "beads",
    params(("id" = String, Path, description = "Draft id")),
    request_body = DraftText,
    responses(
        (status = 200, body = IssueDraft),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The draft is closed")
    )
)]
pub async fn refine_draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<DraftText>,
) -> Result<Json<IssueDraft>, ApiError> {
    let text = message_text(&input)?;
    let draft = {
        let (id, text) = (id.clone(), text.clone());
        db(&state, move |s| {
            s.update_issue_draft(&id, |d| {
                d.messages.push(DraftMessage {
                    role: DraftRole::User,
                    text,
                    at: crate::now_rfc3339(),
                });
                d.waiting = true;
                Ok(())
            })
        })
        .await?
    };
    let p = project(&state, &draft.project_id).await?;
    let hint = sync_hint(&state, &draft.project_id).await;
    if let Some(chats) = &state.side_chats {
        return Ok(Json(in_side_chat(&state, chats, draft, &text, hint).await?));
    }
    let current = serde_json::to_string(&draft.issues).unwrap_or_default();
    let ask = refine_ask(state.beads.api_base(), &draft.id, &text, &current) + &hint;
    Ok(Json(send(&state, &p, draft, ask).await?))
}

/// Drafts in the draft's own side chat (`crate::issue_drafts`), out of
/// the coordinator's main conversation; a draft that cannot start stops
/// waiting and says why.
async fn in_side_chat(
    state: &AppState,
    chats: &std::sync::Arc<crate::side_chats::SideChats>,
    draft: IssueDraft,
    text: &str,
    hint: String,
) -> Result<IssueDraft, ApiError> {
    let Err(e) = chats.draft_issues(&draft, text, hint).await else {
        return Ok(draft);
    };
    let (id, why) = (draft.id.clone(), e.to_string());
    db(state, move |s| {
        s.update_issue_draft(&id, |d| {
            d.waiting = false;
            d.messages.push(DraftMessage {
                role: DraftRole::Coordinator,
                text: format!("Nothing was drafted: {why}"),
                at: crate::now_rfc3339(),
            });
            Ok(())
        })
    })
    .await
}

/// Types `ask` into the coordinator, when the daemon runs no side chats; a
/// draft it cannot reach stops waiting and says why in the side chat.
async fn send(
    state: &AppState,
    p: &quark_systems::Project,
    draft: IssueDraft,
    ask: String,
) -> Result<IssueDraft, ApiError> {
    let failure = match &p.workspace_path {
        None => Some("the Project has no workspace, so it has no coordinator".to_string()),
        Some(root) => {
            let ws = WorkspaceRef {
                project_id: p.id.clone(),
                root: PathBuf::from(root),
            };
            state
                .chat
                .send(&ws, &ask)
                .await
                .err()
                .map(|e| e.to_string())
        }
    };
    let Some(why) = failure else {
        return Ok(draft);
    };
    let id = draft.id.clone();
    db(state, move |s| {
        s.update_issue_draft(&id, |d| {
            d.waiting = false;
            d.messages.push(DraftMessage {
                role: DraftRole::Coordinator,
                text: format!("I could not reach the coordinator, so nothing was drafted: {why}"),
                at: crate::now_rfc3339(),
            });
            Ok(())
        })
    })
    .await
}

/// How the coordinator sends its drafts back.
fn put_command(base: &str, draft_id: &str) -> String {
    format!(
        "curl -sS -X PUT {base}/v1/issue-drafts/{draft_id} -H 'content-type: application/json' --data-binary @- <<'JSON'\n\
         {{\"reply\": \"<one or two sentences for the side chat>\", \"issues\": [{{\"key\": \"1\", \"title\": \"...\", \
         \"issue_type\": \"bug|feature|task|chore|epic\", \"priority\": 2, \"labels\": [], \"description\": \"...\", \
         \"blocked_by\": []}}], \"related\": []}}\nJSON"
    )
}

const DRAFT_RULES: &str = "Do not create any issues yourself: nothing exists until the user accepts the drafts in Quark. \
Check the open issues first (`issues` with `open`, and `q` to search) so you neither duplicate one nor miss a related one. \
Split the work where it is really separate pieces. `blocked_by` names another draft's key or an existing issue id; \
`related` lists existing issue ids that are related but separate. Priority is 0 (highest) to 4. \
Send the whole set each time; it replaces the previous drafts.";

/// How the coordinator gets a draft synced: the label of each rule that
/// pushes. Empty when nothing pushes.
async fn sync_hint(state: &AppState, project_id: &str) -> String {
    let rules = state
        .beads
        .status(&state.layout.home, project_id)
        .await
        .sync_rules;
    labels_hint(&rules)
}

fn labels_hint(rules: &[SyncRule]) -> String {
    let pushes: Vec<String> = rules
        .iter()
        .filter(|r| r.enabled && r.direction != SyncDirection::Pull)
        .map(|r| format!("`{}` for {}", r.label, r.repository))
        .collect();
    if pushes.is_empty() {
        return String::new();
    }
    format!(
        "\n\nAn issue syncs to an issue tracker only with that tracker's label: {}. \
         Add it to an issue that belongs in that repository; leave it off to keep the issue in Quark.",
        pushes.join(", ")
    )
}

fn first_ask(base: &str, draft_id: &str, text: &str) -> String {
    format!(
        "New issue draft {draft_id}. The user describes work to file as issues:\n\n{text}\n\n\
         Draft beads for it. {DRAFT_RULES} Send your drafts with:\n\n{}",
        put_command(base, draft_id)
    )
}

fn refine_ask(base: &str, draft_id: &str, text: &str, current: &str) -> String {
    format!(
        "New issue draft {draft_id}: the user replied:\n\n{text}\n\n\
         The drafts are now: {current}\n\n\
         Revise them. {DRAFT_RULES} Send the revised drafts with:\n\n{}",
        put_command(base, draft_id)
    )
}

/// The coordinator's drafts for an open draft, replacing earlier ones.
#[utoipa::path(
    put,
    path = "/v1/issue-drafts/{id}",
    tag = "beads",
    params(("id" = String, Path, description = "Draft id")),
    request_body = WriteIssueDraft,
    responses(
        (status = 200, body = IssueDraft),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The draft is closed")
    )
)]
pub async fn write_draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<WriteIssueDraft>,
) -> Result<Json<IssueDraft>, ApiError> {
    validate_drafts(&input.issues).map_err(ApiError::invalid)?;
    if input
        .reply
        .as_ref()
        .is_some_and(|r| r.len() > MAX_MESSAGE_BYTES)
    {
        return Err(ApiError::invalid("reply is too long"));
    }
    Ok(Json(
        db(&state, move |s| {
            s.update_issue_draft(&id, |d| {
                if let Some(reply) = input
                    .reply
                    .map(|r| r.trim().to_string())
                    .filter(|r| !r.is_empty())
                {
                    d.messages.push(DraftMessage {
                        role: DraftRole::Coordinator,
                        text: reply,
                        at: crate::now_rfc3339(),
                    });
                }
                d.issues = input.issues;
                d.related = input.related;
                d.waiting = false;
                Ok(())
            })
        })
        .await?,
    ))
}

/// Dispatches `POST /v1/issue-drafts/{id}:accept` and `:discard`.
pub async fn draft_action(
    state: State<AppState>,
    Path(target): Path<String>,
    body: Bytes,
) -> Result<Json<IssueDraft>, ApiError> {
    let Some((id, action)) = target.rsplit_once(':') else {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST /v1/issue-drafts/{id}:accept or :discard",
        ));
    };
    match action {
        "accept" => {
            let input = if body.iter().all(u8::is_ascii_whitespace) {
                AcceptIssueDraft::default()
            } else {
                serde_json::from_slice(&body)
                    .map_err(|e| ApiError::invalid(format!("invalid body: {e}")))?
            };
            accept_draft(state, Path(id.to_string()), Json(input)).await
        }
        "discard" => discard_draft(state, Path(id.to_string())).await,
        _ => Err(ApiError::not_found()),
    }
}

/// One accept at a time, so a double click never creates the beads twice.
static ACCEPTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Create the drafted beads, as edited, in one Beads transaction.
///
/// The draft closes with the new ids by draft key. With `start_worker`, the
/// coordinator is asked to start a worker on the first one.
#[utoipa::path(
    post,
    path = "/v1/issue-drafts/{id}:accept",
    tag = "beads",
    params(("id" = String, Path, description = "Draft id")),
    request_body = AcceptIssueDraft,
    responses(
        (status = 200, body = IssueDraft),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`, or the draft is closed"),
        (status = 502, body = ErrorBody, description = "`beads_failed`: nothing was created")
    )
)]
pub async fn accept_draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<AcceptIssueDraft>,
) -> Result<Json<IssueDraft>, ApiError> {
    let _one = ACCEPTING.lock().await;
    let draft = {
        let id = id.clone();
        db(&state, move |s| s.get_issue_draft(&id)).await?
    };
    if draft.state != IssueDraftState::Open {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            "the draft is already closed",
        ));
    }
    let issues = input.issues.unwrap_or(draft.issues);
    let by = by_person(&state, &draft.project_id);
    let created = self::issues(&state)
        .provider(&draft.project_id)
        .create(&issues, &by)
        .await?;
    let first = issues
        .first()
        .and_then(|i| Some((created.get(&i.key)?.clone(), i.title.clone())));
    let accepted = db(&state, move |s| {
        s.update_issue_draft(&id, |d| {
            d.issues = issues;
            d.created = created;
            d.state = IssueDraftState::Accepted;
            d.waiting = false;
            Ok(())
        })
    })
    .await?;
    if input.start_worker {
        if let Some((bead, title)) = first {
            let p = project(&state, &accepted.project_id).await?;
            if let Some(root) = p.workspace_path {
                let ws = WorkspaceRef {
                    project_id: p.id,
                    root: PathBuf::from(root),
                };
                let text = format!("Start a worker on {bead}: {title}");
                if let Err(e) = state.chat.send(&ws, &text).await {
                    tracing::info!(project = %ws.project_id, error = %e, "coordinator not asked to start a worker");
                }
            }
        }
    }
    Ok(Json(accepted))
}

/// Close a draft without creating anything.
#[utoipa::path(
    post,
    path = "/v1/issue-drafts/{id}:discard",
    tag = "beads",
    params(("id" = String, Path, description = "Draft id")),
    responses(
        (status = 200, body = IssueDraft),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The draft is closed")
    )
)]
pub async fn discard_draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<IssueDraft>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.update_issue_draft(&id, |d| {
                d.state = IssueDraftState::Discarded;
                d.waiting = false;
                Ok(())
            })
        })
        .await?,
    ))
}

/// Whether the Project's Beads database is ready; Memory uses it to decide
/// where an accepted learning goes.
pub(super) async fn ready(state: &AppState, project_id: &str) -> bool {
    state
        .beads
        .status(&state.layout.home, project_id)
        .await
        .state
        == BeadsState::Ready
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        get_beads,
        setup_beads,
        sync_beads,
        put_sync_rules,
        list_issues,
        get_issue,
        get_issue_tracking,
        put_issue_tracking,
        check_issue_tracking,
        migrate_issue_tracking,
        relabel_issue_tracking,
        create_issue,
        update_issue,
        comment_issue,
        link_issue,
        unlink_issue,
        list_memories,
        forget_memory,
        update_memory,
        memory_archive,
        memory_map,
        restore_memory,
        list_drafts,
        start_draft,
        refine_draft,
        write_draft,
        accept_draft,
        discard_draft
    ),
    components(schemas(
        quark_systems::BeadsChanged,
        quark_systems::BeadsState,
        quark_systems::IssueDraftState,
        quark_systems::DraftRole,
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post, put};
    axum::Router::new()
        .route("/v1/projects/{id}/beads", get(get_beads))
        .route("/v1/projects/{id}/beads:setup", post(setup_beads))
        .route("/v1/projects/{id}/beads:sync", post(sync_beads))
        .route("/v1/projects/{id}/beads/sync-rules", put(put_sync_rules))
        .route(
            "/v1/projects/{id}/issues",
            get(list_issues).post(create_issue),
        )
        .route(
            "/v1/projects/{id}/issue-tracking",
            get(get_issue_tracking).put(put_issue_tracking),
        )
        .route(
            "/v1/projects/{id}/issue-tracking:check",
            post(check_issue_tracking),
        )
        .route(
            "/v1/projects/{id}/issue-tracking:migrate",
            post(migrate_issue_tracking),
        )
        .route(
            "/v1/projects/{id}/issue-tracking:relabel",
            post(relabel_issue_tracking),
        )
        .route(
            "/v1/projects/{id}/issues/{issue_id}",
            get(get_issue).patch(update_issue),
        )
        .route(
            "/v1/projects/{id}/issues/{issue_id}/comments",
            post(comment_issue),
        )
        .route(
            "/v1/projects/{id}/issues/{issue_id}/links",
            post(link_issue),
        )
        .route(
            "/v1/projects/{id}/issues/{issue_id}/links/{to}",
            delete(unlink_issue),
        )
        .route("/v1/projects/{id}/beads/memories", get(list_memories))
        .route(
            "/v1/projects/{id}/beads/memories/{key}",
            delete(forget_memory).patch(update_memory),
        )
        .route("/v1/projects/{id}/memory/archive", get(memory_archive))
        .route("/v1/projects/{id}/memory/map", get(memory_map))
        .route(
            "/v1/projects/{id}/memory/archive/{key}/restore",
            post(restore_memory),
        )
        .route(
            "/v1/projects/{id}/issue-drafts",
            get(list_drafts).post(start_draft),
        )
        // POST serves the custom methods `/v1/issue-drafts/{id}:accept` and
        // `:discard`; PUT is the coordinator writing its drafts.
        .route("/v1/issue-drafts/{id}", post(draft_action).put(write_draft))
        .route("/v1/issue-drafts/{id}/messages", post(refine_draft))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ask_carries_the_text_and_how_to_answer() {
        let a = first_ask("http://127.0.0.1:7380", "draft_1", "PRs that go red");
        assert!(a.contains("PRs that go red"));
        assert!(a.contains("curl -sS -X PUT http://127.0.0.1:7380/v1/issue-drafts/draft_1"));
        assert!(a.contains("Do not create any issues yourself"));
        let r = refine_ask("http://h", "draft_1", "make it P0", "[]");
        assert!(r.contains("make it P0") && r.contains("The drafts are now: []"));
    }

    #[test]
    fn the_coordinator_learns_the_labels_that_sync() {
        let rule = |repository: &str, direction, enabled| SyncRule {
            id: repository.into(),
            tracker: quark_systems::SyncTracker::Github,
            repository: repository.into(),
            direction,
            label: format!("repo:{}", repository.split('/').nth(1).unwrap()),
            enabled,
            last_sync: None,
        };
        assert_eq!(labels_hint(&[]), "");
        let hint = labels_hint(&[
            rule("o/web", SyncDirection::Both, true),
            rule("o/api", SyncDirection::Pull, true),
            rule("o/old", SyncDirection::Push, false),
        ]);
        assert!(hint.contains("`repo:web` for o/web"), "{hint}");
        assert!(!hint.contains("o/api") && !hint.contains("o/old"), "{hint}");
    }
}
