//! Tasks, their activity log, changes and decisions.

use crate::{AccountFailover, Accountable, StartedBy};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What a task delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Produces a code change and usually a pull request.
    Ship,
    /// Produces a report, never a pull request.
    Scout,
    /// Reads another task's pull request for the review loop. Left out of
    /// task lists; a round names its review task.
    Review,
}

/// Neutral task lifecycle state. Engine adapters map their own states onto
/// these; anything they cannot classify is `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    NeedsDecision,
    Blocked,
    Paused,
    InReview,
    Done,
    /// The worker or the engine failed; the worktree is kept.
    Failed,
    /// A person or the coordinator stopped the task on purpose; the
    /// worktree is kept and a relaunch picks the task up again.
    Cancelled,
    Unknown,
}

impl TaskState {
    /// Done, failed or cancelled: no worker runs for it and none is
    /// started again unless someone relaunches it.
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            TaskState::Done | TaskState::Failed | TaskState::Cancelled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Running => "running",
            TaskState::NeedsDecision => "needs_decision",
            TaskState::Blocked => "blocked",
            TaskState::Paused => "paused",
            TaskState::InReview => "in_review",
            TaskState::Done => "done",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
            TaskState::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> TaskState {
        match s {
            "queued" => TaskState::Queued,
            "running" => TaskState::Running,
            "needs_decision" => TaskState::NeedsDecision,
            "blocked" => TaskState::Blocked,
            "paused" => TaskState::Paused,
            "in_review" => TaskState::InReview,
            "done" => TaskState::Done,
            "failed" => TaskState::Failed,
            "cancelled" => TaskState::Cancelled,
            _ => TaskState::Unknown,
        }
    }
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Ship => "ship",
            TaskKind::Scout => "scout",
            TaskKind::Review => "review",
        }
    }

    pub fn parse(s: &str) -> Option<TaskKind> {
        match s {
            "ship" => Some(TaskKind::Ship),
            "scout" => Some(TaskKind::Scout),
            "review" => Some(TaskKind::Review),
            _ => None,
        }
    }
}

/// How the task's current worker, or the last one when it has ended,
/// was started with respect to its own process list (the process-only
/// wrapper): wrapped in it, started without it because the setting
/// was off, started without it although the setting was on, or not
/// known (no worker was started yet, or how it was started is not
/// recorded: an older version, a worker host, the coordinator).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProcessOnlyState {
    Wrapped,
    Off,
    Fallback,
    #[default]
    Unknown,
}

/// How the task's current worker, or the last one when it has ended,
/// was started, with the reason when it fell back to running without
/// its own process list although the setting was on. `reason` is
/// present only for `fallback`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct ProcessOnly {
    pub state: ProcessOnlyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ProcessOnly {
    pub fn unknown() -> Self {
        Self {
            state: ProcessOnlyState::Unknown,
            reason: None,
        }
    }

    pub fn wrapped() -> Self {
        Self {
            state: ProcessOnlyState::Wrapped,
            reason: None,
        }
    }

    pub fn off() -> Self {
        Self {
            state: ProcessOnlyState::Off,
            reason: None,
        }
    }

    pub fn fallback(reason: String) -> Self {
        Self {
            state: ProcessOnlyState::Fallback,
            reason: Some(reason),
        }
    }
}

