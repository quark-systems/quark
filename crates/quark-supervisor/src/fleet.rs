//! The supervisor's view of its tasks, rebuilt from the event log.
//!
//! [`Fleet`] folds `supervisor.*` events into one [`Worker`] record per
//! task. Like every read model it is replay-safe: an event at or below the
//! position it has applied is skipped. It is also the
//! [`quark_worker::TaskDirectory`] the worker protocol checks callers
//! against, so a message from a replaced generation is refused as soon as
//! the new one is launched.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::session::SessionId;
use quark_core::worker::{WorkerEnvelope, WorkerMessage};
use quark_core::worktree::{ReturnOutcome, Worktree};
use quark_core::{Event, ProjectId, ReadModel, Result, Seq, TaskEvent, TaskId};
use quark_harness::ManifestRegistry;
use quark_worker::{Binding, PreviousGeneration, TaskDirectory};
use serde::{Deserialize, Serialize};

use crate::events::{Assignment, Cause, SupervisorEvent, PREFIX};

/// A steering message and whether it reached a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Steer {
    pub id: String,
    pub text: String,
    /// Opaque id of the start record naming who sent this message.
    #[serde(default)]
    pub start_id: Option<String>,
    /// The generation it reached, once delivered.
    pub delivered_to: Option<String>,
    /// When it was recorded.
    #[serde(default)]
    pub sent_at: Option<SystemTime>,
    /// When it was typed into the worker's session.
    #[serde(default)]
    pub delivered_at: Option<SystemTime>,
    /// Where its delivery is in the log; only worker messages after it
    /// acknowledge it.
    #[serde(default)]
    pub delivered_seq: Option<Seq>,
    /// The status file as it stood when this message was typed, when it
    /// could be read. A status-file line at or below it in the same file
    /// was already there before the message and never answers it; a line
    /// past it answers as before. When a line at or below it is the only
    /// report, the message stays unanswered until a later line past the
    /// mark (or a report through another transport) arrives: that later
    /// report is what ends the wait, never a clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_mark: Option<quark_core::worker::StatusMark>,
    /// When the worker that got it started a turn (its harness's `busy`
    /// hook) after delivery.
    #[serde(default)]
    pub read_at: Option<SystemTime>,
    /// When the worker that got it finished a turn or reported after
    /// delivery.
    #[serde(default)]
    pub answered_at: Option<SystemTime>,
    /// The generation that answered it, when it did. A hand-over resets
    /// an answer from a previous generation, but not one from the new
    /// generation itself: its early report may be applied before the
    /// delivery that hands the message over, and the hand-over must not
    /// undo it.
    #[serde(default)]
    pub answered_by: Option<String>,
    /// Read (`busy` or a pull request named) with no closing report
    /// since: the end of a turn sets `answered_at` but does not
    /// close the round. Cleared only by a closing report (done,
    /// failed, blocked or a question), a hand-over, or a park of
    /// this generation, so an upgrade does not re-open rounds a
    /// worker already parked under the old rule.
    #[serde(default)]
    pub read_unanswered: bool,
}

/// The opening of a fleet-check nudge: a message about the old worker's
/// silence, which means nothing to a replacement worker and is never
/// handed over. Shared by the fleet check that writes it and
/// [`Worker::handed_over`], which leaves it out.
pub const FLEET_CHECK_NUDGE_PREFIX: &str = "Quark's fleet check:";

/// Where a steering message is, as the coordinator and the app show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerStatus {
    /// Recorded, waiting for a live worker.
    Queued,
    /// Typed into the worker's session; the worker has not reacted since.
    Delivered,
    /// The worker started a turn after it, but has not finished one.
    Read,
    /// The worker finished a turn or reported after it.
    Answered,
}

impl SteerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SteerStatus::Queued => "queued",
            SteerStatus::Delivered => "delivered",
            SteerStatus::Read => "read",
            SteerStatus::Answered => "answered",
        }
    }
}

impl Steer {
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            start_id: None,
            delivered_to: None,
            sent_at: None,
            delivered_at: None,
            delivered_seq: None,
            delivered_mark: None,
            read_at: None,
            answered_at: None,
            answered_by: None,
            read_unanswered: false,
        }
    }

    /// Delivered and read with no closing report since: the
    /// one test for a read-unanswered message.
    pub fn is_read_unanswered(&self) -> bool {
        self.delivered_to.is_some()
            && self.read_at.is_some()
            && self.read_unanswered
            && !self.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
    }

    /// Whether `message` closes a round: a closing report, not the
    /// end of a turn. `done`, `failed`, `blocked` (waiting on a
    /// decision) and a question to the coordinator close it;
    /// `working` and the signals do not.
    pub fn is_closing_report(message: &WorkerMessage) -> bool {
        match message {
            WorkerMessage::Done { .. }
            | WorkerMessage::Review { .. }
            | WorkerMessage::Ask { .. } => true,
            WorkerMessage::Report { state, .. } => matches!(
                state.to_ascii_lowercase().as_str(),
                "done" | "failed" | "blocked" | "needs-decision" | "paused"
            ),
            _ => false,
        }
    }

    pub fn status(&self) -> SteerStatus {
        if self.answered_at.is_some() {
            SteerStatus::Answered
        } else if self.read_at.is_some() {
            SteerStatus::Read
        } else if self.delivered_to.is_some() {
            SteerStatus::Delivered
        } else {
            SteerStatus::Queued
        }
    }

    /// Whether a worker message at `seq` (from a status file at
    /// `file`) comes after this message was typed in: past the
    /// delivery's sequence, and not a status-file line that was
    /// already there when the message was typed. A line in a
    /// different file (a later generation's status file, or a
    /// replaced one) is not below the mark and counts. The one
    /// test, for [`Steer::acknowledge`] and for closing a read
    /// round, so the two cannot drift.
    fn comes_after_delivery(
        &self,
        seq: Seq,
        file: Option<&quark_core::worker::StatusMark>,
    ) -> bool {
        if self.delivered_seq.is_some_and(|d| seq <= d) {
            return false;
        }
        if let (Some(mark), Some(file)) = (&self.delivered_mark, file) {
            // At or below the mark's epoch: a reader rebuilt after a
            // restart starts at epoch zero, below a persisted mark's
            // epoch, and its pre-delivery lines still fall under it.
            if mark.identity == file.identity && file.epoch <= mark.epoch && file.len <= mark.len {
                return false;
            }
        }
        true
    }

    /// A worker message from `generation` at `seq`: a turn starting, or
    /// naming a pull request, reads the message; anything else answers
    /// it. Naming a pull request is not answering: the worker may
    /// still be working on the message, and the steer must stay
    /// unanswered (holding a merge) until a turn ends or it reports.
    fn acknowledge(
        &mut self,
        generation: &str,
        seq: Seq,
        at: SystemTime,
        message: &WorkerMessage,
        file: Option<&quark_core::worker::StatusMark>,
    ) {
        if self.delivered_to.as_deref() != Some(generation)
            || self.answered_at.is_some()
            || !self.comes_after_delivery(seq, file)
        {
            return;
        }
        match message {
            // The agent starting says nothing about a message.
            WorkerMessage::Signal { signal } if signal == "ready" => {}
            WorkerMessage::Signal { signal } if signal == "busy" => {
                self.read_at.get_or_insert(at);
                if !self.text.starts_with(FLEET_CHECK_NUDGE_PREFIX) {
                    self.read_unanswered = true;
                }
            }
            // Naming a pull request shows the worker has seen the
            // message, like `busy`, but says nothing about finishing
            // the work it started on.
            WorkerMessage::PullRequest { .. } => {
                self.read_at.get_or_insert(at);
                if !self.text.starts_with(FLEET_CHECK_NUDGE_PREFIX) {
                    self.read_unanswered = true;
                }
            }
            _ => {
                self.read_at.get_or_insert(at);
                self.answered_at = Some(at);
                self.answered_by = Some(generation.to_string());
                // Any other message shows reading: a `turn_end`
                // or a `working` report from a harness that never
                // sends `busy` (Codex, Grok, Kimi) still read the
                // message. Only a closing report ends the round.
                if !Steer::is_closing_report(message)
                    && !self.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                {
                    self.read_unanswered = true;
                }
            }
        }
    }
}

/// Why the worker of a generation cannot work until a person acts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unhealthy {
    pub generation: String,
    pub reason: String,
    pub since: SystemTime,
}

/// The newest report a worker made for its task: what it said, when,
/// and whether a `done` came before it. The round belongs to the task,
/// not the generation, so this is kept across wakes and relaunches
/// (only a spawn starts over). Rebuilt from the event log, so a
/// restart sees the same round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastReport {
    pub generation: String,
    /// Lower-case report state: `working`, `done`, `blocked`, … (`done`
    /// and `review` for the `Done` and `Review` messages).
    pub state: String,
    pub note: String,
    pub at: SystemTime,
    /// A `done` was reported for the task before this report.
    pub done_before: bool,
}

/// A worker stopped while it waited, to be woken when it is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parked {
    pub generation: String,
    pub since: SystemTime,
    /// Parked after stopping before reporting done, not while waiting.
    #[serde(default)]
    pub stopped_mid: bool,
    /// Redacted, one-line background command stopped with it, if any.
    #[serde(default)]
    pub background_command: Option<String>,
}

/// A session check that could not tell whether the conversation still
/// exists, waiting to be asked again on a later tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingResume {
    pub generation: String,
    /// Start record id carried by an opening, if any.
    #[serde(default)]
    pub start_id: Option<String>,
    /// When the first "cannot tell" was seen.
    pub first_at: SystemTime,
    /// When it was last asked again.
    pub last_at: SystemTime,
    /// How many times it has been asked, counting the first.
    pub checks: u32,
    /// Whether the log already says a new conversation was started
    /// because it still could not be told.
    pub noted: bool,
    /// A person opened its terminal while the check was waiting, so
    /// ticks keep carrying it even with no message waiting.
    #[serde(default)]
    pub opened: bool,
}

/// The worker generation currently on a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Generation {
    pub id: String,
    pub session: SessionId,
    pub backend: String,
    pub cause: Cause,
    pub dir: PathBuf,
    pub harness: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The agent's own id for its conversation (OpenCode's `ses_…`), when
    /// Quark chose it at launch. `session` is the terminal it runs in.
    #[serde(default)]
    pub agent_session: Option<String>,
    /// SHA-256 hex of the generation's access token; `None` for a
    /// generation launched before tokens existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash: Option<String>,
    /// Whether this generation was started in the process-only
    /// wrapper; `None` for older generations and worker hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_only: Option<bool>,
    /// Whether the process-only setting was on when this generation
    /// was launched, when the launch could tell. Absent for older
    /// generations, worker hosts, `Sandbox` assignments and
    /// launches without a setting file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_only_setting: Option<bool>,
    /// Why this generation started without the process-only wrapper
    /// although the setting was on, when it did. Absent for wrapped
    /// generations, for generations started with the setting off, and
    /// for generations recorded by older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_only_fallback: Option<String>,
    /// Set once its session ended, with the exit code if one is known.
    pub exited: Option<Option<i32>>,
    /// When its session ended, as recorded: an anchor, in this
    /// machine's clock, that its server was gone by then.
    #[serde(default)]
    pub exited_at: Option<SystemTime>,
    /// When it was launched.
    #[serde(default)]
    pub started_at: Option<SystemTime>,
    /// Whether the worker is currently inside a harness turn.
    #[serde(default)]
    pub in_turn: bool,
    /// When the worker last started, ended, or reported turn activity.
    #[serde(default)]
    pub last_turn_at: Option<SystemTime>,
}

impl Generation {
    /// The worker's status file, its file-protocol fallback.
    pub fn status_file(&self) -> PathBuf {
        self.dir.join(crate::launch::STATUS_FILE)
    }
}

