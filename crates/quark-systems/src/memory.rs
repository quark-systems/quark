//! Project and user memory: entries, proposals and commits.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Where a memory proposal came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemorySource {
    /// The task's worker reported it.
    Worker,
    /// The Project coordinator added it for a finished task.
    Coordinator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryProposalState {
    /// A worker's learning the coordinator has not vetted yet; the user
    /// can still decide it.
    Triage,
    /// Waiting for the user's review.
    Proposed,
    Accepted,
    Rejected,
    /// Filed as an issue instead: it was work, not a fact to keep.
    Filed,
    /// Withdrawn by the coordinator that proposed it, or dropped by the
    /// coordinator when vetting a worker's, with its `reason`.
    Withdrawn,
}

impl MemoryProposalState {
    /// Not decided yet: with the coordinator or with the user.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            MemoryProposalState::Triage | MemoryProposalState::Proposed
        )
    }
}

/// What the coordinator does with a worker's learning when it vets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryVerdict {
    /// Send it on for the user's review, with `text` in place of the
    /// worker's when given; `replaces` names the memories it takes the
    /// place of.
    Endorse {
        text: Option<String>,
        replaces: Vec<String>,
    },
    /// It was work: the coordinator filed it as this issue.
    File { issue: String },
    /// Not worth keeping.
    Drop,
}

/// What a proposal would do to Project memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChange {
    /// Keep a new memory.
    #[default]
    Add,
    /// Replace the text of the memory named by `target`.
    Revise,
    /// Remove the memory named by `target`.
    Forget,
}

/// What a learning rests on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryEvidence {
    /// The task it was learned in.
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    /// The task's pull request when the learning was proposed.
    pub pull_request_url: Option<String>,
    /// Files the learning is about: the ones the report names, else the
    /// files the task changed.
    #[serde(default)]
    pub files: Vec<String>,
}

/// One accepted memory entry: a file under the Project repo's `memory/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryEntry {
    /// The file name without its extension.
    pub id: String,
    pub project_id: String,
    /// Path in the Project repo, e.g. `memory/2026-10-02-run-the-gates.md`.
    pub path: String,
    pub text: String,
    #[serde(default)]
    pub evidence: MemoryEvidence,
    pub source: Option<MemorySource>,
    /// When it was learned (RFC 3339 UTC); absent for a file written by hand
    /// without one.
    pub date: Option<String>,
    pub accepted_at: Option<String>,
    pub accepted_by: Option<String>,
    /// The proposal it was accepted from.
    pub proposal_id: Option<String>,
    /// The Project repo commit that added it, when known.
    pub commit: Option<String>,
    /// Its key in the Project's Beads memories (`bd remember`), when it was
    /// accepted into Beads rather than committed to `memory/`.
    #[serde(default)]
    pub beads_key: Option<String>,
}

/// A learning from a finished task, waiting for review before it becomes
/// Project memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryProposal {
    pub id: String,
    pub project_id: String,
    /// The text as proposed, or as accepted when it was edited.
    pub text: String,
    pub evidence: MemoryEvidence,
    pub source: MemorySource,
    pub state: MemoryProposalState,
    /// When it was proposed (RFC 3339 UTC).
    pub proposed_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    /// The entry it became, once accepted.
    pub entry: Option<MemoryEntry>,
    /// The issue it was filed as, once filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<String>,
    /// What accepting it does: add a memory (with `text`), revise the
    /// memory `target` to `text`, or forget `target`.
    #[serde(default)]
    pub change: MemoryChange,
    /// The Beads memory key a revision or a forget is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Why the coordinator proposed the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The Beads memories it takes the place of: accepting it moves them to
    /// the archive, naming this one as what replaced them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
}

/// Accept a memory proposal, optionally edited.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AcceptMemoryProposal {
    /// The text to keep instead of the proposed one.
    #[serde(default)]
    pub text: Option<String>,
    /// Who is accepting: one line of at most 128 bytes. Absent or null means
    /// the daemon's own user (`$USER`).
    #[serde(default)]
    pub decided_by: Option<String>,
    /// Who should know; `project` when absent.
    #[serde(default)]
    pub scope: Option<MemoryScope>,
}