/// Map a recorded start to a [`ProcessOnly`]: whether the generation
/// was wrapped, the fallback reason recorded with it when it started
/// without the wrapper although the setting was on, and whether the
/// setting was on at the start. `off` is only claimed when the start
/// recorded the setting as off: a start recorded by an older version
/// has `process_only: false` both when the setting was off and when
/// the worker fell back, so without a recorded setting it is
/// `unknown`, never guessed.
pub fn process_only_from_start(
    wrapped: Option<bool>,
    fallback: Option<String>,
    setting: Option<bool>,
) -> ProcessOnly {
    match wrapped {
        Some(true) => ProcessOnly::wrapped(),
        Some(false) => match fallback {
            Some(reason) if !reason.is_empty() => ProcessOnly::fallback(reason),
            _ if setting == Some(false) => ProcessOnly::off(),
            _ => ProcessOnly::unknown(),
        },
        None => ProcessOnly::unknown(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Task {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub kind: Option<TaskKind>,
    pub state: TaskState,
    /// Short human-readable note about the latest state change.
    pub state_note: Option<String>,
    pub harness: Option<String>,
    pub pull_request_url: Option<String>,
    /// The account the task's worker was started under (an `Account.id`),
    /// when the harness has accounts.
    #[serde(default)]
    pub account_id: Option<String>,
    /// Each time the worker hit a rate limit, oldest first: the account it
    /// moved to, or why it could not move.
    #[serde(default)]
    pub failovers: Vec<AccountFailover>,
    /// The model the worker runs: what its session log reports, else what
    /// it was started with. Absent for the harness default before the log
    /// says.
    #[serde(default)]
    pub model: Option<String>,
    /// The git branch checked out in the task's working copy, while it
    /// exists.
    #[serde(default)]
    pub branch: Option<String>,
    /// When the finished task was cleared: its terminal closed, its
    /// worktree given back and its card taken off the board. Its history is
    /// kept. Absent while the task is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_at: Option<String>,
    /// The worker host the task runs on, such as a boxd machine; absent for
    /// this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// When the task's worker was parked: stopped while it waited in review
    /// or on a decision, its working copy kept. A message, an answer or
    /// `POST /v1/tasks/{id}:wake` starts it again with its conversation.
    /// Absent while it is not parked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_at: Option<String>,
    /// Non-fatal launch warnings for the current worker, such as a
    /// harness that may stop to ask before work outside its worktree,
    /// a prepare being retried, or OpenCode without Quark's tools. A
    /// launch can carry more than one. Empty while the launch had none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<TaskWarning>,
    /// How the current worker, or the last one when it has ended, was
    /// started with respect to its own process list; `unknown` only
    /// when no worker was started yet, or how it was started is not
    /// recorded (an older version, a worker host, the coordinator).
    #[serde(default)]
    pub process_only: ProcessOnly,
    /// When the task's worker last showed a sign of life, while it
    /// has been quiet past the fleet check's limit. Absent while it
    /// is active, parked, ended or finished, and whenever the
    /// fleet check is switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_sign_of_life_since: Option<String>,
    /// What started this task, as far as Quark could tell; absent when
    /// not known (including tasks recorded before attribution landed).
    /// Set once at first start and never rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<StartedBy>,
    /// Who is accountable for this task, as a snapshot at first start;
    /// absent when not known. Never rewritten by a relaunch, wake,
    /// recovery or a change of owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accountable: Option<Accountable>,
    pub created_at: String,
    pub updated_at: String,
}

/// What a task's launch warning is about: the worker started but may
/// pause, a prepare is being retried before any worker started, or
/// OpenCode started without Quark's tools.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningKind {
    #[default]
    Launch,
    Retry,
    #[serde(rename = "opencode_config")]
    OpenCodeConfig,
}

impl WarningKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WarningKind::Launch => "launch",
            WarningKind::Retry => "retry",
            WarningKind::OpenCodeConfig => "opencode_config",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "launch" => Some(WarningKind::Launch),
            "retry" => Some(WarningKind::Retry),
            "opencode_config" => Some(WarningKind::OpenCodeConfig),
            _ => None,
        }
    }
}

/// One non-fatal launch warning for the current worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskWarning {
    pub reason: String,
    #[serde(default)]
    pub kind: WarningKind,
}

/// A steering message for a task's worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SendTaskMessage {
    /// Plain text for the worker to read; may span several lines.
    pub text: String,
    /// Interrupt the worker's current turn first, so the message is read
    /// now instead of when its running command finishes. The interrupted
    /// command is cancelled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
}

/// Where a steering message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskMessageStatus {
    /// Recorded, waiting for a live worker to type it into.
    Queued,
    /// Typed into the worker's session; the worker has not reacted since.
    /// One that stays here is a worker that may be stuck.
    Delivered,
    /// The worker started a turn after it but has not finished one.
    Read,
    /// The worker finished a turn or reported after it.
    Answered,
}

/// A steering message sent to a task's worker, and whether the worker
/// acknowledged it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskMessage {
    pub id: String,
    pub text: String,
    pub status: TaskMessageStatus,
    /// When it was recorded (RFC 3339 UTC).
    pub sent_at: Option<String>,
    /// When it was typed into the worker's session.
    pub delivered_at: Option<String>,
    /// When the worker started a turn after it.
    pub read_at: Option<String>,
    /// When the worker finished a turn or reported after it.
    pub answered_at: Option<String>,
}

/// Replace a task's worker in the same worktree. Absent fields keep the
/// worker's current harness, model and effort.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RelaunchTask {
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Account pool to choose from when the task has no usable account of
    /// the harness yet; absent uses the Project agent config's pool when the
    /// harness matches. A task keeps its account across relaunches.
    #[serde(default)]
    pub pool: Option<String>,
    /// Where things stand, for the new worker, which keeps the worktree but
    /// none of the conversation. A default note is used when absent.
    pub note: Option<String>,
}

/// Clear a Project's finished workers at once. Only done and failed tasks
/// are ever cleared.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClearTasks {
    /// Which finished states to clear; absent clears done and failed tasks.
    #[serde(default)]
    pub states: Option<Vec<TaskState>>,
    /// Throw away work that has not landed instead of keeping those
    /// workers, as [`ClearTask::discard`] does.
    #[serde(default)]
    pub discard: bool,
}

