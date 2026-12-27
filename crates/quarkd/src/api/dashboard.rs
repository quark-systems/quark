//! The Project dashboard: its Settings tab reads every per-Project switch in
//! one call and changes the ones the daemon owns.

use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    DeliveryPolicy, DispatchSummary, ErrorBody, MemoryProposalState, MemorySummary, Project,
    ProjectSettings, UpdateProject, UpdateProjectSettings, VerificationSettings,
};

use super::{db, ApiError, AppState};
use crate::{gates, memory, project_repo, settings};

/// Every per-Project switch.
///
/// Standing approval, delivery and the agent config come from the Project;
/// the verification gates, with each source's holdout tests, from
/// `project.yaml` on the Project repo's `main`; dispatch rules and memory are
/// summarized from theirs. A part that cannot be read says why in its
/// `error` rather than failing the call.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/settings",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = ProjectSettings),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectSettings>, ApiError> {
    let project = db(&state, move |s| s.get_project(&id)).await?;
    Ok(Json(read(&state, project).await?))
}

/// Change Project settings.
///
/// `holdout` turns a source's holdout tests on or off in `project.yaml`, in
/// one commit on the Project repo's `main` (comments in the file are not
/// kept); the engine takes the new gates on the daemon's next refresh.
/// `review_loop` sets the Project's `verification.loop` in the same commit.
/// `standing_approval` is applied to the engine as `PATCH /v1/projects/{id}`
/// applies it. `compaction` takes effect when the coordinator's next turn
/// ends. Changes to `project.yaml` are made first, so a refused one changes nothing.
/// Answers the settings as they are now.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/settings",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = UpdateProjectSettings,
    responses(
        (status = 200, body = ProjectSettings),
        (status = 400, description = "A holdout change names no source of `project.yaml`, or leaves a file that does not compile (`settings_invalid`), or the compaction threshold is outside 10% to 95%", body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "`main` has another `project.yaml` revision (`settings_changed`), the checkout has an uncommitted edit of it (`uncommitted_changes`), the Project has no Project repo or `project.yaml` (`no_project_repo`), or standing approval needs the workspace (`workspace_missing`)", body = ErrorBody),
        (status = 502, description = "The engine refused or failed the call", body = ErrorBody)
    )
)]
pub async fn patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UpdateProjectSettings>,
) -> Result<Json<ProjectSettings>, ApiError> {
    let pid = id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    if let Some(c) = input.compaction {
        if !COMPACT_AT_PERCENT.contains(&c.at_percent) {
            return Err(ApiError::invalid(format!(
                "compaction.at_percent must be from {} to {}",
                COMPACT_AT_PERCENT.start(),
                COMPACT_AT_PERCENT.end()
            )));
        }
    }
    if !input.holdout.is_empty() || input.review_loop.is_some() {
        set_verification(&project, &input).await?;
    }
    if let Some(c) = input.compaction {
        let pid = project.id.clone();
        db(&state, move |s| s.set_compaction_settings(&pid, c)).await?;
    }
    let project = match input.standing_approval {
        Some(on) => {
            super::routes::set_standing_approval(&state, &project, on).await?;
            let update = UpdateProject {
                standing_approval: Some(on),
                ..Default::default()
            };
            let pid = id.clone();
            db(&state, move |s| s.update_project(&pid, update)).await?
        }
        None => project,
    };
    let project = if input.merge_cooldown_minutes.is_some()
        || input.merge_cooldown_reviewer.is_some()
    {
        let update = UpdateProject {
            merge_cooldown_minutes: input.merge_cooldown_minutes,
            merge_cooldown_reviewer: input.merge_cooldown_reviewer,
            ..Default::default()
        };
        let pid = id.clone();
        db(&state, move |s| s.update_project(&pid, update)).await?
    } else if input.merge_recheck.is_some() || input.merge_recheck_exempt.is_some() {
        let update = UpdateProject {
            merge_recheck: input.merge_recheck,
            merge_recheck_exempt: input.merge_recheck_exempt,
            ..Default::default()
        };
        let pid = id.clone();
        db(&state, move |s| s.update_project(&pid, update)).await?
    } else {
        project
    };
    Ok(Json(read(&state, project).await?))
}

/// The compaction thresholds allowed, in percent of the context window:
/// lower would compact right after the prompt and memories load, higher
/// leaves no room for the wrap up before the harness compacts on its own.
const COMPACT_AT_PERCENT: std::ops::RangeInclusive<u8> = 10..=95;

