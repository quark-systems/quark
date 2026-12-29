//! Archiving and deleting Projects.
//!
//! Archiving stops a Project's coordinator and workers and leaves it out of
//! `GET /v1/projects` and every background pass (coordinator recovery,
//! refreshes, triggers, Beads sync), keeping everything Quark has for it.
//! Unarchiving brings it back; coordinator recovery then starts its
//! coordinator again in its latest conversation. Stopped workers stay
//! stopped, with their worktrees, until someone relaunches them.
//!
//! Deleting archives the Project first, then gives every worker's worktree
//! back and removes what Quark keeps for it: its store rows, the workspace
//! and Project repo Quark made under its home, the coordinator's token and
//! record, and its Beads database. A worktree holding work that has not
//! landed stops the delete before anything is removed, and the Project stays
//! archived. A workspace Quark did not make (one attached at creation) and
//! the source repos are never touched.

use std::path::Path;

use axum::extract::{Extension, Path as UrlPath, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{DeleteProject, ErrorBody, Project, ProjectStatus, TaskState};

use super::{db, ApiError, AppState};
use crate::engine::{EngineError, EngineTask, TaskControl, WorkspaceRef, WorktreeRelease};

/// Archive a Project: stop its coordinator and workers and hide it.
///
/// Repeating it stops anything still running again.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:archive",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Project),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "The Project is still being provisioned"),
        (status = 502, body = ErrorBody, description = "The engine could not stop an agent; the Project is archived and archiving again retries")
    )
)]
pub async fn archive_project(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let project = archive(&state, &id).await?;
    stop(&state, &project).await?;
    Ok((StatusCode::OK, Json(project)))
}

/// Bring an archived Project back. Its coordinator starts again in its
/// latest conversation; workers stopped by archiving stay stopped.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}:unarchive",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Project),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn unarchive_project(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let pid = id.clone();
    if db(&state, move |s| s.is_moved(&pid)).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "moved",
            "the Project moved to another Quark; undo the move to bring it back here",
        ));
    }
    let project = db(&state, move |s| s.set_project_archived(&id, false)).await?;
    state
        .beads
        .watch_project(state.store.clone(), state.layout.home.clone(), &project.id);
    Ok((StatusCode::OK, Json(project)))
}

