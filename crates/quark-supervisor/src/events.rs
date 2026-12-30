//! The supervisor's own events, under the `supervisor.` prefix.
//!
//! Task state changes go through the [`quark_eventlog::TaskLedger`] as
//! `task.transition` events; these record everything else the supervisor
//! must remember across a crash: what a task was asked to do, which
//! worktree and session it holds, which generation is current, steering
//! messages and their delivery, and how far worker messages were handled.
//! [`crate::Fleet`] folds them back into the supervisor's view.

use std::collections::BTreeMap;
use std::path::PathBuf;

use quark_core::isolation::{IsolationMode, Policy};
use quark_core::session::SessionId;
use quark_core::worktree::{ReturnOutcome, Worktree};
use quark_core::{EventKind, HostId, Seq};
use serde::{Deserialize, Serialize};

/// The prefix every supervisor event kind starts with.
pub const PREFIX: &str = "supervisor";

/// What a task's workers are started with. Recorded once at spawn and
/// reused by every relaunch, so the log alone can restart a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub title: String,
    /// The task's instructions, given to every worker generation.
    pub brief: String,
    /// The primary checkout the worktree is cut from.
    pub repo: PathBuf,
    pub branch: String,
    pub base: Option<String>,
    /// Harness manifest id or alias.
    pub harness: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub isolation: IsolationMode,
    /// Sandbox policy; the worktree and the worker's state directory are
    /// always added as writable.
    #[serde(default)]
    pub policy: Policy,
    /// Extra environment, such as the harness's account variable.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The worker host the task runs on; this machine when `None`. A task
    /// never moves host (`docs/engine/remote-workers.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostId>,
}

/// Why a worker generation started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The first worker on the task.
    Spawn,
    /// A person or the coordinator asked for a new worker.
    Relaunch,
    /// The supervisor replaced a worker whose session ended unexpectedly.
    Recover,
    /// A parked worker was started again because it was needed: it was
    /// sent a message, or its decision was answered.
    Wake,
}