/// A generation that ran this long before its host was lost got real work
/// done: the losses before it no longer count.
const STEADY_AFTER: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// One supervised task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    pub project: ProjectId,
    pub task: TaskId,
    pub assignment: Assignment,
    pub worktree: Option<Worktree>,
    /// When the task took its worktree. Pool slots are reused, so session
    /// logs in the directory from before this belong to an earlier task.
    #[serde(default)]
    pub worktree_at: Option<SystemTime>,
    pub current: Option<Generation>,
    /// Generations started by the supervisor itself since the last spawn
    /// or relaunch a caller asked for.
    pub recoveries: u32,
    /// How many of its generations in a row were lost with their worker
    /// host. Not among [`Worker::recoveries`]; one that ran
    /// [`STEADY_AFTER`] starts the count over.
    #[serde(default)]
    pub host_losses: u32,
    /// The visible screen the previous generation showed when it ended,
    /// when it could be captured. Kept across a recovery launch, so the
    /// next exit can be compared with it; cleared by a launch a person
    /// or the coordinator asked for, which starts the comparison over.
    #[serde(default)]
    pub last_exit_screen: Option<String>,
    pub steers: Vec<Steer>,
    /// Set while the current generation cannot work until a person acts.
    #[serde(default)]
    pub unhealthy: Option<Unhealthy>,
    /// Set while the current generation is parked: stopped on purpose while
    /// its task waited, not ended.
    #[serde(default)]
    pub parked: Option<Parked>,
    /// Set while the current generation's session check could not tell
    /// whether its conversation still exists and is being asked again.
    #[serde(default)]
    pub resume_pending: Option<PendingResume>,
    /// Launch warnings for the current generation, in the order they
    /// were recorded; a launch can carry more than one.
    #[serde(default)]
    pub warnings: Vec<WorkerWarning>,
    /// Status-file position recorded when each generation ended,
    /// by generation id. When the end happened is the generation's
    /// `exited_at`, not kept twice here.
    #[serde(default)]
    pub end_watermarks: std::collections::HashMap<String, Option<quark_core::worker::StatusMark>>,
    /// Generations already reported as having run again after their
    /// end, so a restart never reports one twice.
    #[serde(default)]
    pub woken_generations: std::collections::HashSet<String>,
    /// Transient prepare failures since the last successful launch. The
    /// launch gives up after a bound, so a passing error that never
    /// passes fails the task instead of retrying for ever.
    #[serde(default)]
    pub prepare_retries: u32,
    /// How the worktree went back, once it has.
    pub released: Option<ReturnOutcome>,
    /// The newest report for the task, if any: kept across wakes and
    /// relaunches, cleared only by a spawn.
    #[serde(default)]
    pub last_report: Option<LastReport>,
    /// Whether a `done` was reported for the task since its last spawn:
    /// a later `working` is then a new round, not the first.
    #[serde(default)]
    pub done_seen: bool,
    /// The pull requests the task has named, minus ones taken off it.
    /// A `Completed` with one in the set is a merge landing; a `done`
    /// without one is not. Read only by the worker-access check.
    #[serde(default)]
    pub pull_requests: std::collections::BTreeSet<String>,
    /// Pull requests taken off the task: a url stays out once removed.
    #[serde(default)]
    pub removed_pull_requests: std::collections::BTreeSet<String>,
    /// The task was cancelled; cleared by a new start or a landing.
    #[serde(default)]
    pub cancelled: bool,
    /// When the task's work landed: a `Completed` while the task had
    /// a pull request. Cleared by a new start.
    #[serde(default)]
    pub landed_at: Option<SystemTime>,
    /// Generations replaced by the current one, by generation id:
    /// only their token hash and end, for the worker-access check.
    /// The hashes stay in this in-memory model only; nothing serves
    /// or exports them.
    #[serde(default)]
    pub previous: BTreeMap<String, PreviousGeneration>,
    /// The current generation was woken about stopping before reporting
    /// done, after the fleet check nudged it and it still did not report:
    /// parking may then go ahead. Recorded so a restart keeps the gate.
    #[serde(default)]
    pub mid_round_woken: Option<String>,
    /// The current generation was told about at the review-round
    /// restart limit, before being parked: parking may then go
    /// ahead, and a restart does not tell twice.
    #[serde(default)]
    pub round_limit_told: Option<String>,
}

/// What a launch warning is about: the worker started but may pause,
/// a prepare is being retried before any worker started, or OpenCode
/// started without Quark's tools.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningKind {
    #[default]
    Launch,
    Retry,
    OpenCodeConfig,
}

/// A launch warning shown on the task: what may pause the worker, or
/// that a prepare is being retried and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerWarning {
    pub generation: String,
    pub reason: String,
    #[serde(default)]
    pub kind: WarningKind,
}

impl Worker {
    /// Steering messages no generation has received yet, oldest first.
    pub fn undelivered(&self) -> impl Iterator<Item = &Steer> {
        self.steers.iter().filter(|s| s.delivered_to.is_none())
    }

    /// Messages a previous generation received but did not answer, to hand
    /// over to a new generation, oldest first. A new session has none of
    /// the previous worker's history, so every such message goes again.
    /// A resumed session may already hold a message it read (`read_at`
    /// set), so only one it never read is sent again: it may have been
    /// typed into a dead screen and never have arrived, and sending it
    /// again is safe because the worker is told to check the state first.
    pub fn handed_over(&self, resume: bool) -> Vec<Steer> {
        self.steers
            .iter()
            .filter(|s| {
                s.delivered_to.is_some()
                    // A message whose turn ended without a closing
                    // report keeps its round open (`read_unanswered`)
                    // even though the turn end set `answered_at`: a
                    // fresh session has none of the history, so it
                    // goes again. A resumed session already holds
                    // a message it read, so the `read_at` exclusion
                    // below still leaves it out.
                    && (s.answered_at.is_none() || s.read_unanswered)
                    && !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                    && !(resume && s.read_at.is_some())
            })
            .cloned()
            .collect()
    }

    /// Whether the worktree has been given back to the pool.
    pub fn is_released(&self) -> bool {
        matches!(self.released, Some(ReturnOutcome::Returned))
    }

    /// The newest steering message delivered to the current generation
    /// that the worker has reacted to (`busy` after delivery, or a
    /// pull request named) and not answered yet, while the generation
    /// is still in that turn. Any such steer counts, not only the
    /// newest delivered one: a later message (a fleet-check nudge)
    /// the worker has not reacted to must not hide an earlier one it
    /// is still working on. A delivered message with no reaction yet
    /// is not this: the worker has not reacted to it.
    pub fn working_steer(&self) -> Option<&Steer> {
        let current = self
            .current
            .as_ref()
            .filter(|g| g.exited.is_none() && g.in_turn)?;
        self.steers.iter().rev().find(|s| {
            s.delivered_to.as_deref() == Some(current.id.as_str())
                && s.read_at.is_some()
                && s.answered_at.is_none()
        })
    }