/// Delete a Project and everything Quark keeps for it.
///
/// `confirm_name` must be the Project's name. The Project is archived and
/// its agents stopped first; then each worker's worktree is given back,
/// and a worktree with uncommitted changes or unpushed commits stops the
/// delete (409 `unlanded_work`) before anything is removed. Quark's own
/// workspace, Project repo and Beads database for the Project are removed;
/// a workspace that was attached rather than made by Quark is left as it
/// is. Emits `project.deleted`.
#[utoipa::path(
    delete,
    path = "/v1/projects/{id}",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    request_body = DeleteProject,
    responses(
        (status = 204, description = "The Project is deleted"),
        (status = 400, body = ErrorBody, description = "`confirm_name` is not the Project's name"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "Still provisioning, or a worktree holds work that has not landed; the Project is archived"),
        (status = 502, body = ErrorBody, description = "The engine could not stop an agent or give a worktree back; the Project is archived")
    )
)]
pub async fn delete_project(
    State(state): State<AppState>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<DeleteProject>,
) -> Result<StatusCode, ApiError> {
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let pid = id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    if input.confirm_name.trim() != project.name {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "confirm_mismatch",
            "type the Project's name exactly to delete it",
        ));
    }
    // The owner row cascades away with the Project, so capture it
    // before anything is removed: the audit entries for the secrets
    // and credentials use it as their accountable person when no
    // person asked.
    let owner_pid = id.clone();
    let owner = db(&state, move |s| s.project_owner(&owner_pid)).await?;
    let project = archive(&state, &id).await?;
    let tasks = stop(&state, &project).await?;
    // Worktrees go first: a refusal for work that has not landed
    // must leave the secrets untouched, so the Project can be
    // unarchived and the work finished. Secrets go before any file:
    // a refusal here leaves the Project archived with its files,
    // so deleting again retries. Each secret's row goes as soon as
    // the secret itself is gone, so a retry handles only the rest.
    if let Some(ws) = workspace(&project) {
        release_worktrees(&state, &ws, &tasks).await?;
        // Before its clones go: their pool slots would point at nothing.
        crate::native_worktrees::retire_workspace(&ws.root).await;
    }
    // The three stops below all leave the Project archived with
    // part of its removal done: secrets gone, then files, then the
    // row itself. Any of them records `project.delete` as `failed`
    // (best effort, with the owner read at the start, so a failed
    // record never hides the real error), then returns that error
    // for the caller to retry.
    let removal = async {
        remove_project_secrets_for_deletion(
            &state,
            &audit,
            &project.id,
            owner.clone(),
            crate::project_secrets::cloud(),
        )
        .await?;
        remove_files(&state, &project).await?;
        // Terminals are optional; without them there is nothing to forget.
        let _ = state.sessions.sync(&project.id, Vec::new()).await;
        let _ = state.sessions.set_coordinator(&project.id, None).await;
        let pid = id.clone();
        let audit = audit.clone();
        db(&state, move |s| {
            s.delete_project_audited(&pid.clone(), move |owner| {
                audit.project_delete(pid.clone(), crate::store::AuditResult::Done, owner)
            })
        })
        .await?;
        Ok::<(), ApiError>(())
    };
    if let Err(e) = removal.await {
        audit
            .record_failed_project(&state, project.id.clone(), owner.clone())
            .await;
        return Err(e);
    }
    let credential_outcomes = state
        .accounts
        .credentials()
        .forget_owner(crate::credentials::PROJECT, &project.id)
        .await;
    // Record only credentials that are no longer kept; secrets were
    // recorded one by one in remove_project_secrets_for_deletion.
    for (kind, removed) in credential_outcomes {
        audit
            .record_after(
                &state,
                audit.record_with_owner(
                    "project_credential",
                    if removed { "deleted" } else { "delete_failed" },
                    kind,
                    Some(project.id.clone()),
                    owner.clone(),
                ),
            )
            .await;
    }
    tracing::info!(project = %project.id, name = %project.name, "Project deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Removes every secret a Project holds, one by one, after its
/// worktrees are given back and before its files go. Every secret
/// is removed at Quark Cloud, not
/// only edge ones: `save` registers value-mode secrets there too, and
/// `remove_secret` removes every mode the same way. A value-mode
/// secret's local value goes as well. Each row is deleted as soon as
/// its secret is really gone and recorded as `secret.delete` with
/// result `done` in the audit log. On a Cloud
/// failure the row stays, the secret is recorded as `secret.delete`
/// with result `failed`, and
/// this stops: deleting the Project again retries only what is left
/// (removing one already gone is success at Quark Cloud and at the
/// gateway). A local-store failure for a value-mode secret instead
/// drops the row, records `secret.delete` with result `failed`, and goes on, as before.
/// With no Cloud set, an edge secret cannot be forgotten at the
/// edge: its row is dropped with a warning, recorded as `secret.delete`
/// with result `failed`,
/// and deletion carries on.
async fn remove_project_secrets_for_deletion(
    state: &AppState,
    audit: &super::audit::AuditCall,
    project_id: &str,
    owner: Option<crate::store::ProjectOwner>,
    cloud: Option<std::sync::Arc<dyn crate::project_secrets::Cloud>>,
) -> Result<(), ApiError> {
    let pid = project_id.to_string();
    let secrets = db(state, move |s| s.project_secrets(&pid)).await?;
    for secret in secrets {
        if let Some(cloud) = &cloud {
            if let Err(e) = cloud.remove(project_id, &secret.id).await {
                audit
                    .record_failed_with_owner(
                        state,
                        "project_secret",
                        secret.id.clone(),
                        Some(project_id.to_string()),
                        owner.clone(),
                    )
                    .await;
                return Err(super::project_secrets::cloud_unavailable(
                    e,
                    "the Project is archived, but Quark Cloud didn't remove the secret; delete it again",
                ));
            }
        } else if secret.mode == "edge" {
            let pid = project_id.to_string();
            let sid = secret.id.clone();
            db(state, move |s| s.delete_project_secret(&pid, &sid)).await?;
            tracing::warn!(project = %project_id, secret = %secret.id, "no Quark Cloud to remove an edge secret from; dropped its row");
            audit
                .record_failed_with_owner(
                    state,
                    "project_secret",
                    secret.id,
                    Some(project_id.to_string()),
                    owner.clone(),
                )
                .await;
            continue;
        }
        // A local store that refuses still lets the Project go, as
        // before: the row goes, `delete_failed` is recorded, and
        // nothing claims the value went.
        let mut local_failed = false;
        if secret.mode == "value" {
            let service = crate::project_secrets::service(project_id, &secret.id);
            if let Err(e) = state
                .accounts
                .credentials()
                .secrets()
                .delete(&service)
                .await
            {
                tracing::warn!(project = %project_id, secret = %secret.id, error = %e, "could not forget a project secret's value");
                audit
                    .record_failed_with_owner(
                        state,
                        "project_secret",
                        secret.id.clone(),
                        Some(project_id.to_string()),
                        owner.clone(),
                    )
                    .await;
                local_failed = true;
            }
        }
        let pid = project_id.to_string();
        let sid = secret.id.clone();
        db(state, move |s| s.delete_project_secret(&pid, &sid)).await?;
        if !local_failed {
            audit
                .record_after(
                    state,
                    audit.record_with_owner(
                        "project_secret",
                        "deleted",
                        secret.id,
                        Some(project_id.to_string()),
                        owner.clone(),
                    ),
                )
                .await;
        }
    }
    Ok(())
}

/// Marks the Project archived, refusing one still being provisioned (its
/// provisioning would start the coordinator again).
pub(super) async fn archive(state: &AppState, id: &str) -> Result<Project, ApiError> {
    let pid = id.to_string();
    let project = db(state, move |s| s.get_project(&pid)).await?;
    if project.status == ProjectStatus::Provisioning {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "provisioning",
            "the Project is still being provisioned; try again once it is ready or failed",
        ));
    }
    let pid = id.to_string();
    let project = db(state, move |s| s.set_project_archived(&pid, true)).await?;
    state.beads.unwatch(&project.id);
    Ok(project)
}

