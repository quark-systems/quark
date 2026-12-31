//! The engine adapter seam.
//!
//! `quarkd` never touches engine files itself. Every read of orchestration
//! state goes through an [`EngineAdapter`], and the daemon projects what it
//! returns into SQLite and the event stream.
//!
//! Every write goes through it too, as a neutral operation (steer a task,
//! cancel it, relaunch it, answer a decision, provision a Project workspace)
//! that the adapter maps onto its own engine calls.
//!
//! - [`StubEngine`] is an in-memory adapter for tests and for running the
//!   daemon with no engine.
//! - [`native::NativeEngine`] is quarkd's own engine: the native supervisor
//!   over the event log.
//!
//! Adapters also name the directories worth watching, so the projector can
//! refresh a workspace as soon as a worker reports, not only on its timer.

pub mod native;
pub mod native_dispatch_engine;
pub mod native_project;
pub mod native_verify;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use quark_systems::{
    AgentConfig, DeliveryPolicy, DispatchCandidate, DispatchChoice, DispatchRule, DispatchStatus,
    Evidence, GateState, MergeMethod, TaskKind, TaskMessage, TaskState,
};
use serde::{Deserialize, Serialize};

/// What a worker's worktree holds past a pull request's head, read by
/// [`quark_worktree::checks::local_work_in`] here and by the relay on a
/// worker host.
pub use quark_worktree::checks::LocalWork;

/// Addresses one engine workspace (a Project's home). Location-neutral so a
/// cloud runtime can become another kind of location later.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceRef {
    /// The Quark Project that owns the workspace.
    pub project_id: String,
    /// Local filesystem root of the workspace.
    pub root: PathBuf,
}

/// Point-in-time view of every task in one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetSnapshot {
    pub tasks: Vec<EngineTask>,
}

/// A task as the engine reports it, already mapped to neutral names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineTask {
    /// Engine task id; stable for the life of the task.
    pub id: String,
    pub title: String,
    pub kind: Option<TaskKind>,
    pub state: TaskState,
    pub state_note: Option<String>,
    /// Where the engine read the state, e.g. `native`. `None` when the
    /// engine does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_source: Option<String>,
    pub harness: Option<String>,
    /// The newest pull request the task reported.
    pub pull_request_url: Option<String>,
    /// Every pull request the task reported, in the order reported (a
    /// stack's bottom one first). Empty when the engine keeps only one;
    /// `pull_request_url` is always among them when both are set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_request_urls: Vec<String>,
    /// The terminal the task runs in: a tmux `session:window` target, or
    /// `pty:<session id>` for a session of the PTY supervisor
    /// ([`crate::sessions::pty::target`]). Terminal sessions map windows
    /// and PTY sessions to tasks by it.
    #[serde(default)]
    pub terminal: Option<String>,
    /// The task's isolated working copy, while it exists. Its harness keys
    /// the session log by this directory.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// When the task took `worktree`, where the engine knows. Pool slots are
    /// reused, so a session log in the directory last written before this
    /// is an earlier task's.
    #[serde(skip)]
    pub worktree_at: Option<std::time::SystemTime>,
    /// The agent's own id for its current worker's conversation, when Quark
    /// chose it (`Generation::agent_session`): what tells it from the others
    /// in the same folder.
    #[serde(skip)]
    pub agent_session: Option<String>,
    /// Whether the current generation has exited, so nothing more can be
    /// written to its conversation. Its transcript is read with that, to
    /// drain what it left half-written.
    #[serde(skip)]
    pub session_ended: bool,
    /// The worker host the task runs on; `None` for this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Why the task's worker cannot work until a person acts, such as its
    /// agent's sign-in being refused. `None` while it is healthy, or when
    /// the engine does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unhealthy: Option<String>,
    /// Non-fatal launch warnings for the current worker, such as a
    /// harness that may stop to ask before work outside its worktree,
    /// a prepare being retried, or OpenCode without Quark's tools.
    /// Empty while the launch had none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<quark_systems::TaskWarning>,
    /// When the newest steering message the current worker got was
    /// delivered, while the worker has not answered it and has not
    /// reacted to it (no turn started after delivery).
    #[serde(skip)]
    pub unanswered_since: Option<std::time::SystemTime>,
    /// When the current worker started a turn on the newest steering
    /// message it got, while it has not answered it yet: it is working
    /// on the message, not ignoring it.
    #[serde(skip)]
    pub steer_working_since: Option<std::time::SystemTime>,
    /// When the task's worker was parked, while it is.
    #[serde(skip)]
    pub parked_at: Option<std::time::SystemTime>,
    /// How the current worker was started with respect to its own
    /// process list; `unknown` when it cannot be told.
    #[serde(default)]
    pub process_only: quark_systems::ProcessOnly,
    /// When the current worker was started, when the engine says.
    #[serde(skip)]
    pub started_at: Option<std::time::SystemTime>,
    /// When the worker last showed a sign of life, while it is
    /// quiet past the fleet check's limit (decided by the fleet
    /// check; absent otherwise, and for a parked, ended or
    /// finished worker).
    #[serde(skip)]
    pub no_sign_of_life_since: Option<std::time::SystemTime>,
}

/// Which agent a task's current worker was started with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSpawn {
    /// Changes on every spawn and relaunch of the task's worker.
    pub generation: String,
    pub harness: String,
    /// `None` for the harness default.
    pub model: Option<String>,
    /// `None` for the harness default.
    pub effort: Option<String>,
    /// When the worker was spawned, in Unix seconds, if the engine says.
    pub spawned_at: Option<i64>,
    /// The repo the task works in, as the engine names it.
    pub project: Option<String>,
}

/// The brief a task's worker was dispatched with, and the delivery contract
/// recorded at its spawn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineBrief {
    /// The brief as the coordinator wrote it.
    pub text: Option<String>,
    /// The brief as the worker was started with it, when the engine renders
    /// one of its own around the coordinator's.
    pub launch: Option<String>,
    /// When the brief was written, in Unix seconds.
    pub written_at: Option<i64>,
    /// How its changes reach a pull request.
    pub delivery: Option<quark_systems::TaskDelivery>,
    /// Whether a green pull request merges without asking.
    pub merges_without_asking: Option<bool>,
}

/// The engine's dispatch resolution for a task's brief, in neutral fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineResolution {
    pub status: DispatchStatus,
    pub rule: Option<DispatchRule>,
    pub reason: Option<String>,
    pub notes: Vec<String>,
    pub candidates: Vec<DispatchCandidate>,
    /// The profile the resolution selected, when `status` is clear.
    pub profile: Option<DispatchChoice>,
    /// Why the classifier's answer was not used and the default rule was
    /// resolved instead (`on_failure: default`), when that happened.
    pub fallback: Option<String>,
    /// How the chosen candidate was picked, e.g. which earlier candidates
    /// were passed over and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// Whether the classifier answered, and what it answered.
    pub classifier_consulted: bool,
    pub classifier_model: Option<String>,
    pub confidence: Option<f64>,
    /// The resolution's output as printed, when it printed any.
    pub output: Option<String>,
}

/// One status-log line, parsed by the adapter into neutral fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusEntry {
    /// What was reported, e.g. `working` or `needs-decision`.
    pub kind: String,
    pub decision_key: Option<String>,
    pub note: String,
    /// The line as written, for the projection's audit trail.
    pub raw: String,
}

/// New status-log lines for one task, starting at a byte offset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusTail {
    pub entries: Vec<StatusEntry>,
    /// Offset to pass on the next call.
    pub next_offset: u64,
}

/// A question the engine is holding for a person.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    /// Stable for the life of the question, and what
    /// [`EngineAdapter::answer`] takes. A question asked again after an
    /// answer may reuse it.
    pub id: String,
    pub task_id: Option<String>,
    pub question: String,
    /// `Some` once the hold has been answered.
    pub answer: Option<String>,
    pub answered_by: Option<String>,
    /// Context, options and recommendation the asker attached.
    #[serde(default)]
    pub brief: quark_systems::DecisionBrief,
}

/// Neutral lifecycle actions on a task's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskControl {
    /// Stop the agent. Its worktree and uncommitted changes are kept.
    Cancel,
    /// Interrupt the agent's current turn with its harness's interrupt
    /// keys. The agent keeps running and reads the next message.
    Interrupt,
    /// Start a parked agent again now (a person opened its terminal), to
    /// wait for their message. Nothing changes when it is not parked.
    Wake {
        /// Opaque id of the start record naming who opened it.
        start_id: Option<String>,
    },
    /// Replace the agent in the same worktree, optionally on another harness,
    /// model or effort. `note` tells the new agent where things stand.
    Relaunch {
        harness: Option<String>,
        model: Option<String>,
        effort: Option<String>,
        note: String,
        /// The account to run under, as the harness's account variable and
        /// its config directory; empty keeps the ambient account.
        account_env: Vec<(String, String)>,
        /// Opaque id of the start record naming who asked for the
        /// relaunch, when the caller recorded one.
        start_id: Option<String>,
    },
}

/// A code repo to clone into a Project workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRepo {
    /// Short name, unique in the Project and path-safe.
    pub name: String,
    pub url: String,
}

