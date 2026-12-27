//! Project bundles: one Project, or the parts of one, packed so another
//! Quark (Local or a Quark Cluster) can import it (quark#614).
//!
//! A bundle is a gzipped tar of this layout:
//!
//! ```text
//! manifest.json                     BundleManifest: format, source, each target with counts and hashes
//! targets/<dir>/project.json        BundleProject: settings, repos, agent config
//! targets/<dir>/project.git         git bundle of the Project repo (instructions, dispatch rules, memory/, library/)
//! targets/<dir>/lfs/<oid>           Git LFS objects the Project repo points to
//! targets/<dir>/issues.jsonl        Beads issues as `bd export` writes them (labels, dependencies, comments)
//! targets/<dir>/memories.jsonl      Beads memories, the `"_type":"memory"` lines of the same export
//! targets/<dir>/decisions.jsonl     Decisions, open and answered, one per line
//! targets/<dir>/memory-proposals.jsonl  Memory proposals still waiting for review
//! ```
//!
//! Sign-ins, API keys and tokens are never in a bundle.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    AgentConfig, DeliveryPolicy, DispatchPreset, ImportCount, ImportOutcome, MergeTargets,
    RepoSource,
};

/// The `format` of every bundle this version writes.
pub const BUNDLE_FORMAT: &str = "quark.project.v1";

/// The `format` of a bundle that holds a group of Projects, each keeping its
/// id. A separate format, so a Quark that would give them new ids refuses it.
pub const GROUP_FORMAT: &str = "quark.group.v1";

/// `manifest.json`: what a bundle holds and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BundleManifest {
    /// [`BUNDLE_FORMAT`], or [`GROUP_FORMAT`] for a group of Projects.
    pub format: String,
    /// When the bundle was written (RFC 3339 UTC).
    pub exported_at: String,
    pub source: BundleSource,
    /// One entry per Project the bundle makes. An export of a whole Project
    /// has one.
    pub targets: Vec<BundleTarget>,
    /// Dependencies between issues that a split put in different Projects.
    /// Importing records each as a link between the two Projects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<BundleLink>,
    /// What a split assigned to no target: it stays in the source Project.
    #[serde(default)]
    pub left_behind: BundleCounts,
    /// What the export found that a move should know about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<PreflightCheck>,
    /// The directory of the target the others belong to; importing makes
    /// it their parent Project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// Something a move or import should know about before it goes ahead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PreflightCheck {
    pub level: CheckLevel,
    /// What kind of finding: `repo_resolved`, `repo_local`,
    /// `memory_host_bound`, `workers_running`, `issue_in_work`,
    /// `access_stays`, `linked_outside`, `coordinator_switched`, `dispatch_rebuilt` or
    /// `no_agent`. For a transfer also `issue_id_taken`, `decision_open`,
    /// `has_teams`, `memory_renamed`, `file_renamed`, `repos_added` and
    /// `settings_stay`.
    pub code: String,
    /// The target directory it is about, when it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckLevel {
    /// Worth knowing; the import goes ahead.
    Warn,
    /// Stops the target from being imported until it is fixed.
    Block,
}

/// A dependency between two issues that a split put in different Projects:
/// `issue` (in target `target`) depends on `depends_on`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BundleLink {
    /// The target directory holding `issue`; empty when it stays in the
    /// Project, which only a split where it lives lists.
    pub target: String,
    pub issue: String,
    /// The target directory holding `depends_on`; absent when it stays in
    /// the source Project.
    pub depends_on_target: Option<String>,
    pub depends_on: String,
    /// The Beads dependency type, such as `blocks`.
    pub kind: String,
    /// The blocker had closed when the bundle was written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resolved: bool,
}