fn workspace(project: &Project) -> Option<WorkspaceRef> {
    project.workspace_path.as_ref().map(|root| WorkspaceRef {
        project_id: project.id.clone(),
        root: root.into(),
    })
}

/// Stops every open task's worker and the coordinator, then records the
/// stopped board. Returns the engine's tasks as they were before stopping.
async fn stop(state: &AppState, project: &Project) -> Result<Vec<EngineTask>, ApiError> {
    let mut failures = Vec::new();
    let mut tasks = Vec::new();
    if let Some(ws) = workspace(project) {
        match state.engine.snapshot(&ws).await {
            Ok(snapshot) => tasks = snapshot.tasks,
            Err(EngineError::WorkspaceNotFound(_)) => {}
            Err(e) => failures.push(format!("reading its workers: {e}")),
        }
        for task in tasks.iter().filter(|t| open(t.state)) {
            match state
                .engine
                .control(&ws, &task.id, &TaskControl::Cancel)
                .await
            {
                Ok(()) | Err(EngineError::TaskNotFound(_)) => {}
                Err(e) => failures.push(format!("stopping {}: {e}", task.title)),
            }
        }
    }
    if let Err(e) = stop_coordinator(state, &project.id).await {
        failures.push(format!("stopping the coordinator: {e}"));
    }
    if let Some(ws) = workspace(project) {
        if let Ok(snapshot) = state.engine.snapshot(&ws).await {
            let pid = project.id.clone();
            if let Err(e) = db(state, move |s| s.apply_snapshot(&pid, &snapshot)).await {
                tracing::warn!(project = %project.id, error = %e.message(), "could not record the stopped board");
            }
        }
    }
    if failures.is_empty() {
        Ok(tasks)
    } else {
        Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "engine_failed",
            format!(
                "the Project is archived, but {}; try again",
                failures.join("; ")
            ),
        ))
    }
}