/// Everything the engine needs to seed one Project workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePlan {
    pub project_id: String,
    pub name: String,
    pub goal: Option<String>,
    pub sources: Vec<SourceRepo>,
    /// Where the workspace goes. It must not exist yet, or be the workspace
    /// an earlier attempt seeded for the same Project.
    pub root: PathBuf,
    /// User-level memory, shared by every Project, for the coordinator to
    /// read.
    pub user_memory: Option<PathBuf>,
}

/// A task for the engine to create and dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTask {
    pub title: String,
    /// The worker's instructions; dispatch resolution reads them too.
    pub brief: String,
    /// The source repo the task works in, by its name in the workspace;
    /// `None` when the workspace has exactly one.
    pub repo: Option<String>,
    /// The agent to run it with; `None` lets dispatch resolve one.
    pub agent: Option<AgentConfig>,
    /// The dispatch rule the coordinator matched it to (`rule_N`, a rule's
    /// name, or `default`), resolved in place of a classifier's answer.
    /// Ignored when `agent` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// A skill Quark ships ([`quark_supervisor::skills`]) that the worker
    /// follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
}

/// Where a task the engine was asked to start stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStart {
    /// The task's engine id.
    pub task_id: String,
    pub outcome: StartOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StartOutcome {
    /// Its worker is running.
    Started {
        harness: String,
        model: Option<String>,
        effort: Option<String>,
        /// The account it runs under, when its harness has accounts.
        account: Option<String>,
    },
    /// Its agent is chosen and it waits for a host with room.
    Waiting { reason: String },
    /// Dispatch could not pick its agent;
    /// [`EngineAdapter::choose_profile`] picks one.
    Escalated { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The request was refused before anything ran.
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("workspace not found: {0}")]
    WorkspaceNotFound(PathBuf),
    #[error("task not found: {0}")]
    TaskNotFound(String),
    /// The task is still waiting in the dispatch queue and has no worker
    /// yet, so an operation that needs one cannot run on it. The message
    /// says what to do instead.
    #[error("{0}")]
    Queued(String),
    #[error("engine command failed: {0}")]
    Command(String),
    /// The worker's host is out of reach (asleep, or its link is down); the
    /// same call can go through once it connects.
    #[error("{0}")]
    Unreachable(String),
    /// A worker host could not be asked about its worktree at all (asleep,
    /// an older relay, a lost link, or git could not say) and no kept
    /// answer for this head exists. Kept apart from every other failure:
    /// a merge hold for this reason is bounded, not held for good.
    #[error("worker host could not be asked: {0}")]
    HostUnasked(String),
    /// The guarded merge refused a pull request, with the reason a person
    /// reads. `retry` says the same merge can go through later with no one
    /// acting on the pull request: its rebased head waits for checks, its
    /// checks are still running, main moved under the gates, or a forge read
    /// failed.
    #[error("engine command failed: merge refused: {reason}")]
    MergeRefused {
        reason: String,
        retry: bool,
        cause: quark_verify::RefusalCause,
    },
    #[error("could not parse engine output: {0}")]
    Parse(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Read access to engine workspaces. Implementations must be cheap to call on
/// a short timer; the daemon diffs successive results itself.
/// A pull request's head for [`EngineAdapter::verify_head`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadToVerify {
    pub url: String,
    /// `owner/name` on the forge.
    pub repo: String,
    pub sha: String,
    pub branch: String,
    pub base: String,
}

/// A review of a task's pull request, for [`EngineAdapter::start_review`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub title: String,
    pub brief: String,
    /// The pull request's branch: the reviewer's worktree starts there.
    pub branch: String,
    pub reviewer: ReviewerChoice,
}

/// Who reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewerChoice {
    Agent(AgentConfig),
    /// One of the Project's own agents. `cross_model` prefers another
    /// harness than the author's, then another model.
    Any {
        cross_model: bool,
    },
}

/// What a reviewer said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub summary: String,
    pub findings: Vec<quark_core::Finding>,
    pub features: Vec<quark_core::FeatureResult>,
}

/// Where a review stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStage {
    /// With no harness, it waits for a host.
    Running {
        harness: Option<String>,
        model: Option<String>,
    },
    Done {
        review: Review,
        harness: String,
        model: Option<String>,
    },
    /// It ended with no review; why.
    Failed(String),
}

#[async_trait]
pub trait EngineAdapter: Send + Sync {
    /// Short name reported by `GET /v1/health`.
    fn name(&self) -> &'static str;

    /// Every task currently known to the workspace.
    async fn snapshot(&self, ws: &WorkspaceRef) -> Result<FleetSnapshot, EngineError>;

    /// Status-log lines for `task_id` from byte `offset` onward.
    async fn status_tail(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        offset: u64,
    ) -> Result<StatusTail, EngineError>;

    /// Open and recently answered holds in the workspace.
    async fn holds(&self, ws: &WorkspaceRef) -> Result<Vec<Hold>, EngineError>;