    /// Whether any steer delivered to the current generation is
    /// unanswered, not only the newest delivered one: an older
    /// message can stay open while a newer one is answered. Unlike
    /// [`Worker::unanswered`], which reports only the newest
    /// delivered steer, this checks every steer for the current
    /// generation, so a round is not over while any of them is open.
    pub fn has_unanswered(&self) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        self.steers.iter().any(|s| {
            s.delivered_to.as_deref() == Some(current.id.as_str()) && s.answered_at.is_none()
        })
    }

    /// The last steering message delivered to the current generation that
    /// it has not answered, if the newest delivered one is unanswered.
    pub fn unanswered(&self) -> Option<&Steer> {
        let current = self.current.as_ref().filter(|g| g.exited.is_none())?;
        self.steers
            .iter()
            .rev()
            .find(|s| s.delivered_to.is_some())
            .filter(|s| {
                s.delivered_to.as_deref() == Some(current.id.as_str()) && s.answered_at.is_none()
            })
    }

    /// When the current generation ended: the earlier of its
    /// session's exit and its parking (of that same generation),
    /// or `None` while neither is recorded.
    pub fn current_end(&self) -> Option<SystemTime> {
        let current = self.current.as_ref()?;
        let parked = self
            .parked
            .as_ref()
            .filter(|p| p.generation == current.id)
            .map(|p| p.since);
        match (current.exited_at, parked) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// When the current generation was parked, while it is.
    pub fn parked_since(&self) -> Option<SystemTime> {
        let current = self.current.as_ref()?;
        self.parked
            .as_ref()
            .filter(|p| p.generation == current.id)
            .map(|p| p.since)
    }

    /// The pending session check for the current generation, while one
    /// is waiting to be asked again.
    pub fn resume_pending(&self) -> Option<&PendingResume> {
        let current = self.current.as_ref()?;
        self.resume_pending
            .as_ref()
            .filter(|p| p.generation == current.id)
    }

    /// The newest report is `working` after a `done`: a new round
    /// started, whether the generation is still in a turn or not.
    pub fn working_after_done(&self) -> bool {
        self.last_report
            .as_ref()
            .is_some_and(|r| r.state == "working" && r.done_before)
    }

    /// Whether a round is open on this task: a `working` report after
    /// a `done` is still the newest report, or a message from the
    /// coordinator or a person delivered to a generation is
    /// unanswered. The fleet check's own nudge does not count:
    /// it is about the old worker's silence, not work to do. The
    /// one test for an open round, answerable after the generation
    /// has ended too (unlike `stopped_mid` and `has_unanswered`,
    /// which require a live generation): a lost worker in review is
    /// recovered, not parked, exactly while this is true. The
    /// message may belong to an earlier generation: a resumed
    /// worker keeps a steer it already read (which
    /// [`Worker::handed_over`] does not send again), and the
    /// round stays open until it answers it. (The merge hold
    /// keeps its own test: `working_after_done`, plus the
    /// unanswered messages `merge_holds` counts itself.)
    pub fn round_open(&self) -> bool {
        self.current.is_some()
            && (self.working_after_done()
                || self.read_unanswered_round()
                || self.steers.iter().any(|s| {
                    s.delivered_to.is_some()
                        && s.answered_at.is_none()
                        && !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                }))
    }

    /// The newest message delivered and read with no closing
    /// report since. The end of a turn does not close it, and
    /// the fleet check's own nudge never opens one.
    pub fn read_unanswered_steer(&self) -> Option<&Steer> {
        self.steers.iter().rev().find(|s| s.is_read_unanswered())
    }

    /// Whether a message was delivered and read with no closing
    /// report since.
    pub fn read_unanswered_round(&self) -> bool {
        self.read_unanswered_steer().is_some()
    }

    /// Whether a fleet-check nudge was already sent about the
    /// read-unanswered message: a nudge delivered after it was
    /// read. Recorded in the log, so a restart does not nudge
    /// about the same message twice.
    pub fn read_round_nudged(&self) -> bool {
        let Some(steer) = self.read_unanswered_steer() else {
            return false;
        };
        let Some(read_at) = steer.read_at else {
            return false;
        };
        self.steers.iter().any(|s| {
            s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
                && s.delivered_at.is_some_and(|d| d > read_at)
        })
    }

    /// Whether the worker stopped with a read message unclosed:
    /// turn ended, live generation, round open by reading.
    pub fn stopped_read(&self) -> bool {
        let Some(g) = self.current.as_ref() else {
            return false;
        };
        g.exited.is_none() && !g.in_turn && self.read_unanswered_round()
    }

    /// The newest message delivered to the current generation that
    /// the worker never reacted to: delivered, not read, not
    /// answered, and not a fleet-check nudge.
    pub fn unanswered_unread(&self) -> Option<&Steer> {
        let current = self.current.as_ref()?;
        self.steers.iter().rev().find(|s| {
            s.delivered_to.as_deref() == Some(current.id.as_str())
                && s.answered_at.is_none()
                && s.read_at.is_none()
                && !s.text.starts_with(FLEET_CHECK_NUDGE_PREFIX)
        })
    }

    /// The one condition for a waiting worker (in review or on a
    /// decision) to count as quiet: it has a round open in the
    /// senses `quiet_workers` lists — stopped in the middle of a
    /// new round, stopped on a read message, in a turn with
    /// `working` after a `done`, a delivered message never
    /// reacted to, working on a steer, or any other open round.
    /// The pass refreshes the watch's screen activity for exactly
    /// these workers, so the two lists cannot drift apart. A
    /// parked worker never reaches it (the pass takes the parked
    /// branch first), and a waiting worker with nothing to do is
    /// not quiet.
    pub fn review_quiet(&self, state: quark_systems::TaskState) -> bool {
        use quark_systems::TaskState::*;
        match state {
            InReview | NeedsDecision => {
                self.stopped_mid()
                    || self.stopped_read()
                    || (state == InReview
                        && self.current.as_ref().is_some_and(|g| g.in_turn)
                        && self.working_after_done())
                    || (state == InReview && self.unanswered_unread().is_some())
                    || (state == InReview && self.working_steer().is_some())
                    || (state == InReview && self.round_open())
            }
            _ => false,
        }
    }

    /// Whether the worker stopped in the middle of a new round: its
    /// turn has ended, its newest report is `working`, and a `done`
    /// came before that report. The round belongs to the task, so
    /// the `done` and the `working` may be in different generations
    /// (a wake or a recovery in between). One test for the
    /// supervisor's parking, the fleet check and the merge hold. A
    /// worker at rest after `done` (newest report `done`) and one
    /// waiting on a decision after asking are not this.
    pub fn stopped_mid(&self) -> bool {
        let Some(g) = self.current.as_ref() else {
            return false;
        };
        g.exited.is_none() && !g.in_turn && self.working_after_done()
    }

    /// The newest report, if any. Kept across a wake or recovery, so
    /// a parked worker's last report still says what it was doing;
    /// a finished or cancelled task is separated from a live round
    /// by `worker_can_answer`, not by dropping the report here.
    pub fn last_report(&self) -> Option<&LastReport> {
        self.current.as_ref()?;
        self.last_report.as_ref()
    }

    /// Why the current generation cannot work, while it cannot.
    pub fn health(&self) -> Option<&Unhealthy> {
        let current = self.current.as_ref()?;
        self.unhealthy
            .as_ref()
            .filter(|u| u.generation == current.id)
    }

    /// The warnings for the current generation, while it has any.
    pub fn warnings(&self) -> Vec<&WorkerWarning> {
        let Some(current) = self.current.as_ref() else {
            return Vec::new();
        };
        self.warnings
            .iter()
            .filter(|w| w.generation == current.id)
            .collect()
    }

    /// Remember a report for the task. Signals and permission
    /// traffic are not reports; a `done` (or a review result) marks
    /// the task as having finished once, so a `working` after it is
    /// a new round.
    /// Whether `message` was a report (not a signal or permission
    /// traffic).
    fn record_report(&mut self, generation: &str, at: SystemTime, message: &WorkerMessage) -> bool {
        let (state, note) = match message {
            WorkerMessage::Report { state, note, .. } => (state.to_ascii_lowercase(), note.clone()),
            WorkerMessage::Done { summary, .. } => ("done".to_string(), summary.clone()),
            WorkerMessage::Review { summary, .. } => ("done".to_string(), summary.clone()),
            WorkerMessage::Ask { question, .. } => ("ask".to_string(), question.clone()),
            _ => return false,
        };
        let done_before = self.done_seen;
        self.last_report = Some(LastReport {
            generation: generation.to_string(),
            state,
            note,
            at,
            done_before,
        });
        if matches!(
            message,
            WorkerMessage::Done { .. } | WorkerMessage::Review { .. }
        ) {
            self.done_seen = true;
        }
        true
    }

    fn apply(&mut self, event: SupervisorEvent, at: SystemTime, seq: Seq) {
        match event {
            SupervisorEvent::Assigned { assignment } => self.assignment = assignment,
            SupervisorEvent::Worktree { worktree } => {
                self.worktree = Some(worktree);
                self.released = None;
            }
            SupervisorEvent::Launched {
                generation,
                session,
                backend,
                cause,
                dir,
                harness,
                model,
                effort,
                agent_session,
                token_hash,
                process_only,
                process_only_setting,
                process_only_fallback,
                ..
            } => {
                // The replaced generation's end, before `parked`
                // is cleared below: a parked generation whose exit
                // was never recorded ends at its parking, not here.
                let old_end = self.current_end();
                self.unhealthy = None;
                self.parked = None;
                self.resume_pending = None;
                self.mid_round_woken = None;
                self.round_limit_told = None;
                // An unfinished round belongs to the task, not the
                // generation: a wake, a crash recovery or a relaunch
                // (same task, worktree and pull request) continues
                // the same round, so its last report and the `done`
                // before it are kept (a `working` in the new
                // generation is still a round after that `done`).
                // Only a spawn starts a new task's work: the round
                // starts over.
                if matches!(cause, Cause::Spawn) {
                    self.last_report = None;
                    self.done_seen = false;
                    for s in &mut self.steers {
                        s.read_unanswered = false;
                    }
                }
                // A new launch starts clean: no warnings, no retry count.
                self.warnings.clear();
                self.prepare_retries = 0;
                match cause {
                    Cause::Recover => {
                        // Keep the previous generation's exit screen: the
                        // next exit is compared with it. Clearing it here
                        // would make the same-screen check always see no
                        // previous screen.
                        let last = self.current.as_ref();
                        let code = last.and_then(|g| g.exited).flatten();
                        let host_lost = self.assignment.host.is_some()
                            && code.is_none_or(|c| c == crate::hosts::NO_WORKTREE);
                        match host_lost {
                            true => self.host_losses += 1,
                            false => self.recoveries += 1,
                        }
                    }
                    Cause::Spawn | Cause::Relaunch | Cause::Wake => {
                        self.recoveries = 0;
                        self.host_losses = 0;
                        self.last_exit_screen = None;
                    }
                }
                // Keep the replaced generation's token hash and end
                // for the worker-access check; only the hash is kept.
                if let Some(old) = &self.current {
                    if !old.id.is_empty() && !self.previous.contains_key(&old.id) {
                        let ended = old_end.unwrap_or(at);
                        self.previous.insert(
                            old.id.clone(),
                            PreviousGeneration {
                                token_hash: old.token_hash.clone(),
                                ended_at: Some(ended),
                            },
                        );
                    }
                }
                self.current = Some(Generation {
                    id: generation,
                    session,
                    backend,
                    cause,
                    dir,
                    harness,
                    model,
                    effort,
                    agent_session,
                    token_hash,
                    process_only,
                    process_only_setting,
                    process_only_fallback,
                    exited: None,
                    exited_at: None,
                    started_at: Some(at),
                    // Every launch types a brief or the message that woke it, so the
                    // agent is working until it says otherwise. Harnesses whose busy
                    // state comes from the screen, a transcript or an extension never
                    // send a `busy` signal; without this they looked idle mid-turn.
                    in_turn: true,
                    last_turn_at: Some(at),
                });
            }
            SupervisorEvent::Steer { id, text, start_id } => {
                if !self.steers.iter().any(|s| s.id == id) {
                    let mut s = Steer::new(id, text);
                    s.start_id = start_id;
                    s.sent_at = Some(at);
                    self.steers.push(s);
                }
            }
            SupervisorEvent::Withdrawn { id } => {
                self.steers
                    .retain(|s| s.id != id || s.delivered_to.is_some());
            }
            SupervisorEvent::Delivered {
                id,
                generation,
                mark,
            } => {
                // A message reaching the worker closes the wake gate,
                // as a report does: what it does next is a new stop
                // to wake about, not the one already told.
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    self.mid_round_woken = None;
                }
                if let Some(s) = self.steers.iter_mut().find(|s| s.id == id) {
                    // A delivery to a different generation than the last
                    // one is a hand-over: the new worker has not read or
                    // answered it, however the old one did, and only a
                    // message from the new generation after this delivery
                    // answers it. A repeat for the same generation is a
                    // duplicate record and changes nothing.
                    if s.delivered_to.as_deref() != Some(generation.as_str()) {
                        // A message typed into the running agent starts a turn.
                        if let Some(g) = self
                            .current
                            .as_mut()
                            .filter(|g| g.id == generation && g.exited.is_none())
                        {
                            g.in_turn = true;
                            g.last_turn_at = Some(at);
                        }
                        // The new generation may already have answered it
                        // (its report applied before this delivery): keep
                        // that answer. An answer from a previous
                        // generation is undone: the new worker has not
                        // read or answered it yet.
                        if s.answered_by.as_deref() != Some(generation.as_str()) {
                            s.read_at = None;
                            s.answered_at = None;
                            s.answered_by = None;
                        }
                        s.read_unanswered = false;
                        s.delivered_to = Some(generation);
                        s.delivered_at = Some(at);
                        s.delivered_seq = Some(seq);
                        s.delivered_mark = mark.clone();
                    }
                }
            }
            SupervisorEvent::Unhealthy { generation, reason } => {
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    let since = match &self.unhealthy {
                        Some(u) if u.generation == generation => u.since,
                        _ => at,
                    };
                    self.unhealthy = Some(Unhealthy {
                        generation,
                        reason,
                        since,
                    });
                }
            }
            SupervisorEvent::Healthy { generation } => {
                if self
                    .unhealthy
                    .as_ref()
                    .is_some_and(|u| u.generation == generation)
                {
                    self.unhealthy = None;
                }
            }
            SupervisorEvent::Exited {
                generation,
                code,
                screen,
            } => {
                if let Some(g) = self.current.as_mut().filter(|g| g.id == generation) {
                    g.exited = Some(code);
                    g.exited_at = Some(at);
                    g.in_turn = false;
                    let ran = g.started_at.and_then(|s| at.duration_since(s).ok());
                    if ran.is_some_and(|ran| ran >= STEADY_AFTER) {
                        self.host_losses = 0;
                    }
                }
                if let Some(screen) = screen {
                    if self.current.as_ref().is_some_and(|g| g.id == generation) {
                        self.last_exit_screen = Some(screen);
                    }
                }
            }
            SupervisorEvent::Parked {
                generation,
                stopped_mid,
                background_command,
                ..
            } => {
                // A generation already parked under the old rule
                // (not stopped_mid) must not re-open a read round
                // on upgrade. A told park with stopped_mid keeps
                // the round open: the message is still unanswered
                // and the merge hold must stand until a closing
                // report after the wake.
                if !stopped_mid && self.current.as_ref().is_some_and(|g| g.id == generation) {
                    for s in &mut self.steers {
                        s.read_unanswered = false;
                    }
                }
                if let Some(g) = self.current.as_mut().filter(|g| g.id == generation) {
                    g.in_turn = false;
                }
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    self.parked = Some(Parked {
                        generation,
                        since: at,
                        stopped_mid,
                        background_command,
                    });
                }
            }
            SupervisorEvent::MidRoundWoken { generation } => {
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    self.mid_round_woken = Some(generation);
                }
            }
            SupervisorEvent::RoundLimitTold { generation, .. } => {
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    self.round_limit_told = Some(generation);
                }
            }
            SupervisorEvent::ResumeCheck {
                generation,
                opened,
                start_id,
            } => {
                if self.current.as_ref().is_some_and(|g| g.id == generation) {
                    match self
                        .resume_pending
                        .as_mut()
                        .filter(|p| p.generation == generation)
                    {
                        Some(p) => {
                            p.last_at = at;
                            p.checks += 1;
                            p.opened |= opened;
                            if start_id.is_some() {
                                p.start_id = start_id;
                            }
                        }
                        None => {
                            self.resume_pending = Some(PendingResume {
                                generation,
                                first_at: at,
                                last_at: at,
                                checks: 1,
                                noted: false,
                                opened,
                                start_id,
                            });
                        }
                    }
                }
            }
            SupervisorEvent::ResumeCheckDropped { generation } => {
                if self
                    .resume_pending
                    .as_ref()
                    .is_some_and(|p| p.generation == generation)
                {
                    self.resume_pending = None;
                }
            }
            SupervisorEvent::ResumeUnknown { generation } => {
                if let Some(p) = self
                    .resume_pending
                    .as_mut()
                    .filter(|p| p.generation == generation)
                {
                    p.noted = true;
                }
            }
            SupervisorEvent::Released { outcome } => self.released = Some(outcome),
            SupervisorEvent::Stale { .. }
            | SupervisorEvent::Stalled { .. }
            | SupervisorEvent::Handled { .. } => {}
            SupervisorEvent::EndWatermark { generation, mark } => {
                self.end_watermarks.insert(generation, mark);
            }
            SupervisorEvent::EndWatermarkCleared { generation } => {
                self.end_watermarks.remove(&generation);
            }
            SupervisorEvent::OpencodeWoken { generation, .. } => {
                self.woken_generations.insert(generation);
            }
            SupervisorEvent::Warning {
                generation,
                reason,
                attempt,
                kind,
            } => {
                // A retry replaces the last retry warning (same prepare,
                // next try); other kinds accumulate, so a launch with
                // two warnings keeps both. A new warning for a kind that
                // only ever occurs once replaces its earlier one.
                let kind = if attempt.is_some() {
                    if let Some(n) = attempt {
                        self.prepare_retries = n;
                    }
                    WarningKind::Retry
                } else {
                    kind
                };
                if kind != WarningKind::Launch {
                    self.warnings
                        .retain(|w| !(w.generation == generation && w.kind == kind));
                }
                self.warnings.push(WorkerWarning {
                    generation,
                    reason,
                    kind,
                });
            }
            // Notifications for the coordinator's log: they change no
            // fleet state; the message or form itself is tracked by
            // its own event.
            SupervisorEvent::MessageHeldBack { .. } | SupervisorEvent::FormRefused { .. } => {}
        }
    }
}

