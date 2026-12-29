//! Projects, their repo source and agent configuration.

use std::collections::BTreeSet;

use crate::{Accountable, StartedBy};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A Project: a goal-driven workspace that owns tasks, decisions and PRs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub goal: Option<String>,
    /// Local path of the Project workspace, once it is provisioned or attached.
    pub workspace_path: Option<String>,
    pub status: ProjectStatus,
    /// What is happening now while provisioning, or why provisioning failed.
    pub status_detail: Option<String>,
    /// Code repos in the Project workspace.
    pub repos: Vec<RepoSource>,
    /// Harness, model and effort the coordinator and, by default, workers use.
    pub agent_config: Option<AgentConfig>,
    /// Dispatch preset the Project's `dispatch.yaml` was created from.
    pub dispatch_preset: Option<DispatchPreset>,
    pub delivery: Option<DeliveryPolicy>,
    /// Local path of the Project repo (bare), which holds `project.yaml`,
    /// `dispatch.yaml`, `instructions.md` and `memory/`.
    pub project_repo_path: Option<String>,
    /// Merge this Project's pull requests as soon as they are green, without
    /// asking. Maps to the engine's merge posture for the Project's repos.
    #[serde(default)]
    pub standing_approval: bool,
    /// Minutes after a pull request leaves draft, with its head
    /// unchanged, before standing approval may merge it. `0` (the
    /// default) turns the cooldown off.
    #[serde(default)]
    pub merge_cooldown_minutes: u32,
    /// Forge login whose review or thumbs up on the current head ends
    /// the cooldown early, e.g. `chatgpt-codex-connector`. `None`
    /// means no named reviewer: the cooldown always runs its course.
    #[serde(default)]
    pub merge_cooldown_reviewer: Option<String>,
    /// When a merge re-checks a finished pull request whose base has moved
    /// on. `always` (the default) rebases and re-checks; `same_files`
    /// merges on the checks the head already passed when main changed no
    /// file the pull request changes.
    #[serde(default)]
    pub merge_recheck: MergeRecheck,
    /// Files left out of the `same_files` comparison: a change to one of
    /// these alone, merging cleanly, does not count as main changing the
    /// same file. Defaults to `CHANGELOG.md`.
    #[serde(default = "default_merge_recheck_exempt")]
    pub merge_recheck_exempt: Vec<String>,
    /// Repos whose pull requests may merge into branches other than their
    /// default branch. Empty means every repo's default branch only.
    #[serde(default)]
    pub merge_targets: MergeTargets,
    /// When the Project was archived. An archived Project's coordinator and
    /// workers are stopped and it is left out of `GET /v1/projects` unless
    /// asked for; its data is kept until it is unarchived or deleted.
    #[serde(default)]
    pub archived_at: Option<String>,
    /// Hidden from the left list, All projects and everything that spans
    /// Projects (the decisions inbox, the PR center, next attention and the
    /// palette) until the app menu's "Show hidden projects" is turned on.
    /// Its coordinator and workers keep running: this is what the person
    /// sees, not a lifecycle state like `archived_at`.
    #[serde(default)]
    pub hidden: bool,
    /// The glyph the app shows this Project with, by the name the app knows
    /// it as. Absent means the app's default.
    #[serde(default)]
    pub icon: Option<String>,
    /// The colour that glyph is drawn in, as the app names its colours.
    /// Absent means the app's default.
    #[serde(default)]
    pub icon_color: Option<String>,
    /// The Project this one belongs to, such as a program office over team
    /// Projects. A child reads its parent's plan, decisions and group
    /// memory, and raises cross-team decisions there. One level only.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// What started this Project (its coordinator's first generation);
    /// absent when not known. A creation snapshot, never rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<StartedBy>,
    /// Who was accountable for this Project at creation; absent when
    /// not known. A snapshot, not the live owner (see the owner API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accountable: Option<Accountable>,
    pub created_at: String,
    pub updated_at: String,
}

/// Delete a Project. `confirm_name` must be the Project's name exactly, so a
/// Project is never deleted by its id alone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct DeleteProject {
    pub confirm_name: String,
}

/// Payload of `project.deleted`: the Project is gone with everything Quark
/// kept for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectDeleted {
    pub id: String,
    pub name: String,
}

/// Create a Project.
///
/// With `repos`, the daemon provisions it: clones the repos into a new
/// Project workspace, writes the Project repo and starts the coordinator. The
/// Project is returned with status `provisioning` and moves to `ready` or
/// `failed` (see `project.updated` events). `agent_config` is required then.
///
/// Without `repos`, the Project is only recorded, optionally attached to an
/// existing workspace at `workspace_path`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CreateProject {
    pub name: String,
    pub goal: Option<String>,
    /// Attach an existing workspace instead of provisioning one.
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub repos: Vec<RepoSource>,
    pub agent_config: Option<AgentConfig>,
    /// One of the presets listed by `DispatchPreset`; default `defaults`.
    pub dispatch_preset: Option<DispatchPreset>,
    /// Default `gated`.
    pub delivery: Option<DeliveryPolicy>,
}

/// When a merge re-checks a finished pull request whose base has moved on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeRecheck {
    /// Rebase onto the base's newest commit, push it, and wait for its
    /// checks: today's behaviour.
    #[default]
    Always,
    /// Merge on the checks the head already passed when the base changed
    /// no file the pull request changes and the trial merge is clean;
    /// otherwise rebase and re-check as `always`.
    SameFiles,
}