/// Who an accepted learning is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    /// This Project: its Beads memories, or `memory/` in the Project repo
    /// while it has no Beads database.
    #[default]
    Project,
    /// Every Project of this user: user-level memory.
    User,
    /// Anyone working in the repo: kept as Project memory, and the
    /// coordinator is asked for a pull request adding it to `AGENTS.md`.
    Repo,
}

/// File a memory proposal as an issue in the Project's Beads database: it
/// describes work to do, not a fact to keep.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FileMemoryProposal {
    /// The issue's title; absent means the start of the proposal's text.
    #[serde(default)]
    pub title: Option<String>,
    /// The text to file instead of the proposed one.
    #[serde(default)]
    pub text: Option<String>,
    /// `bug`, `task`, `feature` or `chore`; `task` when absent.
    #[serde(default)]
    pub issue_type: Option<String>,
    /// 0 (highest) to 4; 2 when absent.
    #[serde(default)]
    pub priority: Option<u8>,
    /// Who is filing it, as for [`AcceptMemoryProposal::decided_by`].
    #[serde(default)]
    pub decided_by: Option<String>,
}

/// Reject a memory proposal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RejectMemoryProposal {
    /// Who is rejecting, as for [`AcceptMemoryProposal::decided_by`].
    #[serde(default)]
    pub decided_by: Option<String>,
}

/// One entry of user-level memory: a file under `~/.quark/memory/`, which
/// every Project's coordinator reads. A file written by hand carries only
/// `id`, `path` and `text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UserMemoryEntry {
    /// The file name without its extension.
    pub id: String,
    /// Absolute path of the file on this machine.
    pub path: String,
    pub text: String,
    #[serde(default)]
    pub evidence: MemoryEvidence,
    pub source: Option<MemorySource>,
    /// When it was learned (RFC 3339 UTC).
    pub date: Option<String>,
    /// The Project it was promoted from.
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    /// The Project memory entry it was promoted from.
    pub entry_id: Option<String>,
    /// The Project repo commit that added that entry, when known.
    pub commit: Option<String>,
    pub promoted_at: Option<String>,
    pub promoted_by: Option<String>,
}

/// Promote a Project memory entry to user-level memory.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PromoteMemoryEntry {
    /// Who is promoting, as for [`AcceptMemoryProposal::decided_by`].
    #[serde(default)]
    pub promoted_by: Option<String>,
}

/// A Project repo commit that touched `memory/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryCommit {
    pub commit: String,
    pub subject: String,
    pub author: Option<String>,
    /// When it was committed (RFC 3339).
    pub date: Option<String>,
    /// Unified diff of what it changed under `memory/`.
    pub patch: String,
}

/// What a memory is, which decides how fast it fades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// How work is to be done here. Never fades.
    Rule,
    /// Something true of the system.
    Fact,
    /// A trap, and the way around it.
    Gotcha,
    /// How things stood at one moment: a status, a version, a count.
    Snapshot,
}

/// How a memory left the ones in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryArchiveReason {
    /// A newer memory says otherwise.
    Superseded,
    /// Another memory says the same.
    Merged,
    /// It was only true for a while.
    Expired,
    /// The repo's docs say it now.
    MovedToDocs,
    /// Someone forgot it.
    Forgotten,
}

/// What Quark knows about a memory beside its text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryDetails {
    pub kind: MemoryKind,
    pub topic: Option<String>,
    /// 0 to 1: how much it still counts, fading with age by its kind and
    /// less the more it is read.
    pub strength: f64,
    /// Since when it is known to be true (RFC 3339 UTC).
    pub valid_from: String,
    /// When it was last checked against the code.
    pub verified_at: Option<String>,
    /// How often a session read it in full.
    pub reads: u32,
    pub last_read: Option<String>,
    /// The latest tasks that read it, newest last.
    pub used_in: Vec<String>,
    /// The archived memories it took the place of.
    pub replaced: Vec<String>,
}

