//! Which of a Project's repos merge pull requests into branches other than
//! their default branch (quark#373). The switch itself is set with
//! `PATCH /v1/projects/{id}` (`merge_targets`); this lists the repos it
//! applies to, by the forge path the PR center keys pull requests by. A
//! local folder's path comes from its workspace clone's `origin`.

use std::path::Path as FsPath;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::Json;
use quark_systems::{ErrorBody, RepoMergeTarget};

use super::{db, ApiError, AppState};
use crate::engine::native_project::REPOS_DIR;
use crate::provision::{forge_path, name_from_url};

const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The Project's repos with their forge path, default branch and whether
/// their pull requests may merge into any branch.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/merge-targets",
    tag = "projects",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Vec<RepoMergeTarget>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RepoMergeTarget>>, ApiError> {
    let project = db(&state, move |s| s.get_project(&id)).await?;
    let mut out = Vec::new();
    for repo in &project.repos {
        let Some(name) = repo.name.clone().or_else(|| name_from_url(&repo.url)) else {
            continue;
        };
        let clone = project
            .workspace_path
            .as_ref()
            .map(|ws| FsPath::new(ws).join(REPOS_DIR).join(&name));
        let mut path = forge_path(&repo.url);
        let mut default_branch = None;
        if let Some(clone) = clone.filter(|c| c.join(".git").exists()) {
            if path.is_none() {
                path = git(&clone, &["remote", "get-url", "origin"])
                    .await
                    .and_then(|u| forge_path(&u));
            }
            default_branch = git(
                &clone,
                &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
            )
            .await
            .and_then(|r| r.strip_prefix("refs/remotes/origin/").map(str::to_string));
        }
        let any_branch = path
            .as_ref()
            .is_some_and(|p| project.merge_targets.any_branch.contains(p));
        out.push(RepoMergeTarget {
            name,
            path,
            default_branch,
            any_branch,
        });
    }
    Ok(Json(out))
}

/// `git -C dir args`'s trimmed output, or `None` when it fails.
async fn git(dir: &FsPath, args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(list))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::get;
    axum::Router::new().route("/v1/projects/{id}/merge-targets", get(list))
}