fn no_project_repo() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "no_project_repo",
        "the Project has no Project repo with a project.yaml to keep its gates in",
    )
}

async fn set_verification(
    project: &Project,
    input: &UpdateProjectSettings,
) -> Result<(), ApiError> {
    let (Some(bare), Some(root)) = (&project.project_repo_path, &project.workspace_path) else {
        return Err(no_project_repo());
    };
    // Memory entries and dispatch rules are committed through the same checkout.
    let _one = crate::project_repo::COMMITTING.lock().await;
    let (bare, checkout) = (PathBuf::from(bare), PathBuf::from(root).join("project"));
    let (changes, revision) = (input.holdout.clone(), input.revision.clone());
    let review_loop = input.review_loop.clone();
    let message = match (changes.is_empty(), &review_loop) {
        (true, _) => "Change the review loop",
        (false, None) => "Change holdout tests",
        (false, Some(_)) => "Change verification",
    };
    let invalid = |e: String| ApiError::new(StatusCode::BAD_REQUEST, "settings_invalid", e);
    tokio::task::spawn_blocking(move || {
        project_repo::commit_file(
            &bare,
            &checkout,
            settings::FILE,
            |current| {
                let Some((blob, text)) = current else {
                    return Err(no_project_repo());
                };
                if revision.as_deref().is_some_and(|r| r != blob) {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "settings_changed",
                        "project.yaml changed on main since these settings were loaded; \
                         load them again and repeat the change",
                    ));
                }
                let mut body = settings::set_holdout(text, &changes).map_err(invalid)?;
                if let Some(l) = &review_loop {
                    body = settings::set_review_loop(&body, l.clone()).map_err(invalid)?;
                }
                gates::compile(&body, &bare, &[]).map_err(invalid)?;
                Ok(body)
            },
            message,
        )
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(())
}

/// The settings of `project`, reading its Project repo off the async runtime.
async fn read(state: &AppState, project: Project) -> Result<ProjectSettings, ApiError> {
    let pid = project.id.clone();
    let default = state.compaction.defaults();
    let compaction = db(state, move |s| s.compaction_settings(&pid, default)).await?;
    let pid = project.id.clone();
    let to_review = db(state, move |s| {
        s.list_memory_proposals(&pid, Some(MemoryProposalState::Proposed))
    })
    .await?
    .len();
    let user_config = state.layout.user_config();
    let bare = project.project_repo_path.clone().map(PathBuf::from);
    let pid = project.id.clone();
    let defaults = super::dispatch::load_defaults(state).await;
    let (verification, dispatch, entries) = tokio::task::spawn_blocking(move || {
        let Some(bare) = bare else {
            return (
                VerificationSettings::default(),
                DispatchSummary::default(),
                0,
            );
        };
        let rules =
            defaults.and_then(|d| super::dispatch::read_rules(&pid, &bare, &user_config, &d));
        let dispatch = match rules {
            Ok(r) => DispatchSummary {
                source: r.source,
                rules: r.rules.len() as u32,
                default_candidates: r.default.len() as u32,
                classifier: r
                    .classifier
                    .as_ref()
                    .and_then(|c| c.get("provider"))
                    .and_then(|p| p.as_str())
                    .map(str::to_string),
                error: None,
            },
            Err(e) => DispatchSummary {
                error: Some(e.message().to_string()),
                ..Default::default()
            },
        };
        let entries = memory::list(&bare, &pid).map(|e| e.len()).unwrap_or(0);
        (settings::verification(&bare), dispatch, entries)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(ProjectSettings {
        project_id: project.id,
        standing_approval: project.standing_approval,
        merge_cooldown_minutes: project.merge_cooldown_minutes,
        merge_cooldown_reviewer: project.merge_cooldown_reviewer,
        merge_recheck: project.merge_recheck,
        merge_recheck_exempt: project.merge_recheck_exempt,
        delivery: project.delivery.unwrap_or(DeliveryPolicy::Gated),
        agent_config: project.agent_config,
        compaction,
        verification,
        dispatch,
        memory: MemorySummary {
            entries: entries as u32,
            proposals_to_review: to_review as u32,
        },
    })
}

/// This module's endpoints, merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(get, patch))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get;
    axum::Router::new().route("/v1/projects/{id}/settings", get(self::get).patch(patch))
}