/// A memory no session gets any more, kept with its text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArchivedMemory {
    pub key: String,
    pub value: String,
    pub kind: MemoryKind,
    pub topic: Option<String>,
    pub reason: MemoryArchiveReason,
    /// The memory that took its place, if one did.
    pub superseded_by: Option<String>,
    pub valid_from: String,
    /// When it was archived (RFC 3339 UTC).
    pub valid_to: String,
    pub reads: u32,
}

/// Correct what Quark thinks a memory is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UpdateMemoryDetails {
    #[serde(default)]
    pub kind: Option<MemoryKind>,
    /// Empty clears it.
    #[serde(default)]
    pub topic: Option<String>,
}

/// What the curator proposes to do with memories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurationAction {
    /// `keep` says it newer: archive `keys`.
    Supersede,
    /// They say the same: `keep` gets `text`, and `keys` are archived.
    Merge,
    /// No longer true: archive `keys`.
    Expire,
    /// Checked and still true: `keys` count as fresh again.
    Verify,
    /// Belongs in the repo's docs: ask the coordinator for a pull request.
    Graduate,
    /// `text` becomes the Project's charter.
    Charter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurationState {
    /// Waiting for the user.
    Proposed,
    Accepted,
    Declined,
    /// A later run took its place.
    Lapsed,
}

/// One change the curator proposes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CurationItem {
    pub id: String,
    pub action: CurationAction,
    /// The memories it is about, by key.
    pub keys: Vec<String>,
    /// The memory that stays, for a supersede or merge.
    pub keep: Option<String>,
    /// The merged memory's text, or the charter.
    pub text: Option<String>,
    pub why: String,
    pub state: CurationState,
    pub created_at: String,
    pub decided_at: Option<String>,
    /// `curator` when automatic archiving applied it.
    pub decided_by: Option<String>,
    /// Who last changed the proposed text, or asked an agent to. A run of
    /// the curator leaves such a proposal waiting.
    #[serde(default)]
    pub edited_by: Option<String>,
    /// Whether an agent is revising the text now.
    #[serde(default)]
    pub revising: bool,
    /// Why the last revision by an agent changed nothing.
    #[serde(default)]
    pub revise_error: Option<String>,
}

/// What every session of a Project is told first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryCharter {
    /// Markdown.
    pub text: String,
    pub updated_at: String,
    pub updated_by: String,
}

/// The curator of a Project's memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryCurator {
    /// Whether it runs by itself, at night and after many new memories.
    pub enabled: bool,
    /// Whether it archives what is replaced or expired without asking.
    pub auto_archive: bool,
    pub running: bool,
    pub last_run: Option<String>,
    /// What the last run did, in a sentence.
    pub last_note: Option<String>,
    pub charter: Option<MemoryCharter>,
    /// What waits for the user, then the latest decided.
    pub items: Vec<CurationItem>,
}

/// Change the curator's settings; an absent field stays.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UpdateMemoryCurator {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub auto_archive: Option<bool>,
}

/// Write the charter; empty removes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WriteMemoryCharter {
    pub text: String,
}

/// Decide some of what the curator proposes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DecideCuration {
    #[serde(default)]
    pub accept: Vec<String>,
    #[serde(default)]
    pub decline: Vec<String>,
}

/// Change the text of a charter the curator proposes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EditCuration {
    /// Markdown, at most 8 KB.
    pub text: String,
}

/// Ask an agent to revise a charter the curator proposes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviseCuration {
    /// What to change, in the user's words.
    pub note: String,
}

/// Where the memories in force stand on a map of what they say. Both ways
/// run from 0 to 1.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryMap {
    pub points: Vec<MemoryPoint>,
    pub topics: Vec<MemoryTopicPlace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryPoint {
    pub key: String,
    pub x: f64,
    pub y: f64,
}

/// The middle of a topic's memories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MemoryTopicPlace {
    pub topic: String,
    pub memories: u32,
    pub x: f64,
    pub y: f64,
}