/// How to split a Project into several (quark#614): what each new Project
/// takes. Each issue, memory, decision and artifact goes to at most one
/// target. What no target takes stays in the source Project, unless a
/// target has `rest` set and takes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SplitSpec {
    pub targets: Vec<SplitTarget>,
    /// The name of the target the others belong to, such as a program
    /// office: importing makes it their parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// One Project a split makes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SplitTarget {
    pub name: String,
    /// Its goal; the source Project's when absent.
    #[serde(default)]
    pub goal: Option<String>,
    /// Its repos, by name; all of the source Project's when absent.
    #[serde(default)]
    pub repos: Option<Vec<String>>,
    /// Issues by id.
    #[serde(default)]
    pub issues: Vec<String>,
    /// Issues carrying any of these labels.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Beads memories by key.
    #[serde(default)]
    pub memories: Vec<String>,
    /// Decisions by id.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Memory proposals by id.
    #[serde(default)]
    pub memory_proposals: Vec<String>,
    /// Library artifacts by id.
    #[serde(default)]
    pub artifacts: Vec<String>,
    /// Also take everything no other target takes. At most one target may.
    #[serde(default)]
    pub rest: bool,
    /// Its `instructions.md`, replacing the source Project's in its Project
    /// repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Where a split or transfer plan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitState {
    /// Written, and still open to changes.
    Proposed,
    /// Being applied, or stopped part way; apply it again to finish, or
    /// undo it.
    Applying,
    /// Done: the teams are made, or the other Project has the work.
    Applied,
}

impl SplitState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Applying => "applying",
            Self::Applied => "applied",
        }
    }
}

/// `GET /v1/projects/{id}/split`: the plan to split a Project into teams
/// where it lives. The Project itself becomes the program office and keeps
/// what no team takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ProjectSplit {
    pub project_id: String,
    /// Goes up on every change.
    pub revision: i64,
    pub state: SplitState,
    pub spec: SplitSpec,
    /// Who changed it last: `coordinator`, or a person.
    pub updated_by: String,
    pub updated_at: String,
    /// The teams it made, once it is being applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub teams: Vec<MovedTarget>,
    /// It is being applied or undone right now. `applying` without it means
    /// the split stopped part way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub running: bool,
}

/// `GET /v1/projects/{id}/split/preview`: what the plan would do now, and
/// where each item goes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SplitPreview {
    #[serde(flatten)]
    pub manifest: BundleManifest,
    /// Every issue, memory and library file of the Project.
    pub items: Vec<SplitItem>,
}

/// One thing a split or transfer hands over, or leaves where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SplitItem {
    pub kind: SplitItemKind,
    /// The issue's id, the memory's key or the artifact's id.
    pub id: String,
    /// The issue's or artifact's title, or how the memory starts.
    pub title: String,
    /// The directory of the target that takes it; absent when it stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// An issue's labels, by which a target may take it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// The issue is closed, or the decision answered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    /// The issue has a worker on it, or a pull request that is not landed,
    /// so it cannot change Projects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_work: bool,
    /// The task working on it, once the board shows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// In a transfer: its key or slug in the other Project, when the one it
    /// has here is taken there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrives_as: Option<String>,
    /// In a transfer: the other Project remembers the same already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub known_there: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitItemKind {
    Issue,
    Memory,
    Artifact,
    /// Only in a transfer: a split leaves decisions where they are.
    Decision,
}

/// `GET /v1/projects/{id}/split/undo`: what undoing the split would leave
/// behind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UndoSplitPreview {
    /// Teams that have done work since; it stays in them, archived.
    pub since: Vec<TeamWork>,
    /// Titles of tasks whose workers must finish or be cancelled first.
    pub at_work: Vec<String>,
}

/// What a team has done since a split made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TeamWork {
    pub project_id: String,
    pub name: String,
    pub tasks: usize,
    /// Issues new or changed since.
    pub issues: usize,
}

/// `POST /v1/projects/{id}:split`: apply the plan.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApplySplit {
    /// The plan's revision, as reviewed.
    pub revision: i64,
    /// Seconds each team may take to be set up; default 120.
    #[serde(default)]
    pub wait_secs: Option<u64>,
}