/// Whether the task may still have a worker to stop.
fn open(state: TaskState) -> bool {
    !state.is_finished()
}

/// Closes the coordinator's window. Its conversation is kept, so it
/// resumes when the Project is unarchived.
pub(super) async fn stop_coordinator(state: &AppState, project_id: &str) -> Result<(), String> {
    crate::switch::close_coordinator(
        &state.sessions,
        state.engine.as_ref(),
        &state.layout.command_workspace(),
        project_id,
    )
    .await
}

/// Gives back every worktree the Project's tasks hold. Any kept for work
/// that has not landed, or that the engine could not give back, stops the
/// delete.
async fn release_worktrees(
    state: &AppState,
    ws: &WorkspaceRef,
    tasks: &[EngineTask],
) -> Result<(), ApiError> {
    let mut kept = Vec::new();
    let mut failed = Vec::new();
    for task in tasks.iter().filter(|t| t.worktree.is_some()) {
        match state.engine.release_worktree(ws, &task.id).await {
            Ok(WorktreeRelease::Returned) | Err(EngineError::TaskNotFound(_)) => {}
            Ok(WorktreeRelease::Kept {
                uncommitted,
                unpushed_commits,
            }) => kept.push(format!(
                "{} ({})",
                task.title,
                crate::clear::unlanded(uncommitted, unpushed_commits)
            )),
            Err(e) => failed.push(format!("{}: {e}", task.title)),
        }
    }
    if !kept.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "unlanded_work",
            format!(
                "Not deleted: work in these workers' worktrees has not landed: {}. \
                 The Project is archived; push or discard that work, then delete it again.",
                kept.join(", ")
            ),
        ));
    }
    if !failed.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "engine_failed",
            format!(
                "Not deleted: these workers' worktrees could not be given back: {}. \
                 The Project is archived.",
                failed.join("; ")
            ),
        ));
    }
    Ok(())
}

/// Removes what Quark made for the Project under its home. Never a path
/// outside it: an attached workspace stays.
async fn remove_files(state: &AppState, project: &Project) -> Result<(), ApiError> {
    let id = project.id.as_str();
    if !safe_id(id) {
        return Err(ApiError::internal(format!(
            "refusing to remove files for Project id {id:?}"
        )));
    }
    let layout = &state.layout;
    let command = layout.command_workspace();
    state.engine.forget_coordinator(&command, id).await?;
    state
        .beads
        .remove(&layout.home, id)
        .await
        .map_err(|e| ApiError::internal(format!("removing its Beads database: {e}")))?;
    let paths = [
        layout.workspace(id),
        layout.project_repo(id),
        layout.home.join("coordinators").join(format!("{id}.token")),
    ];
    for path in paths {
        if path == command {
            continue;
        }
        remove(&path)
            .await
            .map_err(|e| ApiError::internal(format!("removing {}: {e}", path.display())))?;
    }
    Ok(())
}

/// Project ids name directories under Quark's home; only ids that cannot
/// climb out of them are acted on.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id != "command"
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Removes a file or directory tree; a symlink is removed, not followed.
async fn remove(path: &Path) -> std::io::Result<()> {
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    }
}

/// This module's endpoints and the `project.deleted` payload.
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(archive_project, unarchive_project, delete_project),
    components(schemas(quark_systems::ProjectDeleted))
)]
pub(super) struct Api;

/// The routes live with the other Project routes in [`super::routes`],
/// which own `/v1/projects/{id}` and its custom methods.
pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_path_safe_ids() {
        assert!(safe_id("prj_01a0fe6f61ca72a5803eeb6b29a2b60a"));
        for bad in ["", "command", "..", "a/b", "prj 1", "../x"] {
            assert!(!safe_id(bad), "{bad}");
        }
    }
}