impl MergeRecheck {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeRecheck::Always => "always",
            MergeRecheck::SameFiles => "same_files",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "always" => Some(MergeRecheck::Always),
            "same_files" => Some(MergeRecheck::SameFiles),
            _ => None,
        }
    }
}

/// The longest a Project may wait out a merge cooldown, in minutes.
pub const MAX_MERGE_COOLDOWN_MINUTES: u32 = 120;

pub fn default_merge_recheck_exempt() -> Vec<String> {
    vec!["CHANGELOG.md".to_string()]
}

/// Partial update; absent fields are left unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateProject {
    pub name: Option<String>,
    pub goal: Option<String>,
    pub workspace_path: Option<String>,
    /// Turn standing approval on or off. Needs the Project's workspace when
    /// the Project has repos.
    pub standing_approval: Option<bool>,
    /// Minutes after leaving draft before standing approval may merge;
    /// `0` turns the cooldown off. At most
    /// [`MAX_MERGE_COOLDOWN_MINUTES`].
    pub merge_cooldown_minutes: Option<u32>,
    /// Forge login whose review or thumbs up on the current head ends
    /// the cooldown early; an empty string clears it.
    pub merge_cooldown_reviewer: Option<String>,
    /// When merges re-check a finished pull request whose base moved on.
    pub merge_recheck: Option<MergeRecheck>,
    /// Files left out of the `same_files` comparison, replacing the list.
    pub merge_recheck_exempt: Option<Vec<String>>,
    /// Replace which repos merge into branches other than their default
    /// branch. Turning one off is refused while an open pull request of it
    /// is based on such a branch.
    pub merge_targets: Option<MergeTargets>,
    /// Hide the Project from the app's lists, or bring it back.
    pub hidden: Option<bool>,
    /// The glyph the Project is shown with; an empty string clears it back
    /// to the app's default.
    pub icon: Option<String>,
    /// The colour that glyph is drawn in; an empty string clears it.
    pub icon_color: Option<String>,
}

/// Which of a Project's repos merge pull requests into branches other than
/// their default branch (quark#373).
///
/// Off (the default), a pull request merges only into its repository's
/// default branch; one based elsewhere is refused. On for a repo, a pull
/// request merges into whatever branch it is based on, through the same
/// guarded merge (rebased onto that branch, its gates re-run, the guardrail
/// keeping that branch green), and counts as landed there. A pull request
/// based on another pull request's branch is still a stack and merges from
/// the bottom up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MergeTargets {
    /// Repos, by forge path (`owner/repo`), whose pull requests may merge
    /// into any branch.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub any_branch: BTreeSet<String>,
}

impl MergeTargets {
    /// Checks repo paths, returning the first problem.
    pub fn validate(&self) -> Result<(), String> {
        for repo in &self.any_branch {
            let parts: Vec<&str> = repo.split('/').collect();
            if parts.len() < 2
                || parts
                    .iter()
                    .any(|p| p.is_empty() || p.contains(char::is_whitespace))
            {
                return Err(format!(
                    "{repo:?} is not a repository path such as owner/repo"
                ));
            }
        }
        Ok(())
    }
}

/// One of a Project's repos as its merge settings show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoMergeTarget {
    /// The repo's name in the Project.
    pub name: String,
    /// Its forge path (`owner/repo`): from its URL, or for a local folder
    /// from its clone's `origin`. `None` when it has no forge remote, so its
    /// pull requests are not Quark's to merge.
    pub path: Option<String>,
    /// Its default branch, when its clone knows it.
    pub default_branch: Option<String>,
    /// Its pull requests may merge into any branch.
    pub any_branch: bool,
}

/// Where a Project is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    /// Repos are being cloned, the workspace seeded or the coordinator started.
    Provisioning,
    Ready,
    /// Provisioning stopped; `status_detail` says at which step and why.
    Failed,
}

impl ProjectStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectStatus::Provisioning => "provisioning",
            ProjectStatus::Ready => "ready",
            ProjectStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> ProjectStatus {
        match s {
            "provisioning" => ProjectStatus::Provisioning,
            "failed" => ProjectStatus::Failed,
            _ => ProjectStatus::Ready,
        }
    }
}

/// A forge repo in a Project workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoSource {
    /// Clone URL (https, ssh, scp-like or an absolute local path).
    pub url: String,
    /// Short name, unique in the Project; derived from the URL when absent.
    pub name: Option<String>,
}

/// A harness with its model and effort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentConfig {
    /// Harness id, e.g. `claude-code`, `codex`, `pi`.
    pub harness: String,
    pub model: Option<String>,
    /// `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: Option<String>,
    /// Account pool to run under: one of the harness's accounts in this pool
    /// is chosen per task (see `Account.pools`). Absent runs under the
    /// harness's default account.
    #[serde(default)]
    pub pool: Option<String>,
}

/// How a Project's changes reach a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryPolicy {
    /// Every change passes the verification gate before its PR is opened.
    Gated,
    /// Workers open the PR directly; CI is the only check.
    Direct,
}

/// Starting dispatch rules for a new Project. Both route to the Project's
/// agent config; rules can be edited afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DispatchPreset {
    /// The Project follows the default dispatch rules until it saves rules of
    /// its own.
    Defaults,
    /// Every task uses the agent config.
    Single,
    /// Trivial mechanical edits run at low effort; everything else uses the
    /// agent config.
    LightTrivial,
}

impl DispatchPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            DispatchPreset::Defaults => "defaults",
            DispatchPreset::Single => "single",
            DispatchPreset::LightTrivial => "light_trivial",
        }
    }
}