/// `POST /v1/projects/{id}:unsplit`: undo an applied split.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UndoSplit {
    /// Undo it although teams have done work since, which stays in the
    /// archived teams.
    #[serde(default)]
    pub discard_work: bool,
}

/// What applying a split did.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SplitReport {
    /// `applied`, or `applying` while a team is still being set up (apply
    /// again to finish).
    pub split: ProjectSplit,
    /// How each team was made.
    pub import: ProjectImportReport,
}

/// `PUT /v1/projects/{id}/split`: write the plan, or change it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveProjectSplit {
    pub spec: SplitSpec,
    /// The revision this changes; 0, the default, for a first plan.
    #[serde(default)]
    pub revision: i64,
}

/// The Project a bundle was taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BundleSource {
    pub project_id: String,
    pub project_name: String,
    /// The quarkd version that wrote the bundle.
    pub quarkd_version: String,
}

/// One Project the bundle makes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BundleTarget {
    /// The new Project's name.
    pub name: String,
    /// Its directory under `targets/`.
    pub dir: String,
    /// In a group's bundle, the id the Project keeps, or the one a split
    /// where it lives gives the team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// In a group's bundle, whether the Project was archived; it arrives
    /// archived too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The Project repo's `main` at export time; absent when the Project has
    /// no Project repo yet.
    pub project_repo_head: Option<String>,
    pub counts: BundleCounts,
    /// SHA-256 (hex) of each file under the target's directory, by path
    /// relative to it. Empty in a dry run.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// How much of each kind a target holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BundleCounts {
    pub issues: usize,
    pub open_issues: usize,
    pub memories: usize,
    pub decisions: usize,
    pub open_decisions: usize,
    pub memory_proposals: usize,
    /// Library artifacts in the Project repo.
    pub artifacts: usize,
    pub lfs_objects: usize,
}

/// `project.json`: the Project's own settings, without its id, paths or
/// anything that only holds on the machine it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BundleProject {
    pub name: String,
    pub goal: Option<String>,
    pub repos: Vec<RepoSource>,
    pub agent_config: Option<AgentConfig>,
    pub dispatch_preset: Option<DispatchPreset>,
    pub delivery: Option<DeliveryPolicy>,
    #[serde(default)]
    pub standing_approval: bool,
    #[serde(default)]
    pub merge_targets: MergeTargets,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_color: Option<String>,
    /// The memory charter every session reads first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_charter: Option<String>,
}

/// What importing a bundle did, or with `dry_run` would do, per target.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectImportReport {
    pub source: BundleSource,
    pub dry_run: bool,
    pub targets: Vec<ImportedTarget>,
    /// Dependencies between the targets' issues (or on issues left in the
    /// source Project), recorded as links between Projects.
    #[serde(default)]
    pub links: ImportCount,
}

/// One target of a bundle and what became of it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportedTarget {
    pub name: String,
    /// The Project it made. A one-target bundle keeps the source Project's
    /// id; each target of a split gets a new one.
    pub project_id: String,
    /// `created`, or `existing` when an earlier import made it.
    pub project: String,
    pub outcome: ImportOutcome,
    /// Why, when `pending` or `not_imported`.
    pub detail: Option<String>,
    /// Whether the Project repo (instructions, dispatch rules, memory,
    /// library) came from the bundle.
    pub project_repo: ImportOutcome,
    pub issues: ImportCount,
    pub memories: ImportCount,
    pub decisions: ImportCount,
    pub memory_proposals: ImportCount,
    pub lfs_objects: usize,
    /// Whether `dispatch.yaml` was rebuilt for the agents here.
    #[serde(default = "not_imported")]
    pub dispatch: ImportOutcome,
    /// What preflight found for this target.
    #[serde(default)]
    pub checks: Vec<PreflightCheck>,
}

fn not_imported() -> ImportOutcome {
    ImportOutcome::NotImported
}