#[derive(Default)]
struct Inner {
    applied: Seq,
    /// Worker messages handled through this position.
    handled: Seq,
    workers: BTreeMap<(ProjectId, TaskId), Worker>,
}

/// Every supervised task, rebuilt from the log. Cheap to clone.
#[derive(Clone)]
pub struct Fleet {
    inner: Arc<Mutex<Inner>>,
    manifests: Arc<ManifestRegistry>,
}

impl Fleet {
    /// An empty fleet; `manifests` supplies each task's hook mapping for
    /// the worker protocol.
    pub fn new(manifests: Arc<ManifestRegistry>) -> Self {
        Self {
            inner: Arc::default(),
            manifests,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, project: &ProjectId, task: &TaskId) -> Option<Worker> {
        self.lock()
            .workers
            .get(&(project.clone(), task.clone()))
            .cloned()
    }

    /// Test hook: shift a worker's turn signal and steer read
    /// times back by `ago`, so a quiet worker's idle is not
    /// capped at a just-now read (see
    /// `Supervisor::backdate_watch_activity`).
    #[doc(hidden)]
    pub fn backdate_read_times(
        &self,
        project: &ProjectId,
        task: &TaskId,
        ago: std::time::Duration,
    ) {
        let mut inner = self.lock();
        if let Some(w) = inner.workers.get_mut(&(project.clone(), task.clone())) {
            if let Some(g) = &mut w.current {
                if let Some(t) = g.last_turn_at {
                    g.last_turn_at = t.checked_sub(ago);
                }
            }
            for steer in &mut w.steers {
                if let Some(t) = steer.read_at {
                    steer.read_at = t.checked_sub(ago);
                }
                if let Some(t) = steer.delivered_at {
                    steer.delivered_at = t.checked_sub(ago);
                }
            }
        }
    }

    /// Every task, ordered by project then task.
    pub fn all(&self) -> Vec<Worker> {
        self.lock().workers.values().cloned().collect()
    }

    /// Worker messages up to here have been turned into transitions.
    pub fn handled_through(&self) -> Seq {
        self.lock().handled
    }

    /// The task by id alone. Task ids are unique across Projects in
    /// practice; if two collide, the one with a live generation wins.
    pub fn by_task(&self, task: &TaskId) -> Option<Worker> {
        let inner = self.lock();
        let mut found: Vec<&Worker> = inner.workers.values().filter(|w| &w.task == task).collect();
        found.sort_by_key(|w| w.current.as_ref().is_some_and(|g| g.exited.is_none()));
        found.last().map(|w| (*w).clone())
    }

    /// Whether any non-released worker has a live generation currently in a turn.
    pub fn any_in_turn(&self) -> bool {
        self.lock().workers.values().any(|w| {
            !w.is_released()
                && w.current
                    .as_ref()
                    .is_some_and(|g| g.exited.is_none() && g.in_turn)
        })
    }

    /// Most recent turn activity across workers' current generations, if any.
    pub fn last_turn_at(&self) -> Option<SystemTime> {
        self.lock()
            .workers
            .values()
            .filter_map(|w| w.current.as_ref().and_then(|g| g.last_turn_at))
            .max()
    }
}

#[async_trait]
impl ReadModel for Fleet {
    async fn applied_through(&self) -> Result<Seq> {
        Ok(self.lock().applied)
    }

    async fn apply(&self, event: &Event) -> Result<()> {
        let mut inner = self.lock();
        if event.seq <= inner.applied {
            return Ok(());
        }
        inner.applied = event.seq;
        if event.kind.as_str() == kinds::TASK {
            // The worker-access check needs only: does the task have a
            // pull request (so a `Completed` is a landing, not a local
            // `done`), and was it cancelled? No state machine here:
            // `Queued` is recorded before `Assigned` creates the
            // Worker, so a state folded from the log would start
            // wrong. A `done` with a pull request is recorded as
            // `InReview`, never `Completed`, so the set is exact.
            if let (Some(task), Ok(ev)) = (event.task.clone(), event.decode::<TaskEvent>()) {
                if let Some(w) = inner
                    .workers
                    .get_mut(&(event.project.clone(), task.clone()))
                {
                    let at = SystemTime::from(event.ts);
                    match ev {
                        TaskEvent::Started { .. } => {
                            w.landed_at = None;
                            w.cancelled = false;
                        }
                        TaskEvent::Cancelled => w.cancelled = true,
                        TaskEvent::Completed => {
                            if !w.pull_requests.is_empty() && w.landed_at.is_none() {
                                w.landed_at = Some(at);
                            }
                            w.cancelled = false;
                        }
                        TaskEvent::InReview {
                            pull_request: Some(url),
                        }
                        | TaskEvent::PullRequest { url } => {
                            if !w.removed_pull_requests.contains(&url) {
                                w.pull_requests.insert(url);
                            }
                        }
                        TaskEvent::PullRequestRemoved { url } => {
                            w.pull_requests.remove(&url);
                            w.removed_pull_requests.insert(url);
                        }
                        _ => {}
                    }
                }
            }
            return Ok(());
        }
        if is_worker_message(event) {
            // A worker reacting to its steering messages.
            if let Ok(env) = event.decode::<WorkerEnvelope>() {
                let at = SystemTime::from(event.ts);
                let key = (event.project.clone(), env.task.clone());
                if let Some(w) = inner.workers.get_mut(&key) {
                    // A message delivered to an earlier generation that
                    // this log never handed over (a log from before
                    // hand-overs): a report, a done or a question from
                    // the current generation answers it. Its brief and
                    // note were written with that message known, so the
                    // worker had its chance before reporting; without
                    // this, a worker that reported `done` would keep
                    // every old message unanswered for good. A turn
                    // signal alone does not answer it, and neither
                    // does naming a pull request: that only reads a
                    // steer the new generation was delivered to.
                    if matches!(
                        &env.message,
                        WorkerMessage::Report { .. }
                            | WorkerMessage::Done { .. }
                            | WorkerMessage::Ask { .. }
                    ) && w
                        .current
                        .as_ref()
                        .is_some_and(|g| g.id == env.generation && g.exited.is_none())
                    {
                        for s in &mut w.steers {
                            if s.delivered_to.as_deref() != Some(env.generation.as_str())
                                && s.delivered_to.is_some()
                                && s.answered_at.is_none()
                            {
                                s.read_at.get_or_insert(at);
                                s.answered_at = Some(at);
                                s.answered_by = Some(env.generation.clone());
                            }
                        }
                    }
                    for s in &mut w.steers {
                        s.acknowledge(
                            &env.generation,
                            event.seq,
                            at,
                            &env.message,
                            env.file.as_ref(),
                        );
                    }
                    if w.current
                        .as_ref()
                        .is_some_and(|g| g.id == env.generation && g.exited.is_none())
                    {
                        // A report after the coordinator was woken
                        // closes the wake gate: a second stop in this
                        // round is woken about again, not parked
                        // silently on the first wake.
                        if w.record_report(&env.generation, at, &env.message) {
                            w.mid_round_woken = None;
                        }
                        if Steer::is_closing_report(&env.message) {
                            // Only a report that comes after the
                            // delivery closes the round: a stale
                            // status-file line, polled late, was
                            // written before the message was typed
                            // and closes nothing. A report from a
                            // later generation still closes an
                            // earlier delivery: its status file is
                            // another one, so the mark does not
                            // apply.
                            for s in &mut w.steers {
                                if s.is_read_unanswered()
                                    && s.comes_after_delivery(event.seq, env.file.as_ref())
                                {
                                    s.read_unanswered = false;
                                }
                            }
                        }
                    }
                    if let Some(g) = w
                        .current
                        .as_mut()
                        .filter(|g| g.id == env.generation && g.exited.is_none())
                    {
                        match &env.message {
                            WorkerMessage::Signal { signal } if signal == "busy" => {
                                g.in_turn = true;
                                g.last_turn_at = Some(at);
                            }
                            WorkerMessage::Signal { signal } if signal == "turn_end" => {
                                g.in_turn = false;
                                g.last_turn_at = Some(at);
                            }
                            WorkerMessage::Done { .. } => {
                                g.in_turn = false;
                                g.last_turn_at = Some(at);
                            }
                            WorkerMessage::Report { state, .. } => {
                                if matches!(
                                    state.to_ascii_lowercase().as_str(),
                                    "blocked" | "failed"
                                ) {
                                    g.in_turn = false;
                                }
                                g.last_turn_at = Some(at);
                            }
                            _ => {}
                        }
                    }
                }
            }
            return Ok(());
        }
        if event.kind.prefix() != PREFIX {
            return Ok(());
        }
        // The log is the truth: an event this version cannot read is
        // skipped rather than stopping replay.
        let Ok(e) = event.decode::<SupervisorEvent>() else {
            tracing::warn!(seq = event.seq.0, kind = %event.kind.0, "unreadable supervisor event");
            return Ok(());
        };
        if let SupervisorEvent::Handled { through } = e {
            inner.handled = inner.handled.max(through);
            return Ok(());
        }
        let Some(task) = event.task.clone() else {
            return Ok(());
        };
        let key = (event.project.clone(), task.clone());
        match (inner.workers.get_mut(&key), e) {
            (Some(w), e) => {
                let at = SystemTime::from(event.ts);
                if matches!(e, SupervisorEvent::Worktree { .. }) {
                    w.worktree_at = Some(at);
                }
                w.apply(e, at, event.seq)
            }
            (None, SupervisorEvent::Assigned { assignment }) => {
                inner.workers.insert(
                    key,
                    Worker {
                        project: event.project.clone(),
                        task,
                        assignment,
                        worktree: None,
                        worktree_at: None,
                        current: None,
                        recoveries: 0,
                        host_losses: 0,
                        last_exit_screen: None,
                        steers: Vec::new(),
                        unhealthy: None,
                        parked: None,
                        resume_pending: None,
                        warnings: Vec::new(),
                        end_watermarks: Default::default(),
                        woken_generations: Default::default(),
                        prepare_retries: 0,
                        released: None,
                        last_report: None,
                        done_seen: false,
                        pull_requests: Default::default(),
                        removed_pull_requests: Default::default(),
                        cancelled: false,
                        landed_at: None,
                        previous: BTreeMap::new(),
                        mid_round_woken: None,
                        round_limit_told: None,
                    },
                );
            }
            // Anything before the assignment has no task to attach to.
            (None, _) => {}
        }
        Ok(())
    }

