//! A Project's activity: one timeline of everything that moved it, from
//! what people said and what the coordinator thought and did to workers
//! starting and finishing, pull requests, decisions, memories, issues and
//! artifacts. Folded from the daemon's event stream, newest first.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// One page of a Project's activity, or of every Project's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ActivityPage {
    /// Newest first.
    pub entries: Vec<ActivityEntry>,
    /// The newest event the timeline has read. Send it back as `after` to
    /// get only what happened since.
    pub head: i64,
    /// Older entries exist: send the last entry's `seq` as `before`.
    pub more: bool,
}

/// One moment in a Project's run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ActivityEntry {
    /// The event's `seq`: unique and in time order.
    pub seq: i64,
    /// When it happened (RFC 3339).
    pub at: String,
    pub project_id: String,
    pub kind: ActivityKind,
    pub actor: ActivityActor,
    /// One sentence saying what happened, written for people.
    pub text: String,
    /// Longer Markdown, such as a coordinator reply or its reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub status: ActivityStatus,
    /// What the entry is about, for chips and links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<ActivityRef>,
}

/// What kind of moment an entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A person wrote to the coordinator.
    Message,
    /// The coordinator wrote to the person.
    Reply,
    /// The coordinator's visible reasoning.
    Thinking,
    /// The coordinator steered, answered, relaunched, cancelled or cleared
    /// workers, or resolved a comment.
    Orchestration,
    /// A worker was started.
    TaskStarted,
    /// A worker reported progress.
    TaskReport,
    /// A worker finished, failed, was blocked, paused or cancelled.
    TaskDone,
    TaskFailed,
    TaskBlocked,
    TaskCancelled,
    /// Someone is asked to decide; the entry's `decision` ref names it.
    DecisionOpened,
    DecisionAnswered,
    PrOpened,
    /// New commits on an open pull request.
    PrUpdated,
    PrMerged,
    PrClosed,
    ChecksFailed,
    ChecksPassed,
    /// A check was cancelled before it finished: not a failure.
    ChecksCancelled,
    /// A memory was proposed; the entry's `memory` ref names it.
    MemoryProposed,
    /// A memory proposal was kept, discarded or filed as an issue.
    MemoryDecided,
    IssueCreated,
    IssueClosed,
    ArtifactPublished,
    ArtifactUpdated,
    /// The automation engine told the person something.
    Notice,
}

/// Who did it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ActivityActor {
    pub kind: ActorKind,
    /// A person's name, or the worker's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The worker's task, so clients can draw each worker in its own lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Person,
    Coordinator,
    Worker,
    /// Quark itself: forges, checks, automation.
    Quark,
}

/// How the moment reads at a glance. Clients still show the words: status
/// is never carried by color alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    Info,
    /// Work in progress when it was logged.
    Running,
    Ok,
    Failed,
    /// Waiting on a person when it was logged: check the ref's current state.
    NeedsYou,
}

/// Something an entry is about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ActivityRef {
    pub kind: ActivityRefKind,
    pub id: String,
    /// What to show on its chip.
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityRefKind {
    Task,
    PullRequest,
    Decision,
    Memory,
    Issue,
    Artifact,
}