    /// Directories whose changes should trigger an immediate refresh of the
    /// workspace. Empty means the timer alone drives refreshes.
    fn watch_dirs(&self, _ws: &WorkspaceRef) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Whether a change to `path` (inside a [`EngineAdapter::watch_dirs`]
    /// directory) can change tasks. Filters out the engine's own bookkeeping
    /// so it does not cause refresh churn.
    fn is_task_change(&self, _path: &Path) -> bool {
        false
    }

    /// Deliver a steering message to a task's worker. `Ok` means the message
    /// is durably recorded for the worker, not that it has been read.
    async fn send_message(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        text: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError>;

    /// Interrupt the worker's current turn, then deliver `text` as its next
    /// prompt, for a message that must not wait for the running command
    /// to finish. Engines that cannot interrupt deliver it as a steer.
    async fn send_message_now(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        text: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError> {
        self.send_message(ws, task_id, text, start_id).await
    }

    /// Whether `task_id`'s worker can still answer a steering message:
    /// running, in review with a live session, or parked and wakeable.
    /// A finished, failed or replaced worker cannot answer, however
    /// many steers the engine still lists for it.
    async fn worker_can_answer(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<bool, EngineError> {
        Ok(true)
    }

    /// Decision keys the task is waiting on, open now. A merge must
    /// wait for them: the worker cannot answer a question it has not
    /// been given, and merging could land work the question would
    /// have changed. Empty when the engine does not track decisions.
    async fn open_decisions(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Vec<String>, EngineError> {
        Ok(Vec::new())
    }

    /// Whether the task's worker's newest report is `working` after a
    /// `done` since its last spawn: a new round it started but has
    /// not reported done on again (kept across wakes and relaunches).
    /// A merge must wait for that round, even though `working` marked
    /// the steering message that started it as answered. `Ok(false)`
    /// for engines that do not track reports.
    async fn worker_working_after_done(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// Every message the worker read with no closing report since:
    /// rounds open by reading, which hold a merge until a closing
    /// report. Callers apply the same automatic-message and
    /// before-merge exclusions as for unanswered messages.
    async fn worker_read_unanswered(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Vec<quark_systems::TaskMessage>, EngineError> {
        Ok(Vec::new())
    }

    /// The steering messages sent to a task's worker, oldest first, with
    /// whether the worker acknowledged each. Empty when the engine does not
    /// track them.
    async fn messages(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Vec<quark_systems::TaskMessage>, EngineError> {
        Ok(Vec::new())
    }

    /// Take back a steering message no worker has received yet.
    async fn withdraw_message(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _message_id: &str,
    ) -> Result<(), EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot take a message back".into(),
        ))
    }

    /// Whether dispatch is paused, each Project's limits, and how many
    /// tasks waited for a worker lately, for one Project or all of them.
    /// `None` when the engine keeps no queue.
    async fn queue(
        &self,
        _project_id: Option<&str>,
    ) -> Result<Option<quark_systems::DispatchQueue>, EngineError> {
        Ok(None)
    }

    /// Pause or resume dispatch for one Project, or for all of them when
    /// `project_id` is `None`, and set how many workers the Project runs at
    /// once. `Ok(false)` when the engine keeps no queue.
    async fn set_queue(
        &self,
        _project_id: Option<&str>,
        _controls: quark_systems::QueueControls,
    ) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// Lift the machine-overload hold for a while, at a person's
    /// say-so. `Ok(false)` when the engine keeps no queue.
    async fn start_anyway(&self) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// The task's worker cannot work until a person acts: its agent's
    /// sign-in was refused. `written_at` is when the agent reported it.
    /// Returns whether the engine recorded anything new. Engines that do not
    /// track worker health ignore it.
    async fn worker_unhealthy(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _reason: &str,
        _written_at: Option<std::time::SystemTime>,
    ) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// The task's worker is working again. Returns whether the engine
    /// recorded anything new.
    async fn worker_healthy(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// What the task's running worker's terminal shows now, as plain text,
    /// one line per row. Engines that cannot read it refuse.
    async fn screen(&self, _ws: &WorkspaceRef, _task_id: &str) -> Result<String, EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot read worker screens".into(),
        ))
    }

    /// Answer the open hold `hold_id` with `answer`, recording `answered_by`
    /// as the person who answered. `Ok` means the engine durably recorded the
    /// answer and the question is no longer waiting; the hold leaves later
    /// [`EngineAdapter::holds`] results.
    async fn answer(
        &self,
        ws: &WorkspaceRef,
        hold_id: &str,
        answer: &str,
        answered_by: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError>;

    /// The refusal for an operation that needs a worker on a task still
    /// waiting in the dispatch queue, or `None` when it is not queued.
    /// The message says what it waits on and what to do instead.
    /// Engines that keep no queue answer `None`.
    async fn queued_refusal(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Option<EngineError>, EngineError> {
        Ok(None)
    }

    /// Apply a lifecycle action. `Ok` means the engine verified the result.
    async fn control(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        action: &TaskControl,
    ) -> Result<(), EngineError>;

    /// Merge the pull request at `url`, which `task_id` opened, through the
    /// engine's guarded merge. `Ok` means the engine confirmed the merge; a
    /// refusal (not green, conflicting, held) is an
    /// [`EngineError::MergeRefused`], and a read or write that failed on the
    /// way an [`EngineError::Command`].
    async fn merge_pull_request(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError>;

    /// [`EngineAdapter::merge_pull_request`] with the Project's re-check
    /// setting: `same_files` may merge a head behind its base on the checks
    /// it already passed when the base changed no file it changes.
    async fn merge_pull_request_with_recheck(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
        _recheck: quark_systems::MergeRecheck,
        _exempt: &[String],
    ) -> Result<(), EngineError> {
        self.merge_pull_request(ws, task_id, url, method).await
    }

    /// [`EngineAdapter::merge_untasked_pull_request`] with the Project's
    /// re-check setting.
    async fn merge_untasked_pull_request_with_recheck(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        _recheck: quark_systems::MergeRecheck,
        _exempt: &[String],
    ) -> Result<(), EngineError> {
        self.merge_untasked_pull_request(ws, url, method).await
    }

    /// [`EngineAdapter::merge_pull_request_with_recheck`] for the head
    /// the caller decided on: when the pull request is on a different
    /// head, the merge waits instead of merging a head nobody
    /// decided on. The default ignores the head, as the older
    /// engines do.
    #[allow(clippy::too_many_arguments)]
    async fn merge_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        _expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        self.merge_pull_request_with_recheck(ws, task_id, url, method, recheck, exempt)
            .await
    }

    /// [`EngineAdapter::merge_untasked_pull_request_with_recheck`]
    /// for the head the caller decided on; see
    /// [`EngineAdapter::merge_pull_request_with_recheck_expected`].
    #[allow(clippy::too_many_arguments)]
    async fn merge_untasked_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        _expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        self.merge_untasked_pull_request_with_recheck(ws, url, method, recheck, exempt)
            .await
    }

    /// Merge the pull request at `url`, one no task owns (the workspace's
    /// coordinator opened it itself), through the same guarded merge. `Ok`
    /// and errors as for [`EngineAdapter::merge_pull_request`].
    async fn merge_untasked_pull_request(
        &self,
        _ws: &WorkspaceRef,
        _url: &str,
        _method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        Err(EngineError::Invalid(
            "this engine merges only pull requests a task opened".into(),
        ))
    }

    /// Whether `repo`'s `base` branch may be merged into without a full
    /// merge try: its newest checks pass, or a person overrode the
    /// red-main guardrail. Reads only the base branch's tip and checks,
    /// through the guard, so no fetch, gates or push is spent asking.
    /// An unreadable base answers `false`, as does an engine with no
    /// guard to ask. Standing approval asks this before retrying a head
    /// refused only because its base was failing, never before a head's
    /// first try.
    async fn base_clear(
        &self,
        _project_id: &str,
        _repo: &str,
        _base: &str,
    ) -> Result<bool, EngineError> {
        Ok(false)
    }

    /// The forge reports the pull request at `url`, which `task_id` opened,
    /// merged outside the engine's guarded merge: by a person on the forge,
    /// or by the worker itself. The engine marks the task landed and tells
    /// whoever waits on the merge, as its own merge does. Repeating it is a
    /// no-op, and so is a task the engine no longer has.
    async fn pull_request_merged(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _url: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// As [`EngineAdapter::pull_request_merged`], but `left` names what the
    /// merge left behind: messages the worker had not answered and commits
    /// not in the merged head. The engine keeps the task's worker and branch
    /// so the leftovers can still be made, and tells the coordinator what
    /// was left. Empty `left` behaves as [`EngineAdapter::pull_request_merged`].
    async fn pull_request_merged_with_left(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        _left: &[String],
    ) -> Result<(), EngineError> {
        self.pull_request_merged(ws, task_id, url).await
    }

    /// What `task`'s worktree holds past the pull request's `head_sha`:
    /// commits whose content is not on the head, whether the tree is
    /// dirty, and whether either could not be told.
    async fn local_work(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _head_sha: &str,
        _query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<LocalWork, EngineError> {
        Ok(LocalWork::default())
    }

    /// Ask a worker host about `head_sha` while it is connected, to keep
    /// an answer for when it goes to sleep before checks turn green.
    /// No-op for local workers. `Ok(None)` when the host is not
    /// connected or could not be asked; the caller ignores errors too.
    async fn warm_host_local_work(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _head_sha: &str,
        _query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<LocalWork>, EngineError> {
        Ok(None)
    }

    /// Standing approval held an automatic merge of `url`: tell the
    /// coordinator `reason` once. A person's own Merge click never calls
    /// this. Called once per hold, by the PR center.
    async fn merge_held(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _url: &str,
        _reason: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// The forge reports the pull request at `url` merged, one the
    /// workspace's coordinator opened itself rather than through a task. The
    /// engine tells the coordinator, as it does for a task's merge. Called
    /// once per merge.
    async fn coordinator_pull_request_merged(
        &self,
        _ws: &WorkspaceRef,
        _url: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// The pull request at `url` (opened by `task_id`, when a task opened
    /// it) merged into `base`, not the repository's default branch, and
    /// nothing will carry its change there. The engine keeps the task open
    /// and wakes the coordinator. Called once per such merge.
    async fn pull_request_stranded(
        &self,
        _ws: &WorkspaceRef,
        _task_id: Option<&str>,
        _url: &str,
        _base: &str,
        _default_branch: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// The pull request at `url` (opened by `task_id`, when a task opened
    /// it) is stacked on `base`, whose own pull request `below` was closed
    /// without merging. The engine wakes the coordinator and leaves the
    /// pull request as it is. Called once per pull request and base.
    async fn pull_request_base_closed(
        &self,
        _ws: &WorkspaceRef,
        _task_id: Option<&str>,
        _url: &str,
        _base: &str,
        _below: &str,
        _default_branch: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// Every pull request `task_id` opened (`urls`) was closed without
    /// merging, so nothing is left for it to land. The engine marks the
    /// task failed, which wakes the coordinator, and stops its worker.
    /// Repeating it, or a task already finished, is a no-op.
    async fn pull_requests_closed(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _urls: &[String],
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// Take `url` off `task_id`'s pull requests, for good: it was never the
    /// task's, or does not exist. A task in review with none left completes.
    /// Repeating it, or a task the engine no longer has, is a no-op.
    async fn remove_pull_request(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _url: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// Set whether green pull requests for the workspace's `repos` merge
    /// without asking a person (standing approval).
    async fn set_standing_approval(
        &self,
        ws: &WorkspaceRef,
        repos: &[String],
        on: bool,
    ) -> Result<(), EngineError>;

    /// Run the gates of the task's repo on exactly `head`, with no rebase
    /// and no merge. The result replaces [`EngineAdapter::gate_evidence`]
    /// and is `None` when the repo declares no gates.
    async fn verify_head(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _head: &HeadToVerify,
    ) -> Result<Option<Evidence>, EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot run a repo's gates".into(),
        ))
    }

    /// Start an agent that reviews `task_id`'s pull request, ending any
    /// earlier review of it still running. Returns the review task's id.
    async fn start_review(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _request: &ReviewRequest,
    ) -> Result<String, EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot start a reviewer".into(),
        ))
    }

    /// Where the review task `review` stands.
    async fn review(&self, _ws: &WorkspaceRef, review: &str) -> Result<ReviewStage, EngineError> {
        Err(EngineError::TaskNotFound(review.into()))
    }

    /// Stop the review task `review` and give its worktree back, with
    /// whatever the reviewer left in it. Done already is fine.
    async fn end_review(&self, _ws: &WorkspaceRef, _review: &str) -> Result<(), EngineError> {
        Ok(())
    }

    /// Adds `gate` to the task's evidence for `head`, replacing an earlier
    /// one of its kind, and keeps its `files` by artifact id.
    async fn keep_evidence(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _head: &str,
        _gate: quark_systems::Gate,
        _files: Vec<(String, Vec<u8>)>,
    ) -> Result<Evidence, EngineError> {
        Err(EngineError::Invalid("this engine keeps no evidence".into()))
    }

    /// The task's verification gate results, if its gates have run. Each
    /// artifact's `id` is its path relative to the task's gate directory and
    /// its `url` is empty; the daemon assigns both. `stale` is left false.
    async fn gate_evidence(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Option<Evidence>, EngineError> {
        Ok(None)
    }

    /// The file of a gate artifact the task's evidence lists, by its path
    /// relative to the task's gate directory.
    fn gate_artifact(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        _path: &str,
    ) -> Result<PathBuf, EngineError> {
        Err(EngineError::TaskNotFound(task_id.to_string()))
    }

    /// Clone `source` into the command-center workspace and register it, so
    /// a Project workspace can be seeded from it. Idempotent for the same
    /// name and URL.
    async fn add_source(
        &self,
        command: &Path,
        source: &SourceRepo,
        delivery: DeliveryPolicy,
    ) -> Result<(), EngineError>;

    /// Create the Project workspace at `plan.root`, owned by the
    /// command-center workspace, with every source cloned into it. Returns
    /// the workspace root.
    async fn seed_workspace(
        &self,
        command: &Path,
        plan: &WorkspacePlan,
    ) -> Result<PathBuf, EngineError>;

    /// Start the coordinator of a seeded Project workspace with `agent`,
    /// under the account `account_env` selects (empty keeps the ambient
    /// account). Workers the coordinator starts inherit its account.
    ///
    /// With `resume`, the coordinator was started before and its agent is
    /// gone (the tmux server was lost, or the machine rebooted): it comes
    /// back in its latest conversation. An engine that cannot resume one
    /// refuses rather than starting it fresh.
    async fn start_coordinator(
        &self,
        command: &Path,
        ws: &WorkspaceRef,
        agent: &AgentConfig,
        account_env: &[(String, String)],
        resume: bool,
    ) -> Result<(), EngineError>;

    /// Whether the daemon's switch driver ([`crate::switch`]) changes this
    /// engine's coordinators' agents.
    fn switches_coordinators(&self) -> bool {
        false
    }

    /// Account variables (`CLAUDE_CONFIG_DIR` and equivalents) this engine
    /// carries into the agents it launches. A harness whose variable is not
    /// listed runs only under its default account.
    fn account_envs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Replace the workspace's verification-gate config with `config`
    /// (schema `quark.gates.v1`, see [`crate::gates`]). Engines without gates
    /// ignore it.
    async fn set_gates(&self, _ws: &WorkspaceRef, _config: &str) -> Result<(), EngineError> {
        Ok(())
    }

    /// Replace the workspace's crew dispatch profiles with `config` (the
    /// engine's `crew-dispatch.json`, see [`crate::crew_dispatch`]). A config
    /// the engine refuses as invalid is [`EngineError::Invalid`], and the last
    /// good one stays. Engines without dispatch profiles ignore it.
    async fn set_crew_dispatch(
        &self,
        _ws: &WorkspaceRef,
        _config: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }

    /// Which agent the task's current worker was started with; `None` until
    /// it has been spawned, or when the engine does not say.
    async fn spawn(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Option<EngineSpawn>, EngineError> {
        Ok(None)
    }

    /// The brief the task was dispatched with. It outlives the task's
    /// worker; `None` when the engine has no record of one.
    async fn brief(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<Option<EngineBrief>, EngineError> {
        Ok(None)
    }

    /// Run the engine's dispatch resolution on the task's brief, as the
    /// coordinator does before a spawn. `None` when the engine has no
    /// resolution or the task no brief.
    async fn resolve_dispatch(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _project: Option<&str>,
    ) -> Result<Option<EngineResolution>, EngineError> {
        Ok(None)
    }

    /// Run the engine's dispatch resolution on `description` as if it were a
    /// task's brief, without creating a task. `None` when the engine has no
    /// resolution.
    async fn resolve_description(
        &self,
        _ws: &WorkspaceRef,
        _description: &str,
    ) -> Result<Option<EngineResolution>, EngineError> {
        Ok(None)
    }

    /// Create a task and dispatch it: resolve its agent (unless `task.agent`
    /// names one), then start its worker in an isolated worktree once a host
    /// has room. An engine whose own coordinator starts tasks refuses.
    async fn start_task(
        &self,
        _ws: &WorkspaceRef,
        _task: &NewTask,
    ) -> Result<TaskStart, EngineError> {
        Err(EngineError::Invalid(NO_DISPATCH.into()))
    }

    /// Pick the agent of a task whose dispatch escalated, and start it as
    /// [`EngineAdapter::start_task`] would.
    async fn choose_profile(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _agent: &AgentConfig,
    ) -> Result<TaskStart, EngineError> {
        Err(EngineError::Invalid(NO_DISPATCH.into()))
    }

    /// Resolve the dispatch rule the coordinator matched an escalated task
    /// to (`rule_N`, a rule's name, or `default`), and start it on the
    /// profile that rule selects as [`EngineAdapter::start_task`] would, or
    /// on the rule's `candidate` (numbered from 1) when given.
    async fn choose_rule(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
        _rule: &str,
        _candidate: Option<usize>,
    ) -> Result<TaskStart, EngineError> {
        Err(EngineError::Invalid(NO_DISPATCH.into()))
    }

    /// Each running Project coordinator's tmux window target in the
    /// command-center workspace, keyed by Project id. Engines without
    /// coordinator windows have none.
    async fn coordinator_terminals(
        &self,
        _command: &Path,
    ) -> Result<HashMap<String, String>, EngineError> {
        Ok(HashMap::new())
    }

    /// Give a stopped task's worktree back for good, as when its Project is
    /// deleted. A worktree holding work that has not landed is kept and
    /// reported, never discarded. An engine that cannot give worktrees back
    /// refuses.
    async fn release_worktree(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<WorktreeRelease, EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot give a worker's worktree back".into(),
        ))
    }

    /// Throw away a stopped task's uncommitted changes, then give its
    /// worktree back for good. Its commits stay on the task's branch. Only
    /// for an explicit request to discard; an engine that cannot refuses.
    async fn discard_worktree(
        &self,
        _ws: &WorkspaceRef,
        _task_id: &str,
    ) -> Result<(), EngineError> {
        Err(EngineError::Invalid(
            "this engine cannot discard a worker's worktree".into(),
        ))
    }

    /// Drop the engine's record of a deleted Project's coordinator, so
    /// nothing starts it again. Engines without records have nothing to do.
    async fn forget_coordinator(
        &self,
        _command: &Path,
        _project_id: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }
}

/// How [`EngineAdapter::release_worktree`] went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeRelease {
    /// Given back, or the task had none.
    Returned,
    /// Kept: it has uncommitted changes or commits on no remote.
    Kept {
        uncommitted: bool,
        unpushed_commits: u32,
    },
}

/// Whether `id` is a safe task id: nonempty, no leading dot, and only
/// `A-Za-z0-9._-`, so it can never escape a directory it names a file in.
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The brief of a decision a task's worker asked: it blocks that task.
pub fn worker_brief(task_id: &str) -> quark_systems::DecisionBrief {
    quark_systems::DecisionBrief {
        asked_by: Some(task_id.to_string()),
        blocks: vec![task_id.to_string()],
        ..Default::default()
    }
}

/// A harness id as the engine's records name it (`claude` for
/// `claude-code`), which is how session logs are found for it.
pub fn engine_harness(harness: &str) -> &str {
    match harness {
        "claude-code" => "claude",
        "cursor-agent" => "cursor",
        "bob-shell" => "bob",
        other => other,
    }
}

/// Why an engine without native dispatch refuses to start a task.
pub const NO_DISPATCH: &str = "this engine starts tasks through its own coordinator";

/// Refuses an artifact path the evidence does not list.
pub fn listed_artifact(e: &Evidence, path: &str) -> Result<(), EngineError> {
    let listed = e
        .gates
        .iter()
        .flat_map(|g| &g.cases)
        .flat_map(|c| &c.artifacts)
        .any(|a| a.id == path);
    if listed {
        Ok(())
    } else {
        Err(EngineError::Invalid(format!("no gate artifact {path:?}")))
    }
}

/// Evidence for `head` with no gates yet.
pub fn new_evidence(head: &str) -> Evidence {
    Evidence {
        head_sha: Some(head.into()),
        state: GateState::Passed,
        stale: false,
        started_at: None,
        completed_at: None,
        gates: Vec::new(),
    }
}

/// Puts `gate` in `e`, in place of an earlier one of its kind. A failed gate
/// fails the whole.
pub fn add_gate(e: &mut Evidence, gate: quark_systems::Gate) {
    if gate.state == GateState::Failed {
        e.state = GateState::Failed;
    }
    if e.started_at.is_none() {
        e.started_at = gate.started_at.clone();
    }
    e.completed_at = gate.completed_at.clone().or(e.completed_at.take());
    e.gates.retain(|g| g.kind != gate.kind);
    e.gates.push(gate);
}

/// The stub carries every built-in harness's account variable.
const STUB_ACCOUNT_ENVS: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    // Claude Code token accounts: the token's reference.
    "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN",
    "CODEX_HOME",
    "PI_CODING_AGENT_DIR",
    "GROK_HOME",
    // IBM Bob key accounts: the key's reference and its team.
    "QUARK_SECRET_BOB_API_KEY",
    // Bob's other key variable, cleared so an inherited one can't conflict.
    "BOBSHELL_API_KEY",
    // Kiro CLI keys, the default login's included.
    "QUARK_SECRET_KIRO_API_KEY",
    // Codex key accounts: the OpenAI API key's reference.
    "QUARK_SECRET_OPENAI_API_KEY",
    // Claude Code key accounts: the Anthropic API key's reference.
    "QUARK_SECRET_ANTHROPIC_API_KEY",
    // Codex signed in with a person's ChatGPT plan on Quark Cloud: its
    // placeholder login, for a worker host to write.
    "QUARK_CODEX_CHATGPT_AUTH",
    // Kiro signed in with a person's Builder ID on Quark Cloud: its
    // placeholder login, written into Kiro's store before launch.
    "QUARK_KIRO_SSO_LOGIN",
    "BOB_TEAM_ID",
];

/// A write the [`StubEngine`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StubWrite {
    Message {
        task_id: String,
        text: String,
    },
    Control {
        task_id: String,
        action: TaskControl,
    },
    Answer {
        hold_id: String,
        answer: String,
        answered_by: String,
    },
    AddSource {
        name: String,
        url: String,
    },
    SeedWorkspace {
        project_id: String,
        sources: Vec<String>,
    },
    StartCoordinator {
        project_id: String,
        harness: String,
        account_env: Vec<(String, String)>,
        resume: bool,
    },
    MergePullRequest {
        task_id: String,
        url: String,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: Vec<String>,
    },
    MergeUntaskedPullRequest {
        project_id: String,
        url: String,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: Vec<String>,
    },
    PullRequestMerged {
        task_id: String,
        url: String,
        /// What was still unanswered or unpushed when it landed; empty
        /// when nothing was left.
        left: Vec<String>,
    },
    /// An automatic merge was held: the coordinator was told why, once.
    MergeHeld {
        task_id: String,
        url: String,
        reason: String,
    },
    CoordinatorPullRequestMerged {
        project_id: String,
        url: String,
    },
    PullRequestStranded {
        task_id: Option<String>,
        url: String,
        base: String,
        default_branch: String,
    },
    PullRequestsClosed {
        task_id: String,
        urls: Vec<String>,
    },
    RemovePullRequest {
        task_id: String,
        url: String,
    },
    PullRequestBaseClosed {
        task_id: Option<String>,
        url: String,
        base: String,
        below: String,
    },
    StandingApproval {
        repos: Vec<String>,
        on: bool,
    },
    Gates {
        project_id: String,
        config: String,
    },
    CrewDispatch {
        project_id: String,
        config: String,
    },
    StartTask {
        task: NewTask,
    },
    ChooseProfile {
        task_id: String,
        agent: AgentConfig,
    },
    ChooseRule {
        task_id: String,
        rule: String,
        candidate: Option<usize>,
    },
    ReleaseWorktree {
        task_id: String,
    },
    DiscardWorktree {
        task_id: String,
    },
    ForgetCoordinator {
        project_id: String,
    },
    /// The task's worker was marked unhealthy with this reason, or healthy
    /// again (`None`).
    Health {
        task_id: String,
        unhealthy: Option<String>,
    },
}

/// In-memory adapter. Every workspace sees the same configurable state.
/// Seeding creates the workspace directory so later steps can write there.
#[derive(Debug, Default)]
pub struct StubEngine {
    snapshot: Mutex<FleetSnapshot>,
    holds: Mutex<Vec<Hold>>,
    writes: Mutex<Vec<StubWrite>>,
    write_error: Mutex<Option<String>>,
    /// The refusal every merge gets: its reason, and whether it ends on its
    /// own.
    merge_refusal: Mutex<Option<(String, bool, quark_verify::RefusalCause)>>,
    /// Merges asked for, refused or not.
    merge_attempts: Mutex<usize>,
    /// What [`EngineAdapter::base_clear`] answers.
    base_clear: Mutex<bool>,
    /// How many times [`EngineAdapter::base_clear`] was asked.
    base_clear_asks: Mutex<usize>,
    coordinators: Mutex<HashMap<String, String>>,
    /// Status entries per engine task id; the offset is an index.
    status: Mutex<HashMap<String, Vec<StatusEntry>>>,
    /// Gate evidence and its artifact directory per engine task id.
    evidence: Mutex<HashMap<String, (Evidence, PathBuf)>>,
    /// Heads verified, in order.
    verified: Mutex<Vec<HeadToVerify>>,
    /// Reviews asked for, in order.
    reviews: Mutex<Vec<ReviewRequest>>,
    /// What [`EngineAdapter::review`] answers next; the last one stays.
    review_stages: Mutex<Vec<ReviewStage>>,
    reviews_ended: Mutex<Vec<String>>,
    /// Current worker spawn per engine task id.
    spawns: Mutex<HashMap<String, EngineSpawn>>,
    /// Dispatch resolution per engine task id, or the error to fail with.
    resolutions: Mutex<HashMap<String, Result<EngineResolution, String>>>,
    /// Engine task ids the dispatch resolution ran for, in order.
    resolved: Mutex<Vec<String>>,
    /// What the dispatch resolution reports for a description, or the error
    /// to fail with.
    description_resolution: Mutex<Option<Result<EngineResolution, String>>>,
    /// Descriptions the dispatch resolution ran for, in order.
    described: Mutex<Vec<String>>,
    /// Engine task ids whose worktree holds work that has not landed.
    unlanded: Mutex<HashSet<String>>,
    /// The brief per engine task id.
    briefs: Mutex<HashMap<String, EngineBrief>>,
    /// Why each unhealthy task's worker cannot work, by engine task id.
    unhealthy: Mutex<HashMap<String, String>>,
    /// What each task's worker's screen shows, by engine task id.
    screens: Mutex<HashMap<String, String>>,
    /// Steering messages per engine task id, for `messages`.
    steers: Mutex<HashMap<String, Vec<TaskMessage>>>,
    /// Engine task ids whose worker cannot answer a steering message.
    cannot_answer: Mutex<HashSet<String>>,
    /// Open decision keys per engine task id, for `open_decisions`.
    decisions: Mutex<HashMap<String, Vec<String>>>,
    /// Engine task ids whose worker's newest report is `working`
    /// after a `done`.
    working_after_done: Mutex<HashSet<String>>,
    /// Read-unanswered messages per engine task id.
    read_unanswered: Mutex<HashMap<String, Vec<TaskMessage>>>,
    /// Local work past the head, per engine task id.
    local_work: Mutex<HashMap<String, LocalWork>>,
    /// Local work by `(engine task id, head sha)`, for follow-ups.
    local_work_by_head: Mutex<HashMap<(String, String), LocalWork>>,
    /// `(engine task id, head sha)` whose host could not be asked.
    local_work_unasked: Mutex<HashSet<(String, String)>>,
    /// Kept answers from `warm_host_local_work`, by `(task, head)`.
    warm_local_work: Mutex<HashMap<(String, String), LocalWork>>,
    /// Every query `local_work` was asked with, as `(task, head, query)`.
    local_work_queries: Mutex<Vec<(String, String, quark_worktree::checks::LocalWorkQuery)>>,
    /// Fail the next clean merge telling (empty leftovers) once.
    fail_next_clean_tell: Mutex<bool>,
    /// The next expected-head merge sees a different head: the
    /// guarded merge's head-moved wait, for tests.
    merge_head_mismatch: Mutex<bool>,
    /// The next `merge_held` telling fails once, for tests.
    fail_next_merge_held: Mutex<bool>,
    /// Engine task ids still waiting in the dispatch queue.
    queued: Mutex<HashSet<String>>,
}

impl StubEngine {
    /// The queries `local_work` was last asked with.
    pub fn local_work_queries(
        &self,
    ) -> Vec<(String, String, quark_worktree::checks::LocalWorkQuery)> {
        self.local_work_queries.lock().unwrap().clone()
    }
}

impl StubEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_snapshot(&self, snapshot: FleetSnapshot) {
        *self.snapshot.lock().unwrap() = snapshot;
    }

    pub fn set_holds(&self, holds: Vec<Hold>) {
        *self.holds.lock().unwrap() = holds;
    }

    /// The next expected-head merge sees a different head.
    pub fn set_merge_head_mismatch(&self, mismatch: bool) {
        *self.merge_head_mismatch.lock().unwrap() = mismatch;
    }

    /// The next `merge_held` telling fails once.
    pub fn set_fail_next_merge_held(&self, fail: bool) {
        *self.fail_next_merge_held.lock().unwrap() = fail;
    }

    /// Whether `task_id` waits in the dispatch queue, with no worker yet.
    pub fn set_queued(&self, task_id: &str, queued: bool) {
        let mut set = self.queued.lock().unwrap();
        if queued {
            set.insert(task_id.into());
        } else {
            set.remove(task_id);
        }
    }

    /// Whether `task_id`'s worker can still answer a steering message.
    pub fn set_worker_can_answer(&self, task_id: &str, can: bool) {
        let mut cannot = self.cannot_answer.lock().unwrap();
        if can {
            cannot.remove(task_id);
        } else {
            cannot.insert(task_id.into());
        }
    }

    /// Whether `task_id`'s worker's newest report is `working`
    /// after a `done`.
    pub fn set_worker_working_after_done(&self, task_id: &str, working: bool) {
        let mut set = self.working_after_done.lock().unwrap();
        if working {
            set.insert(task_id.into());
        } else {
            set.remove(task_id);
        }
    }

    /// Read-unanswered messages for `task_id`; empty when the
    /// round is closed.
    pub fn set_worker_read_unanswered(&self, task_id: &str, messages: Vec<TaskMessage>) {
        let mut map = self.read_unanswered.lock().unwrap();
        if messages.is_empty() {
            map.remove(task_id);
        } else {
            map.insert(task_id.into(), messages);
        }
    }

    /// Open decision keys `open_decisions` reports for `task_id`.
    pub fn set_open_decisions(&self, task_id: &str, decisions: Vec<String>) {
        self.decisions
            .lock()
            .unwrap()
            .insert(task_id.into(), decisions);
    }

    /// Steering messages `messages` reports for `task_id`.
    pub fn set_messages(&self, task_id: &str, messages: Vec<TaskMessage>) {
        self.steers.lock().unwrap().insert(task_id.into(), messages);
    }

    /// Local work past the pull request's head, for `task_id`.
    pub fn set_local_work(&self, task_id: &str, work: LocalWork) {
        self.local_work.lock().unwrap().insert(task_id.into(), work);
    }

    /// Local work past `head_sha`, for `task_id`.
    pub fn set_local_work_for_head(&self, task_id: &str, head_sha: &str, work: LocalWork) {
        self.local_work_by_head
            .lock()
            .unwrap()
            .insert((task_id.into(), head_sha.into()), work);
    }

    /// Local commits past the pull request's head, for `task_id`.
    pub fn set_local_commits(&self, task_id: &str, commits: Vec<String>) {
        self.set_local_work(
            task_id,
            LocalWork {
                commits,
                ..Default::default()
            },
        );
    }

    /// `task_id`'s host could not be asked about `head_sha`.
    pub fn set_local_work_unasked(&self, task_id: &str, head_sha: &str) {
        self.local_work_unasked
            .lock()
            .unwrap()
            .insert((task_id.into(), head_sha.into()));
    }

    /// What `task_id`'s worker's screen shows.
    pub fn set_screen(&self, task_id: &str, screen: &str) {
        self.screens
            .lock()
            .unwrap()
            .insert(task_id.into(), screen.into());
    }

    /// Coordinator window targets by Project id.
    pub fn set_coordinators(&self, coordinators: HashMap<String, String>) {
        *self.coordinators.lock().unwrap() = coordinators;
    }

    /// Appends a status entry to an engine task's log.
    pub fn push_status(&self, task_id: &str, entry: StatusEntry) {
        self.status
            .lock()
            .unwrap()
            .entry(task_id.to_string())
            .or_default()
            .push(entry);
    }

    /// What each next look at a review finds, the last one from then on.
    /// Without any, a review finds nothing wrong.
    pub fn set_review(&self, stages: Vec<ReviewStage>) {
        *self.review_stages.lock().unwrap() = stages;
    }

    /// The reviews started, and the ids of those ended.
    pub fn reviews(&self) -> (Vec<ReviewRequest>, Vec<String>) {
        let ended = self.reviews_ended.lock().unwrap().clone();
        (self.reviews.lock().unwrap().clone(), ended)
    }

    /// The heads [`EngineAdapter::verify_head`] ran on, in order. It answers
    /// with the evidence [`StubEngine::set_evidence`] set.
    pub fn verified(&self) -> Vec<HeadToVerify> {
        self.verified.lock().unwrap().clone()
    }

    /// Gate results for an engine task, with artifacts under `dir`.
    pub fn set_evidence(&self, task_id: &str, evidence: Evidence, dir: PathBuf) {
        self.evidence
            .lock()
            .unwrap()
            .insert(task_id.to_string(), (evidence, dir));
    }

    /// The current worker spawn of an engine task.
    pub fn set_brief(&self, task_id: &str, brief: EngineBrief) {
        self.briefs
            .lock()
            .unwrap()
            .insert(task_id.to_string(), brief);
    }

    pub fn set_spawn(&self, task_id: &str, spawn: EngineSpawn) {
        self.spawns
            .lock()
            .unwrap()
            .insert(task_id.to_string(), spawn);
    }

    /// What the dispatch resolution reports for an engine task.
    pub fn set_resolution(&self, task_id: &str, resolution: Result<EngineResolution, String>) {
        self.resolutions
            .lock()
            .unwrap()
            .insert(task_id.to_string(), resolution);
    }

    /// Engine task ids the dispatch resolution ran for, oldest first.
    pub fn resolved(&self) -> Vec<String> {
        self.resolved.lock().unwrap().clone()
    }

    /// What the dispatch resolution reports for any description.
    pub fn set_description_resolution(&self, resolution: Result<EngineResolution, String>) {
        *self.description_resolution.lock().unwrap() = Some(resolution);
    }

    /// Descriptions the dispatch resolution ran for, oldest first.
    pub fn described(&self) -> Vec<String> {
        self.described.lock().unwrap().clone()
    }

    /// Make the engine task's worktree hold work that has not landed, so
    /// releasing it keeps it.
    pub fn set_unlanded(&self, task_id: &str, unlanded: bool) {
        let mut set = self.unlanded.lock().unwrap();
        if unlanded {
            set.insert(task_id.to_string());
        } else {
            set.remove(task_id);
        }
    }

    /// Writes received so far, oldest first.
    pub fn writes(&self) -> Vec<StubWrite> {
        self.writes.lock().unwrap().clone()
    }

    /// Fail the next merge telling with no leftovers, once.
    pub fn fail_next_clean_tell(&self) {
        *self.fail_next_clean_tell.lock().unwrap() = true;
    }

    /// Make every later write fail as an engine command error.
    pub fn fail_writes(&self, message: Option<&str>) {
        *self.write_error.lock().unwrap() = message.map(str::to_string);
    }

    /// Refuse every later merge as the guarded merge does, with `reason` and
    /// whether the refusal ends with no one acting; `None` merges again.
    pub fn refuse_merges(&self, refusal: Option<(&str, bool)>) {
        *self.merge_refusal.lock().unwrap() = refusal.map(|(r, retry)| {
            (
                r.to_string(),
                retry,
                if retry {
                    quark_verify::RefusalCause::MainMoved
                } else {
                    quark_verify::RefusalCause::Refused
                },
            )
        });
    }

    /// Refuse every later merge with an explicit typed cause.
    pub fn refuse_merges_with_cause(
        &self,
        refusal: Option<(&str, bool, quark_verify::RefusalCause)>,
    ) {
        *self.merge_refusal.lock().unwrap() =
            refusal.map(|(r, retry, cause)| (r.to_string(), retry, cause));
    }

    /// How many merges were asked for, refused or not.
    pub fn merge_attempts(&self) -> usize {
        *self.merge_attempts.lock().unwrap()
    }

    /// What [`EngineAdapter::base_clear`] answers from now on.
    pub fn set_base_clear(&self, clear: bool) {
        *self.base_clear.lock().unwrap() = clear;
    }

    /// How many times [`EngineAdapter::base_clear`] was asked.
    pub fn base_clear_asks(&self) -> usize {
        *self.base_clear_asks.lock().unwrap()
    }

    fn accept(&self, write: StubWrite) -> Result<(), EngineError> {
        if let Some(m) = self.write_error.lock().unwrap().clone() {
            return Err(EngineError::Command(m));
        }
        self.writes.lock().unwrap().push(write);
        Ok(())
    }
}

#[async_trait]
impl EngineAdapter for StubEngine {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn switches_coordinators(&self) -> bool {
        true
    }

    async fn coordinator_terminals(
        &self,
        _command: &Path,
    ) -> Result<HashMap<String, String>, EngineError> {
        Ok(self.coordinators.lock().unwrap().clone())
    }

    async fn snapshot(&self, _ws: &WorkspaceRef) -> Result<FleetSnapshot, EngineError> {
        Ok(self.snapshot.lock().unwrap().clone())
    }

    async fn status_tail(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        offset: u64,
    ) -> Result<StatusTail, EngineError> {
        let status = self.status.lock().unwrap();
        let log = status.get(task_id).map(Vec::as_slice).unwrap_or_default();
        let start = (offset as usize).min(log.len());
        Ok(StatusTail {
            entries: log[start..].to_vec(),
            next_offset: log.len() as u64,
        })
    }

    async fn holds(&self, _ws: &WorkspaceRef) -> Result<Vec<Hold>, EngineError> {
        Ok(self.holds.lock().unwrap().clone())
    }

    async fn worker_unhealthy(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        reason: &str,
        _written_at: Option<std::time::SystemTime>,
    ) -> Result<bool, EngineError> {
        let mut unhealthy = self.unhealthy.lock().unwrap();
        if unhealthy.get(task_id).map(String::as_str) == Some(reason) {
            return Ok(false);
        }
        unhealthy.insert(task_id.into(), reason.into());
        drop(unhealthy);
        self.accept(StubWrite::Health {
            task_id: task_id.into(),
            unhealthy: Some(reason.into()),
        })?;
        Ok(true)
    }

    async fn worker_healthy(&self, _ws: &WorkspaceRef, task_id: &str) -> Result<bool, EngineError> {
        if self.unhealthy.lock().unwrap().remove(task_id).is_none() {
            return Ok(false);
        }
        self.accept(StubWrite::Health {
            task_id: task_id.into(),
            unhealthy: None,
        })?;
        Ok(true)
    }

    async fn screen(&self, _ws: &WorkspaceRef, task_id: &str) -> Result<String, EngineError> {
        self.screens
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .ok_or_else(|| EngineError::TaskNotFound(task_id.into()))
    }

    async fn queued_refusal(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Option<EngineError>, EngineError> {
        if self.queued.lock().unwrap().contains(task_id) {
            return Ok(Some(EngineError::Queued(
                "this task is waiting in the queue and has not started; its worker does not exist yet; cancel it and start it again with other instructions"
                    .to_string(),
            )));
        }
        Ok(None)
    }

    async fn send_message(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        text: &str,
        _start_id: Option<String>,
    ) -> Result<(), EngineError> {
        if let Some(e) = self.queued_refusal(ws, task_id).await? {
            return Err(e);
        }
        self.accept(StubWrite::Message {
            task_id: task_id.into(),
            text: text.into(),
        })
    }

    /// Records the answer and drops the hold, as an engine would.
    async fn answer(
        &self,
        _ws: &WorkspaceRef,
        hold_id: &str,
        answer: &str,
        answered_by: &str,
        _start_id: Option<String>,
    ) -> Result<(), EngineError> {
        if !self.holds.lock().unwrap().iter().any(|h| h.id == hold_id) {
            return Err(EngineError::Invalid(format!(
                "no open question {hold_id} in the engine"
            )));
        }
        self.accept(StubWrite::Answer {
            hold_id: hold_id.into(),
            answer: answer.into(),
            answered_by: answered_by.into(),
        })?;
        self.holds.lock().unwrap().retain(|h| h.id != hold_id);
        Ok(())
    }

    async fn control(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        action: &TaskControl,
    ) -> Result<(), EngineError> {
        if !matches!(action, TaskControl::Cancel) {
            if let Some(e) = self.queued_refusal(ws, task_id).await? {
                return Err(e);
            }
        }
        self.accept(StubWrite::Control {
            task_id: task_id.into(),
            action: action.clone(),
        })
    }

    async fn release_worktree(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<WorktreeRelease, EngineError> {
        self.accept(StubWrite::ReleaseWorktree {
            task_id: task_id.into(),
        })?;
        Ok(if self.unlanded.lock().unwrap().contains(task_id) {
            WorktreeRelease::Kept {
                uncommitted: true,
                unpushed_commits: 0,
            }
        } else {
            WorktreeRelease::Returned
        })
    }

    async fn discard_worktree(&self, _ws: &WorkspaceRef, task_id: &str) -> Result<(), EngineError> {
        self.accept(StubWrite::DiscardWorktree {
            task_id: task_id.into(),
        })?;
        self.unlanded.lock().unwrap().remove(task_id);
        Ok(())
    }

    async fn forget_coordinator(
        &self,
        _command: &Path,
        project_id: &str,
    ) -> Result<(), EngineError> {
        self.coordinators.lock().unwrap().remove(project_id);
        self.accept(StubWrite::ForgetCoordinator {
            project_id: project_id.into(),
        })
    }

    async fn verify_head(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        head: &HeadToVerify,
    ) -> Result<Option<Evidence>, EngineError> {
        if let Some(e) = self.write_error.lock().unwrap().clone() {
            return Err(EngineError::Command(e));
        }
        self.verified.lock().unwrap().push(head.clone());
        self.gate_evidence(ws, task_id).await
    }

    async fn start_review(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        request: &ReviewRequest,
    ) -> Result<String, EngineError> {
        let mut reviews = self.reviews.lock().unwrap();
        reviews.push(request.clone());
        Ok(format!("review.{task_id}.{}", reviews.len()))
    }

    async fn review(&self, _ws: &WorkspaceRef, _review: &str) -> Result<ReviewStage, EngineError> {
        let mut stages = self.review_stages.lock().unwrap();
        Ok(match stages.len() {
            0 => ReviewStage::Done {
                review: Review {
                    summary: "Fine.".into(),
                    findings: Vec::new(),
                    features: Vec::new(),
                },
                harness: "codex".into(),
                model: None,
            },
            1 => stages[0].clone(),
            _ => stages.remove(0),
        })
    }

    async fn keep_evidence(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        head: &str,
        gate: quark_systems::Gate,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<Evidence, EngineError> {
        let mut evidence = self.evidence.lock().unwrap();
        let (e, dir) = evidence
            .entry(task_id.into())
            .or_insert_with(|| (new_evidence(head), PathBuf::new()));
        for (id, bytes) in files {
            let path = dir.join(id);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, bytes)?;
        }
        add_gate(e, gate);
        Ok(e.clone())
    }

    async fn end_review(&self, _ws: &WorkspaceRef, review: &str) -> Result<(), EngineError> {
        self.reviews_ended.lock().unwrap().push(review.into());
        Ok(())
    }

    async fn gate_evidence(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Option<Evidence>, EngineError> {
        Ok(self
            .evidence
            .lock()
            .unwrap()
            .get(task_id)
            .map(|(e, _)| e.clone()))
    }

    fn gate_artifact(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        path: &str,
    ) -> Result<PathBuf, EngineError> {
        let evidence = self.evidence.lock().unwrap();
        let (e, dir) = evidence
            .get(task_id)
            .ok_or_else(|| EngineError::TaskNotFound(task_id.into()))?;
        listed_artifact(e, path)?;
        Ok(dir.join(path))
    }

    async fn base_clear(
        &self,
        _project_id: &str,
        _repo: &str,
        _base: &str,
    ) -> Result<bool, EngineError> {
        *self.base_clear_asks.lock().unwrap() += 1;
        Ok(*self.base_clear.lock().unwrap())
    }

    async fn merge_pull_request(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        *self.merge_attempts.lock().unwrap() += 1;
        if let Some((reason, retry, cause)) = self.merge_refusal.lock().unwrap().clone() {
            return Err(EngineError::MergeRefused {
                reason,
                retry,
                cause,
            });
        }
        self.merge_pull_request_with_recheck(
            _ws,
            task_id,
            url,
            method,
            quark_systems::MergeRecheck::Always,
            &[],
        )
        .await
    }

    async fn merge_pull_request_with_recheck(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
    ) -> Result<(), EngineError> {
        *self.merge_attempts.lock().unwrap() += 1;
        if let Some((reason, retry, cause)) = self.merge_refusal.lock().unwrap().clone() {
            return Err(EngineError::MergeRefused {
                reason,
                retry,
                cause,
            });
        }
        self.accept(StubWrite::MergePullRequest {
            task_id: task_id.into(),
            url: url.into(),
            method,
            recheck,
            exempt: exempt.to_vec(),
        })
    }

    async fn merge_untasked_pull_request(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        self.merge_untasked_pull_request_with_recheck(
            ws,
            url,
            method,
            quark_systems::MergeRecheck::Always,
            &[],
        )
        .await
    }

    async fn merge_untasked_pull_request_with_recheck(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
    ) -> Result<(), EngineError> {
        *self.merge_attempts.lock().unwrap() += 1;
        if let Some((reason, retry, cause)) = self.merge_refusal.lock().unwrap().clone() {
            return Err(EngineError::MergeRefused {
                reason,
                retry,
                cause,
            });
        }
        self.accept(StubWrite::MergeUntaskedPullRequest {
            project_id: ws.project_id.clone(),
            url: url.into(),
            method,
            recheck,
            exempt: exempt.to_vec(),
        })
    }

    async fn merge_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        if *self.merge_head_mismatch.lock().unwrap() {
            *self.merge_head_mismatch.lock().unwrap() = false;
            return Err(EngineError::MergeRefused {
                reason: format!(
                    "the head moved from {}: re-decide on the new head",
                    expected_head.unwrap_or("(no head)")
                ),
                retry: true,
                cause: quark_verify::RefusalCause::HeadMoved,
            });
        }
        self.merge_pull_request_with_recheck(ws, task_id, url, method, recheck, exempt)
            .await
    }

    async fn merge_untasked_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        if *self.merge_head_mismatch.lock().unwrap() {
            *self.merge_head_mismatch.lock().unwrap() = false;
            return Err(EngineError::MergeRefused {
                reason: format!(
                    "the head moved from {}: re-decide on the new head",
                    expected_head.unwrap_or("(no head)")
                ),
                retry: true,
                cause: quark_verify::RefusalCause::HeadMoved,
            });
        }
        self.merge_untasked_pull_request_with_recheck(ws, url, method, recheck, exempt)
            .await
    }

    async fn pull_request_merged(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
    ) -> Result<(), EngineError> {
        self.pull_request_merged_with_left(_ws, task_id, url, &[])
            .await
    }

    async fn pull_request_merged_with_left(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        left: &[String],
    ) -> Result<(), EngineError> {
        if left.is_empty() && *self.fail_next_clean_tell.lock().unwrap() {
            *self.fail_next_clean_tell.lock().unwrap() = false;
            return Err(EngineError::Command("clean telling refused".into()));
        }
        self.accept(StubWrite::PullRequestMerged {
            task_id: task_id.into(),
            url: url.into(),
            left: left.to_vec(),
        })
    }

    async fn warm_host_local_work(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        head_sha: &str,
        _query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<LocalWork>, EngineError> {
        if self
            .local_work_unasked
            .lock()
            .unwrap()
            .contains(&(task_id.into(), head_sha.into()))
        {
            return Ok(None);
        }
        let work = self
            .local_work_by_head
            .lock()
            .unwrap()
            .get(&(task_id.into(), head_sha.into()))
            .cloned()
            .or_else(|| self.local_work.lock().unwrap().get(task_id).cloned())
            .unwrap_or_default();
        self.warm_local_work
            .lock()
            .unwrap()
            .insert((task_id.into(), head_sha.into()), work.clone());
        Ok(Some(work))
    }

    async fn local_work(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<LocalWork, EngineError> {
        self.local_work_queries.lock().unwrap().push((
            task_id.into(),
            head_sha.into(),
            query.clone(),
        ));
        if self
            .local_work_unasked
            .lock()
            .unwrap()
            .contains(&(task_id.into(), head_sha.into()))
        {
            if let Some(work) = self
                .warm_local_work
                .lock()
                .unwrap()
                .get(&(task_id.into(), head_sha.into()))
                .cloned()
            {
                return Ok(work);
            }
            return Err(EngineError::HostUnasked(format!(
                "worker host could not be asked about head {head_sha}"
            )));
        }
        if let Some(work) = self
            .local_work_by_head
            .lock()
            .unwrap()
            .get(&(task_id.into(), head_sha.into()))
        {
            return Ok(work.clone());
        }
        Ok(self
            .local_work
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn merge_held(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
        reason: &str,
    ) -> Result<(), EngineError> {
        if *self.fail_next_merge_held.lock().unwrap() {
            *self.fail_next_merge_held.lock().unwrap() = false;
            return Err(EngineError::Command("coordinator not reached".into()));
        }
        self.accept(StubWrite::MergeHeld {
            task_id: task_id.into(),
            url: url.into(),
            reason: reason.into(),
        })
    }

    async fn worker_can_answer(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<bool, EngineError> {
        Ok(!self.cannot_answer.lock().unwrap().contains(task_id))
    }

    async fn worker_working_after_done(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<bool, EngineError> {
        Ok(self.working_after_done.lock().unwrap().contains(task_id))
    }

    async fn worker_read_unanswered(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Vec<TaskMessage>, EngineError> {
        Ok(self
            .read_unanswered
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn open_decisions(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Vec<String>, EngineError> {
        Ok(self
            .decisions
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn messages(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Vec<TaskMessage>, EngineError> {
        Ok(self
            .steers
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn coordinator_pull_request_merged(
        &self,
        ws: &WorkspaceRef,
        url: &str,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::CoordinatorPullRequestMerged {
            project_id: ws.project_id.clone(),
            url: url.into(),
        })
    }

    async fn pull_request_stranded(
        &self,
        _ws: &WorkspaceRef,
        task_id: Option<&str>,
        url: &str,
        base: &str,
        default_branch: &str,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::PullRequestStranded {
            task_id: task_id.map(str::to_string),
            url: url.into(),
            base: base.into(),
            default_branch: default_branch.into(),
        })
    }

    async fn pull_request_base_closed(
        &self,
        _ws: &WorkspaceRef,
        task_id: Option<&str>,
        url: &str,
        base: &str,
        below: &str,
        _default_branch: &str,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::PullRequestBaseClosed {
            task_id: task_id.map(str::to_string),
            url: url.into(),
            base: base.into(),
            below: below.into(),
        })
    }

    async fn pull_requests_closed(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        urls: &[String],
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::PullRequestsClosed {
            task_id: task_id.into(),
            urls: urls.to_vec(),
        })
    }

    async fn remove_pull_request(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        url: &str,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::RemovePullRequest {
            task_id: task_id.into(),
            url: url.into(),
        })
    }

    async fn set_standing_approval(
        &self,
        _ws: &WorkspaceRef,
        repos: &[String],
        on: bool,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::StandingApproval {
            repos: repos.to_vec(),
            on,
        })
    }

    async fn add_source(
        &self,
        _command: &Path,
        source: &SourceRepo,
        _delivery: DeliveryPolicy,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::AddSource {
            name: source.name.clone(),
            url: source.url.clone(),
        })
    }

    async fn seed_workspace(
        &self,
        _command: &Path,
        plan: &WorkspacePlan,
    ) -> Result<PathBuf, EngineError> {
        self.accept(StubWrite::SeedWorkspace {
            project_id: plan.project_id.clone(),
            sources: plan.sources.iter().map(|s| s.name.clone()).collect(),
        })?;
        std::fs::create_dir_all(&plan.root)?;
        Ok(plan.root.clone())
    }

    async fn start_coordinator(
        &self,
        _command: &Path,
        ws: &WorkspaceRef,
        agent: &AgentConfig,
        account_env: &[(String, String)],
        resume: bool,
    ) -> Result<(), EngineError> {
        self.accept(StubWrite::StartCoordinator {
            project_id: ws.project_id.clone(),
            harness: agent.harness.clone(),
            account_env: account_env.to_vec(),
            resume,
        })
    }

    fn account_envs(&self) -> &'static [&'static str] {
        STUB_ACCOUNT_ENVS
    }

    async fn spawn(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Option<EngineSpawn>, EngineError> {
        Ok(self.spawns.lock().unwrap().get(task_id).cloned())
    }

    async fn brief(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
    ) -> Result<Option<EngineBrief>, EngineError> {
        Ok(self.briefs.lock().unwrap().get(task_id).cloned())
    }

    async fn resolve_dispatch(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        _project: Option<&str>,
    ) -> Result<Option<EngineResolution>, EngineError> {
        self.resolved.lock().unwrap().push(task_id.to_string());
        match self.resolutions.lock().unwrap().get(task_id) {
            None => Ok(None),
            Some(Ok(r)) => Ok(Some(r.clone())),
            Some(Err(e)) => Err(EngineError::Command(e.clone())),
        }
    }

    async fn resolve_description(
        &self,
        _ws: &WorkspaceRef,
        description: &str,
    ) -> Result<Option<EngineResolution>, EngineError> {
        self.described.lock().unwrap().push(description.to_string());
        match self.description_resolution.lock().unwrap().clone() {
            None => Ok(None),
            Some(Ok(r)) => Ok(Some(r)),
            Some(Err(e)) => Err(EngineError::Command(e)),
        }
    }

    async fn set_gates(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        self.accept(StubWrite::Gates {
            project_id: ws.project_id.clone(),
            config: config.to_string(),
        })
    }

    async fn set_crew_dispatch(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        self.accept(StubWrite::CrewDispatch {
            project_id: ws.project_id.clone(),
            config: config.to_string(),
        })
    }

    /// Ids are `stub-<n>`. A task with an agent starts on it; one without
    /// escalates, since the stub has no dispatch rules.
    async fn start_task(
        &self,
        _ws: &WorkspaceRef,
        task: &NewTask,
    ) -> Result<TaskStart, EngineError> {
        self.accept(StubWrite::StartTask { task: task.clone() })?;
        let n = self
            .writes()
            .iter()
            .filter(|w| matches!(w, StubWrite::StartTask { .. }))
            .count();
        let outcome = match &task.agent {
            Some(a) => stub_started(a),
            None => StartOutcome::Escalated {
                reason: "the stub engine has no dispatch rules".into(),
            },
        };
        Ok(TaskStart {
            task_id: format!("stub-{n}"),
            outcome,
        })
    }

    async fn choose_profile(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        agent: &AgentConfig,
    ) -> Result<TaskStart, EngineError> {
        self.accept(StubWrite::ChooseProfile {
            task_id: task_id.into(),
            agent: agent.clone(),
        })?;
        Ok(TaskStart {
            task_id: task_id.into(),
            outcome: stub_started(agent),
        })
    }

    /// The rule's agent is `stub-<rule>`.
    async fn choose_rule(
        &self,
        _ws: &WorkspaceRef,
        task_id: &str,
        rule: &str,
        candidate: Option<usize>,
    ) -> Result<TaskStart, EngineError> {
        self.accept(StubWrite::ChooseRule {
            task_id: task_id.into(),
            rule: rule.into(),
            candidate,
        })?;
        Ok(TaskStart {
            task_id: task_id.into(),
            outcome: StartOutcome::Started {
                harness: format!("stub-{rule}"),
                model: None,
                effort: None,
                account: None,
            },
        })
    }
}

fn stub_started(agent: &AgentConfig) -> StartOutcome {
    StartOutcome::Started {
        harness: agent.harness.clone(),
        model: agent.model.clone(),
        effort: agent.effort.clone(),
        account: None,
    }
}