/// A dependency between issues in two Projects: `issue_id` in `project_id`
/// depends on `depends_on_issue` in `depends_on_project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectLink {
    pub project_id: String,
    pub issue_id: String,
    pub depends_on_project: String,
    pub depends_on_issue: String,
    /// The Beads dependency type, such as `blocks`.
    pub kind: String,
    pub created_at: String,
    /// The Beads gate that keeps the waiting issue out of the ready list,
    /// when its Project keeps its issues in Beads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    /// When the blocker closed and the link stopped holding the issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    /// The waiting issue's title, when `GET /v1/projects/{id}/links` could
    /// read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_title: Option<String>,
    /// The blocker's title, when it could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on_title: Option<String>,
}

/// `POST /v1/projects/{id}/links`: make an issue in this Project wait for
/// an issue in another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewProjectLink {
    pub issue_id: String,
    /// The other Project's id.
    pub depends_on_project: String,
    pub depends_on_issue: String,
}

/// Where a Project moved to. While `returned_at` is absent the Project is
/// frozen where it was: archived, with its coordinator stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectMove {
    pub project_id: String,
    /// The Quark it moved to: its base URL, such as a Cluster's gateway.
    pub moved_to: String,
    pub moved_at: String,
    /// How many times this Project has moved from here.
    pub generation: i64,
    /// When the move was undone and the Project unfrozen here.
    pub returned_at: Option<String>,
    /// For a move as a split: the Projects it made at the target. Empty
    /// when the whole Project moved, keeping its id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<MovedTarget>,
    /// The program office's id, when the Project moved with its group.
    /// Undoing the move or moving back takes the whole group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// `GET /v1/projects/{id}/split-plan`: the split the Project's plan makes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SplitPlan {
    /// The plan's folder.
    pub dir: String,
    pub spec: SplitSpec,
    /// Memories several teams list, which go to the program office.
    pub shared_memories: usize,
    /// Library files several teams list, which go to the program office.
    pub shared_artifacts: usize,
    /// Teams whose `project.yaml` is not valid YAML and was read line by
    /// line.
    pub lenient: Vec<String>,
}

/// A Project a split move made at the target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovedTarget {
    pub project_id: String,
    pub name: String,
}

/// `POST /v1/projects/{id}:move`: move the Project to another Quark.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MoveProject {
    /// The target Quark's base URL, such as a Cluster's gateway
    /// (`https://…/dp/<id>`). The bundle goes to its
    /// `/v1/projects/{id}/import`.
    pub to: String,
    /// A short-lived token for the target, sent as a bearer token. Used for
    /// this move only and never stored.
    pub token: String,
    /// Seconds the target may take to set the Project up; default 300.
    #[serde(default)]
    pub wait_secs: Option<u64>,
    /// Move as these Projects instead of as one, such as teams and the
    /// program office they belong to: the bundle goes to the target's
    /// `/v1/imports/project`, and this Project is frozen once every one of
    /// them is imported.
    #[serde(default)]
    pub split: Option<SplitSpec>,
    /// Move the program office this Project is or belongs to, with all its
    /// teams. Without it a Project in a group is refused.
    #[serde(default)]
    pub group: bool,
}

/// `POST /v1/projects/{id}:unmove`: undo a move while nothing has happened
/// at the target. The target's copy is archived first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnmoveProject {
    /// A short-lived token for the target, to archive its copy.
    pub token: String,
}

/// `POST /v1/projects/{id}:return`: Move back. The target's copy is
/// archived, its latest state brought back here, and the Project here runs
/// again.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReturnProject {
    /// A short-lived token for the target, to archive and export its copy.
    pub token: String,
    /// Seconds to wait for Beads here; default 300.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_secs: Option<u64>,
}

/// What Move back did.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReturnReport {
    /// This Quark's import of the target's copy.
    pub import: ProjectImportReport,
    /// The move, now returned.
    pub moved: ProjectMove,
}

/// What a move did.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MoveReport {
    /// The target's import report.
    pub import: ProjectImportReport,
    /// The move, once the Project is frozen here; absent while the target
    /// is still setting it up (move again to finish).
    pub moved: Option<ProjectMove>,
}