/// Payload of every `supervisor.*` event; the kind is `supervisor.<type>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SupervisorEvent {
    /// The task was given to the supervisor.
    Assigned { assignment: Assignment },
    /// The task holds this worktree until it is released.
    Worktree { worktree: Worktree },
    /// A worker generation started in a session.
    Launched {
        generation: String,
        session: SessionId,
        backend: String,
        cause: Cause,
        /// The generation's state directory (brief, status file).
        dir: PathBuf,
        /// The harness manifest the worker runs on, after any relaunch
        /// override.
        harness: String,
        model: Option<String>,
        effort: Option<String>,
        /// The agent's own id for this generation's conversation, for a
        /// harness that takes one from Quark. Older events leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_session: Option<String>,
        /// SHA-256 hex of the generation's access token. Only the hash is
        /// recorded, so the log can rebuild the check after a restart
        /// without ever holding the token. Older events leave it out:
        /// those generations accept their generation id alone, only
        /// while they are current.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_hash: Option<String>,
        /// Opaque id of the start record that named who started
        /// this generation, when the caller recorded one. Older
        /// events leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_id: Option<String>,
        /// Whether this generation was started in the process-only
        /// wrapper (its own PID namespace), decided at launch from
        /// the machine setting. Absent for older events, for worker
        /// hosts and for the coordinator: an older version ignores
        /// it, and no new value is added to a stored enum.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_only: Option<bool>,
        /// Whether the process-only setting was on when this
        /// generation was launched, when the launch could tell:
        /// a local `Native` launch with a setting file that read.
        /// Absent for older events, for worker hosts, for a
        /// `Sandbox` assignment and for a launch without a setting
        /// file: `process_only: false` alone does not say whether
        /// the setting was off or the worker fell back, so an
        /// absent answer must not read as off. An older version
        /// ignores it, and no new value is added to a stored enum.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_only_setting: Option<bool>,
        /// Why this generation started without the process-only wrapper
        /// although the setting was on, when it did: the reason a launch
        /// warning carried, redacted and capped like one. Absent when the
        /// generation was wrapped, when the setting was off, and for
        /// older events, which recorded no reason. An older version
        /// ignores it, and no new value is added to a stored enum.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_only_fallback: Option<String>,
    },
    /// A steering message for the task's worker, kept until delivered.
    Steer {
        id: String,
        text: String,
        /// Opaque id of the start record that named who sent this
        /// message, when the caller recorded one. Older events
        /// leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_id: Option<String>,
    },
    /// A steering message reached the worker of `generation`.
    Delivered {
        id: String,
        generation: String,
        /// The status file as it stood when the message was typed (its
        /// identity and length), when it could be read: status-file lines
        /// at or below it in the same file never answer this message.
        /// Older events leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark: Option<quark_core::worker::StatusMark>,
    },
    /// A steering message was taken back before any worker received it.
    Withdrawn { id: String },
    /// The session of `generation` ended.
    Exited {
        generation: String,
        code: Option<i32>,
        /// The worker's visible screen, captured (trimmed and capped)
        /// before the ended session was closed, when it could still be
        /// read. `recover_worker` compares it with the previous
        /// generation's: the same screen twice in a row means the worker
        /// is dying on the same start-up problem, not making progress.
        /// Older events leave it out.
        #[serde(default)]
        screen: Option<String>,
    },
    /// The worker of `generation` cannot work until a person acts: its
    /// agent's sign-in was refused, or it keeps stalling. Cleared by [`SupervisorEvent::Healthy`]
    /// or by the next generation.
    Unhealthy { generation: String, reason: String },
    /// The worker of `generation` is working again.
    Healthy { generation: String },
    /// The worker of `generation` has shown no activity for `idle_secs`.
    Stale { generation: String, idle_secs: u64 },
    /// The worker of `generation` stalled (`reason`: a connection error on
    /// its screen, or the host slept or restarted under it) and was asked
    /// to carry on; `attempt` counts from 1.
    Stalled {
        generation: String,
        reason: String,
        attempt: u32,
    },
    /// The worker of `generation` waited in review or on a decision with
    /// nothing to do for `idle_secs`, so it was stopped to free what it
    /// held. Its worktree is kept, and the next message wakes it with its
    /// conversation resumed. Cleared by the next generation.
    Parked {
        generation: String,
        idle_secs: u64,
        /// Parked after stopping before reporting done (its newest
        /// report was `working` after a `done`), not while waiting.
        #[serde(default, skip_serializing_if = "is_false")]
        stopped_mid: bool,
        /// A background command that was still running when it was
        /// parked, redacted and on one line; told to the worker
        /// when it is woken. Older readers ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background_command: Option<String>,
    },
    /// The fleet check nudged a worker that stopped in the middle of a
    /// new round and it still did not report, and woke the coordinator
    /// about it: parking may now go ahead. Cleared by the next
    /// generation.
    MidRoundWoken { generation: String },
    /// A worker in review with a round open could not be started
    /// again (its restart limit was reached), and the coordinator
    /// was told about it: parking may now go ahead. Recorded once
    /// per generation, before the park, so a restart does not
    /// tell twice. Cleared by the next generation.
    RoundLimitTold { generation: String, reason: String },
    /// The session check for `generation` could not tell whether its
    /// conversation still exists, so waking or recovery waits and asks
    /// again on a later tick instead of starting fresh. Recorded again
    /// for each re-ask; `opened` says a person opened its terminal, so
    /// ticks keep carrying it even with no message waiting. Cleared by
    /// the next generation or by [`SupervisorEvent::ResumeCheckDropped`].
    ResumeCheck {
        generation: String,
        #[serde(default)]
        opened: bool,
        /// Opaque id of the start record for an opening, so a
        /// deferred wake still names who opened it. Older events
        /// leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_id: Option<String>,
    },
    /// The pending session check for `generation` is no longer needed:
    /// its message was withdrawn, or its task finished. The next check
    /// starts a fresh window.
    ResumeCheckDropped { generation: String },
    /// After re-asking, the session check for `generation` still could
    /// not tell, so a new conversation was started. Recorded once, in
    /// plain words in the task's log, for that generation.
    ResumeUnknown { generation: String },
    /// Worker messages up to and including `through` have been turned into
    /// task transitions.
    Handled { through: Seq },
    /// A non-fatal launch warning for `generation` (a harness that may stop
    /// to ask before work outside its worktree): the worker still started,
    /// but the person should see why it may pause. A prepare that failed
    /// over a passing error also records one, with `attempt` counting the
    /// tries since the last successful launch: the task is trying again,
    /// and the count is what stops it trying for ever.
    Warning {
        generation: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        /// What the warning is about, for the app's title; older events
        /// without it read as a launch warning (a retry still carries
        /// `attempt`).
        #[serde(default)]
        kind: crate::fleet::WarningKind,
    },
    /// The task's worktree was given back (or kept, with unlanded work).
    Released { outcome: ReturnOutcome },
    /// A steering message waits because typing would answer a question
    /// on the worker's screen (or the screen could not be read), for
    /// longer than `ready_timeout`. Recorded once per block, in every
    /// state the worker can be in, without changing the task's state:
    /// the coordinator sees the hold in the log and the message is
    /// delivered once the block ends. Cleared by the next delivery
    /// (`SupervisorEvent::Delivered` / the block ending).
    MessageHeldBack { generation: String, reason: String },
    /// OpenCode refused a form answer or cancel the plugin tried by id.
    /// The refused one is dropped and the form stays open, so the
    /// coordinator can answer again; this is how the refusal reaches
    /// the coordinator, not just a log line.
    FormRefused {
        generation: String,
        form_id: String,
        error: String,
    },
    /// A generation's status file as it stood when its end was
    /// recorded (or, after a restart, on the first read after it):
    /// identity, length and cut epoch. Lines beyond it do not
    /// count as the generation's, including a short line in a
    /// truncated or replaced file, whose length alone would fall
    /// below it. Older events carry only an `offset`, which reads
    /// as no mark.
    EndWatermark {
        generation: String,
        #[serde(default)]
        mark: Option<quark_core::worker::StatusMark>,
    },
    /// The end watermark of a generation that went on after a
    /// finished state: its reports count again.
    EndWatermarkCleared { generation: String },
    /// A session of an ended generation ran again after the end
    /// (another server resumed it): reported once, with facts only.
    /// The parent and its children are one case.
    OpencodeWoken {
        generation: String,
        session: String,
        /// The worktree the ended generation used, when it still has one.
        worktree: Option<String>,
        /// Newest row time (ms) seen after the end.
        since_ms: i64,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl SupervisorEvent {
    /// The event kind, `supervisor.<type>`.
    pub fn kind(&self) -> EventKind {
        let name = match self {
            SupervisorEvent::Assigned { .. } => "assigned",
            SupervisorEvent::Worktree { .. } => "worktree",
            SupervisorEvent::Launched { .. } => "launched",
            SupervisorEvent::Steer { .. } => "steer",
            SupervisorEvent::Delivered { .. } => "delivered",
            SupervisorEvent::Withdrawn { .. } => "withdrawn",
            SupervisorEvent::Exited { .. } => "exited",
            SupervisorEvent::Unhealthy { .. } => "unhealthy",
            SupervisorEvent::Healthy { .. } => "healthy",
            SupervisorEvent::Stale { .. } => "stale",
            SupervisorEvent::Stalled { .. } => "stalled",
            SupervisorEvent::Parked { .. } => "parked",
            SupervisorEvent::MidRoundWoken { .. } => "mid_round_woken",
            SupervisorEvent::RoundLimitTold { .. } => "round_limit_told",
            SupervisorEvent::ResumeCheck { .. } => "resume_check",
            SupervisorEvent::ResumeCheckDropped { .. } => "resume_check_dropped",
            SupervisorEvent::ResumeUnknown { .. } => "resume_unknown",
            SupervisorEvent::Handled { .. } => "handled",
            SupervisorEvent::Warning { .. } => "warning",
            SupervisorEvent::Released { .. } => "released",
            SupervisorEvent::MessageHeldBack { .. } => "message_held_back",
            SupervisorEvent::FormRefused { .. } => "form_refused",
            SupervisorEvent::EndWatermark { .. } => "end_watermark",
            SupervisorEvent::EndWatermarkCleared { .. } => "end_watermark_cleared",
            SupervisorEvent::OpencodeWoken { .. } => "opencode_woken",
        };
        EventKind::new(format!("{PREFIX}.{name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launched_without_process_only_reads_as_absent() {
        // An event recorded by an older version has no `process_only`
        // field; it must still read, as must one that carries it.
        let old = r#"{"type":"launched","generation":"g1","session":"s1","backend":"pty","cause":"spawn","dir":"/state/g1","harness":"fake","model":null,"effort":null}"#;
        let e: SupervisorEvent = serde_json::from_str(old).unwrap();
        let SupervisorEvent::Launched { process_only, .. } = e else {
            panic!("not launched");
        };
        assert_eq!(process_only, None);
        let new = r#"{"type":"launched","generation":"g1","session":"s1","backend":"pty","cause":"spawn","dir":"/state/g1","harness":"fake","model":null,"effort":null,"process_only":true}"#;
        let e: SupervisorEvent = serde_json::from_str(new).unwrap();
        let SupervisorEvent::Launched { process_only, .. } = e else {
            panic!("not launched");
        };
        assert_eq!(process_only, Some(true));
    }

    #[test]
    fn launched_without_fallback_reason_reads_as_absent() {
        // An event recorded before the fallback reason existed has no
        // `process_only_fallback` field; it must still read, as must
        // one that carries it, and an unknown field must not stop it
        // reading (this struct has no `deny_unknown_fields`).
        let old = r#"{"type":"launched","generation":"g1","session":"s1","backend":"pty","cause":"spawn","dir":"/state/g1","harness":"fake","model":null,"effort":null,"process_only":false}"#;
        let e: SupervisorEvent = serde_json::from_str(old).unwrap();
        let SupervisorEvent::Launched {
            process_only,
            process_only_fallback,
            ..
        } = e
        else {
            panic!("not launched");
        };
        assert_eq!(process_only, Some(false));
        assert_eq!(process_only_fallback, None);
        let new = r#"{"type":"launched","generation":"g1","session":"s1","backend":"pty","cause":"spawn","dir":"/state/g1","harness":"fake","model":null,"effort":null,"process_only":false,"process_only_fallback":"fake: no bubblewrap","some_future_field":{"x":1}}"#;
        let e: SupervisorEvent = serde_json::from_str(new).unwrap();
        let SupervisorEvent::Launched {
            process_only_fallback,
            ..
        } = e
        else {
            panic!("not launched");
        };
        assert_eq!(
            process_only_fallback.as_deref(),
            Some("fake: no bubblewrap")
        );
        // A fallback reason is dropped from the serialised form when
        // absent, so old events stay byte-identical.
        let e: SupervisorEvent = serde_json::from_str(old).unwrap();
        assert!(!serde_json::to_string(&e).unwrap().contains("fallback"));
        // An old event with `process_only: false` and nothing else:
        // it may be a fallback the old version recorded no reason
        // for, so it must not be read as the setting being off.
        let old_false = r#"{"type":"launched","generation":"g1","session":"s1","backend":"pty","cause":"spawn","dir":"/state/g1","harness":"fake","model":null,"effort":null,"process_only":false}"#;
        let SupervisorEvent::Launched {
            process_only,
            process_only_setting,
            process_only_fallback,
            ..
        } = serde_json::from_str::<SupervisorEvent>(old_false).unwrap()
        else {
            panic!("not launched");
        };
        assert_eq!(process_only, Some(false));
        assert_eq!(process_only_setting, None);
        assert_eq!(process_only_fallback, None);
        assert_eq!(
            quark_systems::process_only_from_start(
                process_only,
                process_only_fallback,
                process_only_setting
            )
            .state,
            quark_systems::ProcessOnlyState::Unknown
        );
    }

    #[test]
    fn kind_matches_tag() {
        let e = SupervisorEvent::Steer {
            id: "s".into(),
            text: "t".into(),
            start_id: None,
        };
        assert_eq!(e.kind().as_str(), "supervisor.steer");
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], "steer");
        let back: SupervisorEvent = serde_json::from_value(v).unwrap();
        assert_eq!(back, e);
    }
}