    async fn reset(&self) -> Result<()> {
        *self.lock() = Inner::default();
        Ok(())
    }
}

#[async_trait]
impl TaskDirectory for Fleet {
    async fn binding(&self, task: &TaskId) -> Result<Option<Binding>> {
        let Some(w) = self.by_task(task) else {
            return Ok(None);
        };
        let Some(g) = w.current.clone() else {
            return Ok(None);
        };
        let released = w.is_released();
        let hook_events = self
            .manifests
            .resolve(&g.harness)
            .and_then(|m| m.hooks.as_ref())
            .map(|h| h.events.clone())
            .unwrap_or_default();
        let ended_at = w.current_end();
        Ok(Some(Binding {
            project: w.project,
            generation: g.id,
            token_hash: g.token_hash,
            hook_events,
            ended_at,
            landed_at: w.landed_at,
            cancelled: w.cancelled,
            released,
            previous: w.previous.clone(),
        }))
    }
}

/// Whether `event` is one the supervisor turns into a task transition.
pub(crate) fn is_worker_message(event: &Event) -> bool {
    event.kind.as_str() == kinds::WORKER
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use quark_core::isolation::{IsolationMode, Policy};
    use quark_core::worker::Transport;
    use quark_core::{HostId, NewEvent};

    fn sys_ts(unix_secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(unix_secs)
    }

    fn supervisor_event(seq: u64, task: &str, at: SystemTime, ev: SupervisorEvent) -> Event {
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from(task)),
            ev.kind(),
            &ev,
        )
        .unwrap()
        .with_seq(Seq(seq));
        e.ts = at.into();
        e
    }

    fn worker_event(
        seq: u64,
        task: &str,
        generation: &str,
        at: SystemTime,
        message: WorkerMessage,
    ) -> Event {
        let env = WorkerEnvelope {
            task: TaskId::from(task),
            generation: generation.into(),
            via: Transport::Hook,
            message,
            file: None,
        };
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from(task)),
            kinds::WORKER,
            &env,
        )
        .unwrap()
        .with_seq(Seq(seq));
        e.ts = at.into();
        e
    }

    #[tokio::test]
    async fn end_watermark_and_woken_fold_into_the_worker() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, _launched] = assign_and_launch("t1", "g1", 1, sys_ts(100));
        fleet.apply(&assigned).await.unwrap();
        fleet
            .apply(&supervisor_event(
                3,
                "t1",
                sys_ts(200),
                SupervisorEvent::EndWatermark {
                    generation: "g1".into(),
                    mark: Some(quark_core::worker::StatusMark {
                        identity: "file-1".into(),
                        len: 42,
                        epoch: 0,
                    }),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                4,
                "t1",
                sys_ts(300),
                SupervisorEvent::OpencodeWoken {
                    generation: "g1".into(),
                    session: "ses_1".into(),
                    worktree: Some("/w/wt".into()),
                    since_ms: 300_000,
                },
            ))
            .await
            .unwrap();
        let worker = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(
            worker.end_watermarks.get("g1"),
            Some(&Some(quark_core::worker::StatusMark {
                identity: "file-1".into(),
                len: 42,
                epoch: 0,
            }))
        );
        assert!(worker.woken_generations.contains("g1"));
    }

    fn assign_and_launch(
        task: &str,
        generation: &str,
        seq_base: u64,
        at: SystemTime,
    ) -> [Event; 2] {
        [
            supervisor_event(
                seq_base,
                task,
                at,
                SupervisorEvent::Assigned {
                    assignment: Assignment {
                        title: task.into(),
                        brief: "do it".into(),
                        repo: PathBuf::from("/tmp/repo"),
                        branch: format!("quark/{task}"),
                        base: None,
                        harness: "codex".into(),
                        model: None,
                        effort: None,
                        isolation: IsolationMode::Native,
                        policy: Policy::default(),
                        env: BTreeMap::new(),
                        host: None,
                    },
                },
            ),
            supervisor_event(
                seq_base + 1,
                task,
                at,
                SupervisorEvent::Launched {
                    generation: generation.into(),
                    session: SessionId(format!("s-{task}-{generation}")),
                    backend: "tmux".into(),
                    cause: Cause::Spawn,
                    dir: PathBuf::from("/tmp/w"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            ),
        ]
    }

    fn task_event(seq: u64, task: &str, at: SystemTime, ev: TaskEvent) -> Event {
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from(task)),
            kinds::TASK,
            &ev,
        )
        .unwrap()
        .with_seq(Seq(seq));
        e.ts = at.into();
        e
    }

    // The real order: `Queued` is recorded before `Assigned`, so
    // the Worker only exists from `Assigned` on.
    #[tokio::test]
    async fn binding_landing_uses_the_pull_request_set_in_real_order() {
        let pr = "https://github.com/o/r/pull/1";
        // (a) Completed without a pull request is not landed.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t1", "g1", 2, sys_ts(100));
        fleet
            .apply(&task_event(
                1,
                "t1",
                sys_ts(90),
                TaskEvent::Queued { title: "t1".into() },
            ))
            .await
            .unwrap();
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&task_event(
                4,
                "t1",
                sys_ts(110),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(5, "t1", sys_ts(300), TaskEvent::Completed))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t1")).await.unwrap().unwrap();
        assert!(b.landed_at.is_none(), "local done must not land");
        assert!(!b.cancelled);

        // (b) InReview with a pull request, then Completed: landed.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t2", "g1", 2, sys_ts(100));
        fleet
            .apply(&task_event(
                1,
                "t2",
                sys_ts(90),
                TaskEvent::Queued { title: "t2".into() },
            ))
            .await
            .unwrap();
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&task_event(
                4,
                "t2",
                sys_ts(110),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(
                5,
                "t2",
                sys_ts(200),
                TaskEvent::InReview {
                    pull_request: Some(pr.into()),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(6, "t2", sys_ts(500), TaskEvent::Completed))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t2")).await.unwrap().unwrap();
        assert_eq!(b.landed_at, Some(sys_ts(500)));

        // (c) Started again after InReview, then Completed: still landed.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t3", "g1", 2, sys_ts(100));
        fleet
            .apply(&task_event(
                1,
                "t3",
                sys_ts(90),
                TaskEvent::Queued { title: "t3".into() },
            ))
            .await
            .unwrap();
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&task_event(
                4,
                "t3",
                sys_ts(110),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(
                5,
                "t3",
                sys_ts(200),
                TaskEvent::InReview {
                    pull_request: Some(pr.into()),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(
                6,
                "t3",
                sys_ts(300),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(7, "t3", sys_ts(500), TaskEvent::Completed))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t3")).await.unwrap().unwrap();
        assert_eq!(b.landed_at, Some(sys_ts(500)));

        // (d) The only pull request removed, then Completed: not landed.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t4", "g1", 2, sys_ts(100));
        fleet
            .apply(&task_event(
                1,
                "t4",
                sys_ts(90),
                TaskEvent::Queued { title: "t4".into() },
            ))
            .await
            .unwrap();
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&task_event(
                4,
                "t4",
                sys_ts(110),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(
                5,
                "t4",
                sys_ts(200),
                TaskEvent::PullRequest { url: pr.into() },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(
                6,
                "t4",
                sys_ts(300),
                TaskEvent::PullRequestRemoved { url: pr.into() },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(7, "t4", sys_ts(500), TaskEvent::Completed))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t4")).await.unwrap().unwrap();
        assert!(b.landed_at.is_none());

        // (e) Cancelled, then Started: not cancelled. A second launch
        // keeps the first generation in `previous`.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t5", "g1", 2, sys_ts(100));
        fleet
            .apply(&task_event(
                1,
                "t5",
                sys_ts(90),
                TaskEvent::Queued { title: "t5".into() },
            ))
            .await
            .unwrap();
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&task_event(
                4,
                "t5",
                sys_ts(110),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&task_event(5, "t5", sys_ts(200), TaskEvent::Cancelled))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t5")).await.unwrap().unwrap();
        assert!(b.cancelled);
        let [_, launched2] = assign_and_launch("t5", "g2", 10, sys_ts(300));
        fleet.apply(&launched2).await.unwrap();
        fleet
            .apply(&task_event(
                12,
                "t5",
                sys_ts(310),
                TaskEvent::Started {
                    generation: "g2".into(),
                },
            ))
            .await
            .unwrap();
        let b = fleet.binding(&TaskId::from("t5")).await.unwrap().unwrap();
        assert!(!b.cancelled);
        assert!(b.previous.contains_key("g1"));
        assert_eq!(b.previous["g1"].ended_at, Some(sys_ts(300)));
    }

    #[tokio::test]
    async fn a_parked_generation_ends_at_its_parking_not_the_next_launch() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t1", "g1", 1, sys_ts(100));
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        // Parked at 200, session exit never recorded.
        fleet
            .apply(&supervisor_event(
                3,
                "t1",
                sys_ts(200),
                SupervisorEvent::Parked {
                    generation: "g1".into(),
                    idle_secs: 0,
                    stopped_mid: false,
                    background_command: None,
                },
            ))
            .await
            .unwrap();
        let [_, launched2] = assign_and_launch("t1", "g2", 4, sys_ts(600));
        fleet.apply(&launched2).await.unwrap();
        let b = fleet.binding(&TaskId::from("t1")).await.unwrap().unwrap();
        assert_eq!(b.previous["g1"].ended_at, Some(sys_ts(200)));
    }

    #[tokio::test]
    async fn a_generation_parked_and_exited_ends_at_the_earlier() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let [assigned, launched] = assign_and_launch("t1", "g1", 1, sys_ts(100));
        fleet.apply(&assigned).await.unwrap();
        fleet.apply(&launched).await.unwrap();
        fleet
            .apply(&supervisor_event(
                3,
                "t1",
                sys_ts(200),
                SupervisorEvent::Parked {
                    generation: "g1".into(),
                    idle_secs: 0,
                    stopped_mid: false,
                    background_command: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                4,
                "t1",
                sys_ts(203),
                SupervisorEvent::Exited {
                    generation: "g1".into(),
                    code: Some(0),
                    screen: None,
                },
            ))
            .await
            .unwrap();
        let [_, launched2] = assign_and_launch("t1", "g2", 5, sys_ts(600));
        fleet.apply(&launched2).await.unwrap();
        let b = fleet.binding(&TaskId::from("t1")).await.unwrap().unwrap();
        assert_eq!(b.previous["g1"].ended_at, Some(sys_ts(200)));
    }

    #[tokio::test]
    async fn warnings_keep_both_from_one_launch_and_clear_on_the_next() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let warn = |seq: u64, reason: &str, kind: WarningKind, attempt: Option<u32>| {
            supervisor_event(
                seq,
                "t1",
                sys_ts(110),
                SupervisorEvent::Warning {
                    generation: "g1".into(),
                    reason: reason.into(),
                    attempt,
                    kind,
                },
            )
        };
        let current = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .warnings()
                .into_iter()
                .map(|w| (w.kind, w.reason.clone()))
                .collect::<Vec<_>>()
        };
        fleet
            .apply(&warn(3, "both set", WarningKind::OpenCodeConfig, None))
            .await
            .unwrap();
        fleet
            .apply(&warn(4, "may pause", WarningKind::Launch, None))
            .await
            .unwrap();
        let w = current(&fleet);
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(w[0].0, WarningKind::OpenCodeConfig);
        assert_eq!(w[1].0, WarningKind::Launch);
        // A retry replaces the previous retry, not the launch warnings.
        fleet
            .apply(&warn(5, "trying again", WarningKind::Retry, Some(1)))
            .await
            .unwrap();
        fleet
            .apply(&warn(6, "trying again", WarningKind::Retry, Some(2)))
            .await
            .unwrap();
        let w = current(&fleet);
        assert_eq!(w.len(), 3, "{w:?}");
        assert_eq!(w.last().unwrap().1, "trying again");
        // The next launch starts clean.
        for ev in assign_and_launch("t1", "g2", 7, sys_ts(120))
            .into_iter()
            .skip(1)
        {
            fleet.apply(&ev).await.unwrap();
        }
        assert!(current(&fleet).is_empty());
    }

    #[tokio::test]
    async fn turn_tracking_tracks_signals_reports_and_exits() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        assert!(!fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), None);

        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        // A launch types the brief: the worker is in a turn until it says otherwise,
        // even when its harness never sends `busy` (screen- or transcript-read busy state).
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(100)));

        // Stale generation signal is ignored.
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g0",
                sys_ts(110),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(100)));

        // Busy starts a turn and updates last_turn_at.
        fleet
            .apply(&worker_event(
                4,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(120)));

        // Working report updates last_turn_at without ending the turn.
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(125),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "still going".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(125)));

        // turn_end clears in_turn and updates last_turn_at.
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(130)));

        // Busy again, then Exited clears in_turn.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        fleet
            .apply(&supervisor_event(
                8,
                "t1",
                sys_ts(145),
                SupervisorEvent::Exited {
                    generation: "g1".into(),
                    code: Some(0),
                    screen: None,
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(140)));
    }

    #[tokio::test]
    async fn a_recovery_keeps_the_last_exit_screen_for_the_next_comparison() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let launched = |seq: u64, generation: &str, cause: Cause, at: SystemTime| {
            supervisor_event(
                seq,
                "t1",
                at,
                SupervisorEvent::Launched {
                    generation: generation.into(),
                    session: SessionId(format!("s-t1-{generation}")),
                    backend: "tmux".into(),
                    cause,
                    dir: PathBuf::from("/tmp/w"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            )
        };
        let exited = |seq: u64, generation: &str, screen: &str, at: SystemTime| {
            supervisor_event(
                seq,
                "t1",
                at,
                SupervisorEvent::Exited {
                    generation: generation.into(),
                    code: Some(3),
                    screen: Some(screen.into()),
                },
            )
        };
        let worker = || {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };

        fleet
            .apply(&exited(3, "g1", "trust dialog", sys_ts(110)))
            .await
            .unwrap();
        assert_eq!(worker().last_exit_screen.as_deref(), Some("trust dialog"));

        // A recovery launch must not clear it: g2's exit is compared
        // with g1's screen.
        fleet
            .apply(&launched(4, "g2", Cause::Recover, sys_ts(120)))
            .await
            .unwrap();
        assert_eq!(worker().last_exit_screen.as_deref(), Some("trust dialog"));
        assert_eq!(worker().recoveries, 1);

        fleet
            .apply(&exited(5, "g2", "trust dialog", sys_ts(130)))
            .await
            .unwrap();
        assert_eq!(worker().last_exit_screen.as_deref(), Some("trust dialog"));

        // A launch a person asked for starts the comparison over.
        fleet
            .apply(&launched(6, "g3", Cause::Relaunch, sys_ts(140)))
            .await
            .unwrap();
        assert_eq!(worker().last_exit_screen, None);
        assert_eq!(worker().recoveries, 0);
    }

    #[tokio::test]
    async fn a_long_run_starts_the_count_of_host_losses_over_when_it_ends() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let key = (ProjectId::from("p"), TaskId::from("t1"));
        fleet.lock().workers.get_mut(&key).unwrap().host_losses = 10;
        let steady = STEADY_AFTER.as_secs();
        for (seq, ran, left) in [(3, steady - 1, 10), (4, steady, 0)] {
            fleet
                .apply(&supervisor_event(
                    seq,
                    "t1",
                    sys_ts(100 + ran),
                    SupervisorEvent::Exited {
                        generation: "g1".into(),
                        code: None,
                        screen: None,
                    },
                ))
                .await
                .unwrap();
            assert_eq!(fleet.get(&key.0, &key.1).unwrap().host_losses, left);
        }
    }

    #[tokio::test]
    async fn a_delivered_message_starts_a_turn_and_parking_ends_it() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
        for (seq, e) in [
            (
                4,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "one more thing".into(),
                    start_id: None,
                },
            ),
            (
                5,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(120), e))
                .await
                .unwrap();
        }
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(120)));
        fleet
            .apply(&supervisor_event(
                6,
                "t1",
                sys_ts(130),
                SupervisorEvent::Parked {
                    generation: "g1".into(),
                    idle_secs: 600,
                    stopped_mid: false,
                    background_command: None,
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
    }

    #[tokio::test]
    async fn a_steer_the_worker_started_a_turn_on_is_working_not_unanswered() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let events = {
            let mut evs = assign_and_launch("t1", "g1", 1, sys_ts(100)).to_vec();
            evs.push(worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: Some("https://github.com/o/r/pull/7".into()),
                    more_pull_requests: Vec::new(),
                },
            ));
            evs.push(supervisor_event(
                4,
                "t1",
                sys_ts(120),
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "one more thing".into(),
                    start_id: None,
                },
            ));
            evs.push(supervisor_event(
                5,
                "t1",
                sys_ts(120),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ));
            // Delivered but no busy yet: not working on it.
            evs
        };
        for ev in &events {
            fleet.apply(ev).await.unwrap();
        }
        let worker = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        assert!(worker(&fleet).unanswered().is_some());
        assert_eq!(worker(&fleet).working_steer(), None);

        let busy = worker_event(
            6,
            "t1",
            "g1",
            sys_ts(121),
            WorkerMessage::Signal {
                signal: "busy".into(),
            },
        );
        fleet.apply(&busy).await.unwrap();
        // Started a turn: working on the steer, still unanswered (no
        // report yet), so a merge hold on it must stand.
        let w = worker(&fleet);
        let steer = w.working_steer().unwrap();
        assert_eq!(steer.id, "s1");
        assert_eq!(steer.read_at, Some(sys_ts(121)));
        assert_eq!(steer.answered_at, None);
        assert_eq!(
            worker(&fleet).unanswered().map(|s| s.id.as_str()),
            Some("s1")
        );

        // A restart replays the same events and reaches the same state.
        let replayed = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in events.iter().chain(std::iter::once(&busy)) {
            replayed.apply(ev).await.unwrap();
        }
        let w = replayed
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        let steer = w.working_steer().unwrap();
        assert_eq!(
            (steer.id.as_str(), steer.read_at),
            ("s1", Some(sys_ts(121)))
        );

        // The next report answers it and ends the turn.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert_eq!(worker(&fleet).working_steer(), None);
        assert_eq!(worker(&fleet).unanswered(), None);
    }

    #[tokio::test]
    async fn naming_a_pull_request_reads_a_steer_but_does_not_answer_it() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        let events = {
            let mut evs = assign_and_launch("t1", "g1", 1, sys_ts(100)).to_vec();
            evs.push(worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: Some("https://github.com/o/r/pull/7".into()),
                    more_pull_requests: Vec::new(),
                },
            ));
            evs.push(supervisor_event(
                4,
                "t1",
                sys_ts(120),
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "one more thing".into(),
                    start_id: None,
                },
            ));
            evs.push(supervisor_event(
                5,
                "t1",
                sys_ts(120),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ));
            evs
        };
        for ev in &events {
            fleet.apply(ev).await.unwrap();
        }
        // No `busy` signal (harnesses with pane/transcript turn
        // signals send none): naming the pull request is the
        // reaction, so the steer is read, not answered.
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(121),
                WorkerMessage::PullRequest {
                    pull_requests: vec!["https://github.com/o/r/pull/7".into()],
                    note: "https://github.com/o/r/pull/7".into(),
                },
            ))
            .await
            .unwrap();
        let worker = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        let w = worker(&fleet);
        let steer = w.steers.iter().find(|s| s.id == "s1").unwrap();
        assert_eq!(steer.read_at, Some(sys_ts(121)));
        assert_eq!(steer.answered_at, None);
        assert_eq!(steer.status(), SteerStatus::Read);
        // Still in turn and read: working on the steer, so the
        // merge hold on the unanswered steer stands.
        assert!(w.working_steer().is_some());
        assert!(w.unanswered().is_some());
        // The turn ending answers it and ends the working state.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        let w = worker(&fleet);
        let steer = w.steers.iter().find(|s| s.id == "s1").unwrap();
        assert_eq!(steer.answered_at, Some(sys_ts(130)));
        assert_eq!(steer.status(), SteerStatus::Answered);
        assert_eq!(w.working_steer(), None);
        assert_eq!(w.unanswered(), None);
    }

    #[tokio::test]
    async fn round_open_covers_working_after_done_and_unanswered_delivered_even_after_exit() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let w = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        assert!(!w(&fleet).round_open());
        // Done, then working: open, in a turn or not.
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!w(&fleet).round_open());
        fleet
            .apply(&worker_event(
                4,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "back at it".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        assert!(w(&fleet).round_open());
        // The generation ends: still open, so a lost worker in
        // review is recovered, not parked.
        fleet
            .apply(&supervisor_event(
                5,
                "t1",
                sys_ts(130),
                SupervisorEvent::Exited {
                    generation: "g1".into(),
                    code: None,
                    screen: None,
                },
            ))
            .await
            .unwrap();
        assert!(w(&fleet).round_open());
        // A fleet-check nudge alone does not open a round.
        let fleet2 = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet2.apply(&ev).await.unwrap();
        }
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "n1".into(),
                    text: format!("{FLEET_CHECK_NUDGE_PREFIX} quiet"),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "n1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet2
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        assert!(!fleet2
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .round_open());
    }

    #[tokio::test]
    async fn round_open_survives_a_resume_of_a_read_unanswered_steer() {
        // A steer read (`busy`) but not answered, then the
        // generation ends and a recovery resumes its
        // conversation: `handed_over` does not send the steer
        // again, but the round stays open.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        for (seq, e) in [
            (
                4,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix it".into(),
                    start_id: None,
                },
            ),
            (
                5,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(120), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.round_open());
        // A recovery resumes the same conversation (no new
        // delivery for the already-read steer).
        fleet
            .apply(&supervisor_event(
                7,
                "t1",
                sys_ts(140),
                SupervisorEvent::Launched {
                    generation: "g2".into(),
                    session: SessionId("s2".into()),
                    backend: "tmux".into(),
                    cause: Cause::Recover,
                    dir: PathBuf::from("/tmp/w2"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(w.current.as_ref().unwrap().id, "g2");
        assert!(w.round_open(), "read steer from g1 keeps the round open");
        // Reporting done answers it and closes the round.
        fleet
            .apply(&worker_event(
                8,
                "t1",
                "g2",
                sys_ts(150),
                WorkerMessage::Done {
                    summary: "done with it".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(!w.round_open());
    }

    #[tokio::test]
    async fn read_message_keeps_round_open_after_turn_end_until_closing_report() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let get = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        for (seq, e) in [
            (
                4,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix it".into(),
                    start_id: None,
                },
            ),
            (
                5,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(120), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(
            get(&fleet).round_open(),
            "turn end alone does not close a read round"
        );
        assert!(get(&fleet).stopped_read());
        // A second message read also keeps it open; a done closes both.
        for (seq, e) in [
            (
                8,
                SupervisorEvent::Steer {
                    id: "s2".into(),
                    text: "again".into(),
                    start_id: None,
                },
            ),
            (
                9,
                SupervisorEvent::Delivered {
                    id: "s2".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(150), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                10,
                "t1",
                "g1",
                sys_ts(160),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(!get(&fleet).read_round_nudged());
        fleet
            .apply(&worker_event(
                11,
                "t1",
                "g1",
                sys_ts(170),
                WorkerMessage::Done {
                    summary: "done again".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!get(&fleet).round_open(), "done closes the read round");
        // A question also closes a read round.
        for (seq, e) in [
            (
                12,
                SupervisorEvent::Steer {
                    id: "s3".into(),
                    text: "q".into(),
                    start_id: None,
                },
            ),
            (
                13,
                SupervisorEvent::Delivered {
                    id: "s3".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(180), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                14,
                "t1",
                "g1",
                sys_ts(190),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).round_open());
        fleet
            .apply(&worker_event(
                15,
                "t1",
                "g1",
                sys_ts(200),
                WorkerMessage::Ask {
                    key: "k".into(),
                    question: "which?".into(),
                },
            ))
            .await
            .unwrap();
        assert!(!get(&fleet).round_open());
        // A fleet-check nudge never opens a round.
        for (seq, e) in [
            (
                16,
                SupervisorEvent::Steer {
                    id: "n1".into(),
                    text: format!("{FLEET_CHECK_NUDGE_PREFIX} quiet"),
                    start_id: None,
                },
            ),
            (
                17,
                SupervisorEvent::Delivered {
                    id: "n1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(210), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                18,
                "t1",
                "g1",
                sys_ts(220),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(!get(&fleet).round_open());
    }

    #[tokio::test]
    async fn turn_end_and_working_report_without_busy_still_open_a_read_round() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let get = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix".into(),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        // No busy: the end of the turn alone still read it.
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).round_open());
        assert!(get(&fleet).stopped_read());
        // A working report also reads, without closing.
        for (seq, e) in [
            (
                6,
                SupervisorEvent::Steer {
                    id: "s2".into(),
                    text: "again".into(),
                    start_id: None,
                },
            ),
            (
                7,
                SupervisorEvent::Delivered {
                    id: "s2".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(130), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                8,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "on it".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).round_open());
    }

    #[tokio::test]
    async fn a_stale_done_line_does_not_close_a_read_round_but_a_fresh_one_does() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let get = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        let mark = quark_core::worker::StatusMark {
            identity: "file-1".into(),
            len: 10,
            epoch: 0,
        };
        fleet
            .apply(&supervisor_event(
                3,
                "t1",
                sys_ts(110),
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix it".into(),
                    start_id: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                4,
                "t1",
                sys_ts(115),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: Some(mark.clone()),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).round_open());
        // A `done` line at or below the delivery mark, polled
        // after the turn ended: written before the message was
        // typed, so it closes nothing.
        let stale = |seq: u64, len: u64| {
            let env = WorkerEnvelope {
                task: TaskId::from("t1"),
                generation: "g1".into(),
                via: Transport::File,
                message: WorkerMessage::Done {
                    summary: "old done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
                file: Some(quark_core::worker::StatusMark {
                    identity: "file-1".into(),
                    len,
                    epoch: 0,
                }),
            };
            let mut e = NewEvent::typed(
                HostId::from("h"),
                ProjectId::from("p"),
                Some(TaskId::from("t1")),
                kinds::WORKER,
                &env,
            )
            .unwrap()
            .with_seq(Seq(seq));
            e.ts = sys_ts(140).into();
            e
        };
        fleet.apply(&stale(7, 10)).await.unwrap();
        assert!(
            get(&fleet).round_open(),
            "a stale done line must not close the round"
        );
        // A line past the mark does.
        fleet.apply(&stale(8, 11)).await.unwrap();
        assert!(!get(&fleet).round_open(), "a fresh done closes the round");
    }

    #[tokio::test]
    async fn a_done_from_a_later_generation_closes_an_earlier_read_round() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let get = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix it".into(),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: Some(quark_core::worker::StatusMark {
                        identity: "file-1".into(),
                        len: 10,
                        epoch: 0,
                    }),
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).round_open());
        // A new generation resumes; its status file is another
        // one, so the mark does not apply.
        fleet
            .apply(&supervisor_event(
                7,
                "t1",
                sys_ts(140),
                SupervisorEvent::Launched {
                    generation: "g2".into(),
                    session: SessionId("s-g2".into()),
                    backend: "tmux".into(),
                    cause: Cause::Recover,
                    dir: PathBuf::from("/tmp/w2"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            ))
            .await
            .unwrap();
        let env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g2".into(),
            via: Transport::File,
            message: WorkerMessage::Done {
                summary: "done from g2".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: Some(quark_core::worker::StatusMark {
                identity: "file-2".into(),
                len: 1,
                epoch: 0,
            }),
        };
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t1")),
            kinds::WORKER,
            &env,
        )
        .unwrap()
        .with_seq(Seq(8));
        e.ts = sys_ts(150).into();
        fleet.apply(&e).await.unwrap();
        assert!(
            !get(&fleet).round_open(),
            "a later generation's done closes it"
        );
    }

    #[tokio::test]
    async fn parked_stopped_mid_keeps_the_round_open_until_a_closing_report() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix".into(),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                7,
                "t1",
                sys_ts(140),
                SupervisorEvent::Parked {
                    generation: "g1".into(),
                    idle_secs: 600,
                    stopped_mid: true,
                    background_command: None,
                },
            ))
            .await
            .unwrap();
        assert!(
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .round_open(),
            "a told stopped_mid park must not close the round"
        );
        fleet
            .apply(&worker_event(
                8,
                "t1",
                "g1",
                sys_ts(150),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .round_open());
    }

    #[tokio::test]
    async fn a_read_unanswered_message_is_handed_to_a_fresh_session_not_a_resume() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let get = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix it".into(),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        let w = get(&fleet);
        assert!(w.round_open());
        assert_eq!(
            w.handed_over(false)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["s1"],
            "a fresh session gets the unclosed request again"
        );
        assert!(
            w.handed_over(true).is_empty(),
            "a resumed session already holds it"
        );
        // A closing report ends it for both.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(get(&fleet).handed_over(false).is_empty());
    }

    #[tokio::test]
    async fn parked_generation_does_not_reopen_a_read_round_on_upgrade() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for (seq, e) in [
            (
                3,
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "fix".into(),
                    start_id: None,
                },
            ),
            (
                4,
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet
                .apply(&supervisor_event(seq, "t1", sys_ts(110), e))
                .await
                .unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .round_open());
        fleet
            .apply(&supervisor_event(
                7,
                "t1",
                sys_ts(140),
                SupervisorEvent::Parked {
                    generation: "g1".into(),
                    idle_secs: 600,
                    stopped_mid: false,
                    background_command: None,
                },
            ))
            .await
            .unwrap();
        assert!(!fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .round_open());
    }

    #[tokio::test]
    async fn stopped_mid_needs_a_done_before_a_working_and_a_ended_turn() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let report = |seq: u64, at: u64, state: &str| {
            worker_event(
                seq,
                "t1",
                "g1",
                sys_ts(at),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: state.into(),
                    note: format!("{state} note"),
                    key: None,
                },
            )
        };
        // A working report with no done before it is not stopped mid.
        fleet.apply(&report(3, 110, "working")).await.unwrap();
        assert!(!fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .stopped_mid());
        // Done, then a new turn starts and reports working: not
        // stopped yet, the turn is still running.
        fleet
            .apply(&worker_event(
                4,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(125),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet.apply(&report(6, 130, "working")).await.unwrap();
        assert!(
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .current
                .unwrap()
                .in_turn
        );
        // Turn ends: stopped in the middle of the new round.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.stopped_mid());
        assert_eq!(w.last_report().unwrap().note, "working note");
        // A fresh done ends it.
        fleet
            .apply(&worker_event(
                8,
                "t1",
                "g1",
                sys_ts(150),
                WorkerMessage::Done {
                    summary: "done again".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .stopped_mid());
    }

    #[tokio::test]
    async fn review_quiet_names_only_workers_with_an_open_round() {
        use quark_systems::TaskState;
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let w = |fleet: &Fleet| {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .clone()
        };
        // Waiting after done, nothing to do: not quiet.
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!w(&fleet).review_quiet(TaskState::InReview));
        assert!(!w(&fleet).review_quiet(TaskState::NeedsDecision));
        // A working report after the done, then the turn ends:
        // stopped in the middle of a new round, quiet in both.
        fleet
            .apply(&worker_event(
                4,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "fixing".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(130),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(w(&fleet).review_quiet(TaskState::InReview));
        assert!(w(&fleet).review_quiet(TaskState::NeedsDecision));
        assert!(!w(&fleet).review_quiet(TaskState::Running));
        // A closing done ends the round again.
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g1",
                sys_ts(140),
                WorkerMessage::Done {
                    summary: "done again".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(!w(&fleet).review_quiet(TaskState::InReview));
    }

    #[tokio::test]
    async fn a_round_survives_a_wake_and_stopped_mid_again_without_a_done_there() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let w1 = worker_event(
            3,
            "t1",
            "g1",
            sys_ts(110),
            WorkerMessage::Done {
                summary: "done".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
        );
        fleet.apply(&w1).await.unwrap();
        // Parked, then woken by a review message: new generation, no
        // done in it. A working report there is still a round after
        // the earlier done.
        fleet
            .apply(&supervisor_event(
                4,
                "t1",
                sys_ts(120),
                SupervisorEvent::Launched {
                    generation: "g2".into(),
                    session: SessionId("s-t1-g2".into()),
                    backend: "tmux".into(),
                    cause: Cause::Wake,
                    dir: PathBuf::from("/tmp/w"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g2",
                sys_ts(130),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "fixing".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g2",
                sys_ts(140),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.stopped_mid(), "round kept over the wake: {w:?}");
        assert!(w.last_report().is_some_and(|r| r.generation == "g2"));
        // A relaunch goes on with the same task, worktree and pull
        // request, so the round survives it too: the merge hold and
        // the stopped-mid gate are still in place, and the new
        // generation's turn ending leaves it stopped mid-round.
        fleet
            .apply(&supervisor_event(
                7,
                "t1",
                sys_ts(150),
                SupervisorEvent::Launched {
                    generation: "g3".into(),
                    session: SessionId("s-t1-g3".into()),
                    backend: "tmux".into(),
                    cause: Cause::Relaunch,
                    dir: PathBuf::from("/tmp/w"),
                    harness: "codex".into(),
                    model: None,
                    effort: None,
                    agent_session: None,
                    token_hash: None,
                    start_id: None,
                    process_only: None,
                    process_only_setting: None,
                    process_only_fallback: None,
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(
            w.last_report()
                .is_some_and(|r| r.state == "working" && r.done_before),
            "relaunch kept the round: {w:?}"
        );
        fleet
            .apply(&worker_event(
                8,
                "t1",
                "g3",
                sys_ts(160),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap()
            .stopped_mid());
    }

    #[tokio::test]
    async fn only_a_progress_report_starts_a_new_round_after_done() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&worker_event(
                3,
                "t1",
                "g1",
                sys_ts(110),
                WorkerMessage::Done {
                    summary: "done".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        let non_rounds = [
            WorkerMessage::PullRequest {
                pull_requests: vec!["https://github.com/o/r/pull/9".into()],
                note: "https://github.com/o/r/pull/9".into(),
            },
            WorkerMessage::Learned {
                fact: "tests need one thread".into(),
            },
            WorkerMessage::Artifact {
                path: "plan.md".into(),
                title: Some("Plan".into()),
                slug: None,
                kind: None,
            },
            WorkerMessage::Ask {
                key: "default".into(),
                question: "which one?".into(),
            },
        ];
        let mut seq = 4u64;
        for m in non_rounds {
            fleet
                .apply(&worker_event(seq, "t1", "g1", sys_ts(110 + seq), m))
                .await
                .unwrap();
            seq += 1;
            let w = fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap();
            assert!(
                !w.last_report()
                    .is_some_and(|r| r.state == "working" && r.done_before),
                "a non-progress message must not start a round: {w:?}"
            );
            assert!(!w.stopped_mid());
        }
        // A real progress report still is a round.
        fleet
            .apply(&worker_event(
                seq,
                "t1",
                "g1",
                sys_ts(200),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "fixing".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w
            .last_report()
            .is_some_and(|r| r.state == "working" && r.done_before));
    }

    #[tokio::test]
    async fn a_report_or_a_delivery_closes_the_mid_round_wake_gate() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&supervisor_event(
                3,
                "t1",
                sys_ts(110),
                SupervisorEvent::MidRoundWoken {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        assert_eq!(
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .mid_round_woken
                .as_deref(),
            Some("g1")
        );
        fleet
            .apply(&worker_event(
                4,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "again".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        assert_eq!(
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .mid_round_woken,
            None,
            "a report closes the gate"
        );
        fleet
            .apply(&supervisor_event(
                5,
                "t1",
                sys_ts(130),
                SupervisorEvent::MidRoundWoken {
                    generation: "g1".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                6,
                "t1",
                sys_ts(140),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ))
            .await
            .unwrap();
        assert_eq!(
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
                .mid_round_woken,
            None,
            "a delivery closes the gate"
        );
    }

    #[tokio::test]
    async fn an_older_unanswered_steer_keeps_the_round_open_when_the_newer_is_answered() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        // Two steers delivered to the same generation. The older
        // one's delivery mark covers the report below, the newer
        // one's does not, so the report answers only the newer.
        let mark = |len: u64| quark_core::worker::StatusMark {
            identity: "file-1".into(),
            len,
            epoch: 0,
        };
        for ev in [
            supervisor_event(
                3,
                "t1",
                sys_ts(110),
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "older".into(),
                    start_id: None,
                },
            ),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: Some(mark(10)),
                },
            ),
            supervisor_event(
                5,
                "t1",
                sys_ts(111),
                SupervisorEvent::Steer {
                    id: "s2".into(),
                    text: "newer".into(),
                    start_id: None,
                },
            ),
            supervisor_event(
                6,
                "t1",
                sys_ts(111),
                SupervisorEvent::Delivered {
                    id: "s2".into(),
                    generation: "g1".into(),
                    mark: Some(mark(5)),
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        let env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g1".into(),
            via: Transport::File,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "on it".into(),
                key: None,
            },
            file: Some(mark(7)),
        };
        let mut e = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t1")),
            kinds::WORKER,
            &env,
        )
        .unwrap()
        .with_seq(Seq(7));
        e.ts = sys_ts(112).into();
        fleet.apply(&e).await.unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        // The newest delivered steer is answered, so `unanswered()`
        // alone would call the round over; the older steer is open.
        assert_eq!(w.unanswered(), None);
        assert!(w.has_unanswered());
        assert_eq!(
            w.steers.iter().find(|s| s.id == "s1").unwrap().answered_at,
            None
        );
        assert!(w
            .steers
            .iter()
            .find(|s| s.id == "s2")
            .unwrap()
            .answered_at
            .is_some());
    }

    #[tokio::test]
    async fn a_stale_status_file_line_after_busy_leaves_the_steer_unanswered_not_working() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let mark = quark_core::worker::StatusMark {
            identity: "file-1".into(),
            len: 10,
            epoch: 0,
        };
        for ev in [
            supervisor_event(
                3,
                "t1",
                sys_ts(110),
                SupervisorEvent::Steer {
                    id: "s1".into(),
                    text: "one more thing".into(),
                    start_id: None,
                },
            ),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: Some(mark.clone()),
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(111),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        let worker = || {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        assert!(worker().working_steer().is_some());
        // A status-file line at or below the delivery mark was written
        // before the steer: it ends the turn but never answers it, so
        // the steer is unanswered and no longer working, not neither.
        let stale_env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g1".into(),
            via: Transport::File,
            message: WorkerMessage::Done {
                summary: "already there".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: Some(mark),
        };
        let mut stale = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t1")),
            kinds::WORKER,
            &stale_env,
        )
        .unwrap()
        .with_seq(Seq(6));
        stale.ts = sys_ts(112).into();
        fleet.apply(&stale).await.unwrap();
        let w = worker();
        assert_eq!(w.working_steer(), None);
        let steer = w.unanswered().unwrap();
        assert_eq!(steer.id, "s1");
        assert!(steer.read_at.is_some());
        assert_eq!(steer.answered_at, None);
    }

    #[tokio::test]
    async fn turn_tracking_handles_done_blocked_and_released_workers() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in assign_and_launch("t2", "g1", 3, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }

        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(200),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t2",
                "g1",
                sys_ts(210),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(210)));

        // Done ends t1's turn, but t2 is still in a turn.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g1",
                sys_ts(220),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(220)));

        // Blocked report ends t2's turn.
        fleet
            .apply(&worker_event(
                8,
                "t2",
                "g1",
                sys_ts(230),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "blocked".into(),
                    note: "need input".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
        assert_eq!(fleet.last_turn_at(), Some(sys_ts(230)));

        // A released worker is ignored by any_in_turn.
        fleet
            .apply(&worker_event(
                9,
                "t1",
                "g1",
                sys_ts(240),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        assert!(fleet.any_in_turn());
        fleet
            .apply(&supervisor_event(
                10,
                "t1",
                sys_ts(245),
                SupervisorEvent::Released {
                    outcome: ReturnOutcome::Returned,
                },
            ))
            .await
            .unwrap();
        assert!(!fleet.any_in_turn());
    }

    fn launched(seq: u64, generation: &str, cause: Cause, at: SystemTime) -> Event {
        supervisor_event(
            seq,
            "t1",
            at,
            SupervisorEvent::Launched {
                generation: generation.into(),
                session: SessionId(format!("s-t1-{generation}")),
                backend: "tmux".into(),
                cause,
                dir: PathBuf::from("/tmp/w"),
                harness: "codex".into(),
                model: None,
                effort: None,
                agent_session: None,
                token_hash: None,
                start_id: None,
                process_only: None,
                process_only_setting: None,
                process_only_fallback: None,
            },
        )
    }

    fn steer_delivered(seq: u64, id: &str, at: SystemTime) -> Event {
        supervisor_event(
            seq,
            "t1",
            at,
            SupervisorEvent::Steer {
                id: id.into(),
                text: format!("do {id}"),
                start_id: None,
            },
        )
    }

    #[tokio::test]
    async fn a_message_hand_over_delivers_it_to_the_new_generation_once() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
            // g1 started a turn on s1, so a resumed session already has it.
            worker_event(
                5,
                "t1",
                "g1",
                sys_ts(111),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ),
            // s2 arrives after that turn started, so it was never read.
            steer_delivered(6, "s2", sys_ts(112)),
            supervisor_event(
                7,
                "t1",
                sys_ts(112),
                SupervisorEvent::Delivered {
                    id: "s2".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        let worker = || {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        // A new session gets both, in order; a resume gets only s2.
        assert_eq!(
            worker()
                .handed_over(false)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["s1", "s2"]
        );
        assert_eq!(
            worker()
                .handed_over(true)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["s2"]
        );
        // The new generation is launched and the hand-over recorded.
        fleet
            .apply(&launched(8, "g2", Cause::Relaunch, sys_ts(120)))
            .await
            .unwrap();
        for (seq, id) in [(9, "s1"), (10, "s2")] {
            fleet
                .apply(&supervisor_event(
                    seq,
                    "t1",
                    sys_ts(121),
                    SupervisorEvent::Delivered {
                        id: id.into(),
                        generation: "g2".into(),
                        mark: None,
                    },
                ))
                .await
                .unwrap();
        }
        // A repeat delivery to the same generation changes nothing, and
        // the read mark from g1 is gone: g2 has not read it yet.
        fleet
            .apply(&supervisor_event(
                11,
                "t1",
                sys_ts(121),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g2".into(),
                    mark: None,
                },
            ))
            .await
            .unwrap();
        let w = worker();
        let s1 = w.steers.iter().find(|s| s.id == "s1").unwrap();
        assert_eq!(s1.delivered_to.as_deref(), Some("g2"));
        assert_eq!(s1.read_at, None);
        assert_eq!(s1.answered_at, None);
        assert_eq!(w.unanswered().map(|s| s.id.as_str()), Some("s2"));
        // The new generation answers it.
        fleet
            .apply(&worker_event(
                12,
                "t1",
                "g2",
                sys_ts(130),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "on it".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        let w = worker();
        assert!(w.steers.iter().all(|s| s.answered_at.is_some()));
        assert_eq!(w.unanswered(), None);
    }

    #[tokio::test]
    async fn a_turn_end_without_a_busy_still_answers_a_delivered_steer() {
        // Harnesses whose `busy` comes from the pane (Codex, Grok,
        // Kimi) send `turn_end` through a hook but never `busy`; the
        // turn ending is still their answer to a delivered message.
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&worker_event(
                5,
                "t1",
                "g1",
                sys_ts(120),
                WorkerMessage::Signal {
                    signal: "turn_end".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(w.steers[0].status(), SteerStatus::Answered);
    }

    #[tokio::test]
    async fn a_fleet_check_nudge_is_not_handed_over_but_a_report_answers_it() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            supervisor_event(
                3,
                "t1",
                sys_ts(110),
                SupervisorEvent::Steer {
                    id: "n1".into(),
                    text: format!(
                        "{FLEET_CHECK_NUDGE_PREFIX} nothing has happened in your session for 6 minutes."
                    ),
                    start_id: None,
                },
            ),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "n1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        let worker = || {
            fleet
                .get(&ProjectId::from("p"), &TaskId::from("t1"))
                .unwrap()
        };
        assert!(worker().handed_over(false).is_empty());
        assert!(worker().handed_over(true).is_empty());
        // No hand-over is recorded, so the old-log rule answers it with
        // the new generation's first report: it holds no merge after that.
        fleet
            .apply(&launched(5, "g2", Cause::Recover, sys_ts(120)))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g2",
                sys_ts(130),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "carrying on".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        let w = worker();
        assert_eq!(w.steers[0].status(), SteerStatus::Answered);
    }

    #[tokio::test]
    async fn an_old_status_file_line_does_not_answer_a_hand_over() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        let old_mark = quark_core::worker::StatusMark {
            identity: "file-1".into(),
            len: 10,
            epoch: 0,
        };
        let new_mark = quark_core::worker::StatusMark {
            identity: "file-2".into(),
            len: 10,
            epoch: 0,
        };
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: Some(old_mark.clone()),
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&launched(5, "g2", Cause::Relaunch, sys_ts(120)))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                6,
                "t1",
                sys_ts(121),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g2".into(),
                    mark: Some(new_mark.clone()),
                },
            ))
            .await
            .unwrap();
        // A line at or below the new delivery's mark never answers it,
        // however late it is polled.
        let stale_env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g2".into(),
            via: Transport::File,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "old line".into(),
                key: None,
            },
            file: Some(new_mark.clone()),
        };
        let mut stale = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t1")),
            kinds::WORKER,
            &stale_env,
        )
        .unwrap()
        .with_seq(Seq(7));
        stale.ts = sys_ts(122).into();
        fleet.apply(&stale).await.unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(w.steers[0].answered_at, None);
        // A line past the new mark answers it.
        let fresh_env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g2".into(),
            via: Transport::File,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "new line".into(),
                key: None,
            },
            file: Some(quark_core::worker::StatusMark {
                identity: "file-2".into(),
                len: 11,
                epoch: 0,
            }),
        };
        let mut fresh = NewEvent::typed(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t1")),
            kinds::WORKER,
            &fresh_env,
        )
        .unwrap()
        .with_seq(Seq(8));
        fresh.ts = sys_ts(123).into();
        fleet.apply(&fresh).await.unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.steers[0].answered_at.is_some());
    }

    #[tokio::test]
    async fn a_stuck_message_from_an_old_log_is_answered_by_the_current_workers_report() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        // A log from before hand-overs: g2 launches with no delivery.
        fleet
            .apply(&launched(5, "g2", Cause::Recover, sys_ts(120)))
            .await
            .unwrap();
        // A turn signal alone does not answer it.
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g2",
                sys_ts(121),
                WorkerMessage::Signal {
                    signal: "busy".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(w.steers[0].answered_at, None);
        // The current generation reports: the stuck message is answered.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g2",
                sys_ts(130),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.steers[0].answered_at.is_some());
    }

    #[tokio::test]
    async fn a_pull_request_from_a_new_generation_does_not_answer_a_stale_steer() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        // A log from before hand-overs: g2 launches with no delivery.
        fleet
            .apply(&launched(5, "g2", Cause::Recover, sys_ts(120)))
            .await
            .unwrap();
        // Naming a pull request is not a report, a done or a
        // question: it does not answer the stale steer either.
        fleet
            .apply(&worker_event(
                6,
                "t1",
                "g2",
                sys_ts(121),
                WorkerMessage::PullRequest {
                    pull_requests: vec!["https://github.com/o/r/pull/7".into()],
                    note: "https://github.com/o/r/pull/7".into(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(w.steers[0].answered_at, None);
        assert_eq!(w.steers[0].read_at, None);
        // A progress report from the current generation does.
        fleet
            .apply(&worker_event(
                7,
                "t1",
                "g2",
                sys_ts(130),
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "working".into(),
                    note: "carrying on".into(),
                    key: None,
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.steers[0].answered_at.is_some());
    }

    #[tokio::test]
    async fn two_relaunches_hand_each_message_over_once_to_each_new_worker() {
        let fleet = Fleet::new(Arc::new(ManifestRegistry::default()));
        for ev in assign_and_launch("t1", "g1", 1, sys_ts(100)) {
            fleet.apply(&ev).await.unwrap();
        }
        for ev in [
            steer_delivered(3, "s1", sys_ts(110)),
            supervisor_event(
                4,
                "t1",
                sys_ts(110),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g1".into(),
                    mark: None,
                },
            ),
        ] {
            fleet.apply(&ev).await.unwrap();
        }
        fleet
            .apply(&launched(5, "g2", Cause::Relaunch, sys_ts(120)))
            .await
            .unwrap();
        fleet
            .apply(&supervisor_event(
                6,
                "t1",
                sys_ts(121),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g2".into(),
                    mark: None,
                },
            ))
            .await
            .unwrap();
        // g2 never answers; a second relaunch hands it over again, once.
        fleet
            .apply(&launched(7, "g3", Cause::Relaunch, sys_ts(130)))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert_eq!(
            w.handed_over(false)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["s1"]
        );
        fleet
            .apply(&supervisor_event(
                8,
                "t1",
                sys_ts(131),
                SupervisorEvent::Delivered {
                    id: "s1".into(),
                    generation: "g3".into(),
                    mark: None,
                },
            ))
            .await
            .unwrap();
        fleet
            .apply(&worker_event(
                9,
                "t1",
                "g3",
                sys_ts(140),
                WorkerMessage::Done {
                    summary: "finished".into(),
                    pull_request: None,
                    more_pull_requests: Vec::new(),
                },
            ))
            .await
            .unwrap();
        let w = fleet
            .get(&ProjectId::from("p"), &TaskId::from("t1"))
            .unwrap();
        assert!(w.steers[0].answered_at.is_some());
        assert_eq!(w.steers.len(), 1);
    }
}
