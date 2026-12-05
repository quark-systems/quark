//! Projects, their repo source and agent configuration.

use std::collections::BTreeMap;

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
    /// The branches the engine may merge this Project's pull requests into,
    /// per repo. Empty means each repo's default branch only.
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

/// Partial update; absent fields are left unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateProject {
    pub name: Option<String>,
    pub goal: Option<String>,
    pub workspace_path: Option<String>,
    /// Turn standing approval on or off. Needs the Project's workspace when
    /// the Project has repos.
    pub standing_approval: Option<bool>,
    /// Replace the Project's merge targets. Refused while an open pull
    /// request targets a branch this takes away.
    pub merge_targets: Option<MergeTargets>,
    /// Hide the Project from the app's lists, or bring it back.
    pub hidden: Option<bool>,
    /// The glyph the Project is shown with; an empty string clears it back
    /// to the app's default.
    pub icon: Option<String>,
    /// The colour that glyph is drawn in; an empty string clears it.
    pub icon_color: Option<String>,
}

/// The branches the engine may merge a Project's pull requests into.
///
/// A repository's default branch is always a target. A pull request whose
/// base is another target merges into that base with the full guarded
/// merge (rebase, gates, guardrail) run against it; one whose base is no
/// target is refused. Unset, every repo merges to its default branch only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MergeTargets {
    /// The branch new tasks start from and open pull requests against in
    /// every repo that sets no default of its own. It is a target in every
    /// repo. Absent: each repo's default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Standing approval per target branch in every repo, over the
    /// Project's own `standing_approval`. A repo's entry wins over this.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub standing_approval: BTreeMap<String, bool>,
    /// Per repository, by its forge path (`owner/repo`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repos: BTreeMap<String, RepoMergeTargets>,
}

/// One repository's merge targets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoMergeTargets {
    /// Branches besides the default branch that pull requests may merge
    /// into.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    /// The branch new tasks in this repo start from and open pull requests
    /// against, over the Project's `default`. It is a target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Standing approval per target branch in this repo, over the
    /// Project-wide entry and the Project's `standing_approval`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub standing_approval: BTreeMap<String, bool>,
}

impl MergeTargets {
    /// The branch new tasks in `repo` (`owner/repo`) start from, when one
    /// is set.
    pub fn default_for(&self, repo: Option<&str>) -> Option<&str> {
        repo.and_then(|r| self.repos.get(r))
            .and_then(|r| r.default.as_deref())
            .or(self.default.as_deref())
    }

    /// The branches `repo` may merge into besides its default branch,
    /// sorted and without repeats.
    pub fn allowed_for(&self, repo: &str) -> Vec<String> {
        let mut out: Vec<String> = self.default.iter().cloned().collect();
        if let Some(r) = self.repos.get(repo) {
            out.extend(r.allowed.iter().cloned());
            out.extend(r.default.iter().cloned());
        }
        out.sort();
        out.dedup();
        out
    }

    /// Checks branch and repo names, returning the first problem.
    pub fn validate(&self) -> Result<(), String> {
        let branch = |b: &str| -> Result<(), String> {
            let bad = b.is_empty()
                || b.len() > 255
                || b.starts_with('-')
                || b.starts_with('/')
                || b.ends_with('/')
                || b.ends_with('.')
                || b.ends_with(".lock")
                || b.contains("..")
                || b.contains("//")
                || b.contains("@{")
                || b.chars()
                    .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
            if bad {
                Err(format!("{b:?} is not a branch name"))
            } else {
                Ok(())
            }
        };
        for b in self.default.iter().chain(self.standing_approval.keys()) {
            branch(b)?;
        }
        for (repo, r) in &self.repos {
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
            for b in r
                .allowed
                .iter()
                .chain(&r.default)
                .chain(r.standing_approval.keys())
            {
                branch(b)?;
            }
        }
        Ok(())
    }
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