/// How to clear one finished worker.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClearTask {
    /// Throw away the worktree's uncommitted changes and untracked files
    /// instead of keeping the worker. Its commits stay on its branch.
    #[serde(default)]
    pub discard: bool,
}

/// What clearing a Project's finished workers did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClearedTasks {
    /// Task ids taken off the board, their sessions stopped and worktrees
    /// given back.
    pub cleared: Vec<String>,
    /// Tasks left on the board because their worktree holds work that has
    /// not landed, or because the engine could not clean them up.
    pub kept: Vec<KeptTask>,
}

/// A task clearing left on the board, and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct KeptTask {
    pub task_id: String,
    pub title: String,
    /// `unlanded_work`, `host_unreachable` (its worker host did not wake to
    /// check for work) or `engine_failed`.
    pub code: String,
    pub reason: String,
}

/// One entry of a task's activity log: something the worker or the engine
/// reported about the task. History, not current state; the task's `state`
/// is the reconciled truth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskEvent {
    /// Monotonic per daemon; pass the last one seen as `after` to page.
    pub id: i64,
    pub task_id: String,
    pub project_id: String,
    /// What was reported, e.g. `working`, `needs-decision`, `done`.
    pub kind: String,
    /// The decision this entry opens or closes, when it names one.
    pub decision_key: Option<String>,
    pub note: String,
    /// When the daemon read the entry (RFC 3339 UTC).
    pub ts: String,
}

/// How a file differs between a task's base and its working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    /// New and not yet added to version control.
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ChangedFile {
    pub path: String,
    /// Previous path of a renamed or copied file.
    pub old_path: Option<String>,
    pub status: FileChangeStatus,
    /// Added lines; absent for binary files.
    pub additions: Option<u64>,
    /// Removed lines; absent for binary files.
    pub deletions: Option<u64>,
}

/// Files a task changed: its working tree, including uncommitted and
/// untracked work, compared with where it branched from the default branch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskChanges {
    pub task_id: String,
    /// The default-branch ref the task is compared against, e.g. `origin/main`.
    pub base_ref: String,
    /// Commit the task branched from (merge base with `base_ref`).
    pub base: String,
    /// Commit checked out in the task's working tree.
    pub head: String,
    pub files: Vec<ChangedFile>,
}

/// A unified diff for a whole task or one of its files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskDiff {
    pub task_id: String,
    pub base: String,
    /// The file this diff covers; absent for the whole task.
    pub path: Option<String>,
    pub patch: String,
    /// True when `patch` was cut at the size limit.
    pub truncated: bool,
}

/// How and why a task's worker was dispatched: the issue it was started
/// for, the brief it received, and the delivery contract it was given. Parts
/// the daemon has no record of are absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskBrief {
    pub task_id: String,
    /// The issue the task was dispatched for: the first issue id in the
    /// task's title, then in its brief, that the Project's Beads database
    /// has. `external_ref` links its tracker issue.
    pub issue: Option<crate::Issue>,
    /// The brief as dispatched.
    pub brief: Option<DispatchBrief>,
    /// When it was dispatched (RFC 3339 UTC).
    pub dispatched_at: Option<String>,
    /// Who dispatched it: `coordinator`, the only one that starts tasks.
    pub dispatched_by: Option<String>,
    /// How its changes reach a pull request, as recorded at spawn.
    pub delivery: Option<TaskDelivery>,
    /// Whether its pull request merges without asking once green, as
    /// recorded at spawn.
    pub merges_without_asking: Option<bool>,
    /// The pull request the task opened, if any.
    pub pull_request_url: Option<String>,
}

/// A task's brief as the coordinator wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DispatchBrief {
    /// The whole brief, Markdown.
    pub markdown: String,
    /// The section restating what the person asked for (`Captain's intent`
    /// in the engine's briefs), Markdown without its heading.
    pub intent: Option<String>,
    /// The section where the coordinator specifies the work (`Firstmate
    /// spec`), Markdown without its heading.
    pub spec: Option<String>,
    /// The brief as the worker was started with it, when the engine wraps
    /// the coordinator's in one of its own.
    pub launch: Option<String>,
}

/// How a task's changes reach a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskDelivery {
    /// The change passes the verification gate before its PR is opened.
    Gated,
    /// The worker opens the PR directly; CI is the only check.
    Direct,
    /// The change stays local; no PR.
    LocalOnly,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_state_round_trip() {
        for s in [
            TaskState::Queued,
            TaskState::Running,
            TaskState::NeedsDecision,
            TaskState::Blocked,
            TaskState::Paused,
            TaskState::InReview,
            TaskState::Done,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Unknown,
        ] {
            assert_eq!(TaskState::parse(s.as_str()), s);
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
    }
}
