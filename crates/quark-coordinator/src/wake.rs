//! Which events need the coordinator's judgment.
//!
//! The coordinator is woken only for judgment. Worker and channel events
//! are routed by the away policy (`quark_triggers::away`): an occasion wakes
//! the coordinator when the Project's route for it says so, which by default
//! is done, decision, blocked, failed, an inbound message and a failed rule.
//! On top of that come the decisions other native subsystems leave to the
//! coordinator: dispatch could not pick an agent, a spawn failed, a host has
//! been unhealthy too long, a pull request merged (work that waited on it
//! can start), or someone asked for a wake explicitly.
//! Everything else (progress, signals, steering, launches, transitions the
//! engine made itself) never wakes it, which is where the token savings
//! come from.

use quark_core::{Event, Seq, TaskId};
use quark_triggers::away::AwayState;
use quark_triggers::channel::{ChannelEvent, PREFIX as CHANNEL};
use quark_triggers::{Inbound, Occasion};
use serde::{Deserialize, Serialize};

use crate::events::{CoordinatorEvent, PREFIX};

/// Why the coordinator is woken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    /// A worker asks a question.
    Decision,
    Blocked,
    Failed,
    /// A deliverable is ready.
    Done,
    /// A message arrived on a channel (the user's inbox first).
    Inbound,
    /// A trigger rule failed or its outcome is unknown.
    TriggerFailed,
    /// Dispatch could not pick an agent and asks the coordinator to.
    DispatchEscalated,
    /// A placed task could not be started.
    SpawnFailed,
    /// A host has been unhealthy too long.
    HostUnhealthy,
    /// Someone asked for a wake (a rule's `wake` action, the API).
    Requested,
    /// The user answered a decision the coordinator raised.
    Answered,
    /// For the coordinator's information: the user answered a decision
    /// that stands in for a worker's question, and the worker already has
    /// the answer.
    Decided,
    /// A task's pull request merged, so work that waited on it can start.
    Merged,
    /// A pull request merged into a branch other than the default, and its
    /// change will not reach the default branch.
    Stranded,
    /// A stacked pull request's base pull request was closed without
    /// merging: rebase, retarget or close the one above is a judgment call.
    BaseClosed,
    /// An automatic merge waited on an unanswered message or unpushed
    /// commits, or landed with some left.
    MergeHeld,
    /// A finished OpenCode worker's session ran again in a server
    /// Quark did not start.
    OpencodeWoken,
    /// A worker in review with a round open could not be started
    /// again at its restart limit, so it was parked for the
    /// coordinator to steer, relaunch or cancel.
    RoundLimit,
    /// An occasion a Project's away policy routes to the coordinator
    /// although the default does not (progress, paused, stale, a rule that
    /// fired).
    Policy,
}

impl Need {
    fn from_occasion(o: Occasion) -> Need {
        match o {
            Occasion::Decision => Need::Decision,
            Occasion::Blocked => Need::Blocked,
            Occasion::Failed => Need::Failed,
            Occasion::Done => Need::Done,
            Occasion::Inbound => Need::Inbound,
            Occasion::TriggerFailed => Need::TriggerFailed,
            Occasion::Progress | Occasion::Paused | Occasion::Stale | Occasion::TriggerFired => {
                Need::Policy
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Need::Decision => "decision",
            Need::Blocked => "blocked",
            Need::Failed => "failed",
            Need::Done => "done",
            Need::Inbound => "message",
            Need::TriggerFailed => "rule failed",
            Need::DispatchEscalated => "match a rule",
            Need::SpawnFailed => "spawn failed",
            Need::HostUnhealthy => "host unhealthy",
            Need::Requested => "requested",
            Need::Answered => "answered",
            Need::Decided => "decided",
            Need::Merged => "merged",
            Need::Stranded => "not landed",
            Need::BaseClosed => "base closed",
            Need::MergeHeld => "merge held",
            Need::OpencodeWoken => "session woke again",
            Need::RoundLimit => "round restart limit",
            Need::Policy => "policy",
        }
    }
}

/// One thing a turn asks the coordinator to judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeItem {
    /// The event that caused it.
    pub source: Seq,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskId>,
    pub need: Need,
    pub summary: String,
    /// Items with the same key while still waiting collapse into the
    /// latest one (a worker asking the same question again).
    pub key: String,
}

/// The wake item `e` becomes, or `None` when it needs no judgment.
pub fn judgment(e: &Event, away: &AwayState) -> Option<WakeItem> {
    if e.task.as_ref().is_some_and(|t| t.is_review()) {
        return None;
    }
    let task_prefix = e
        .task
        .as_ref()
        .map(|t| format!("{t}: "))
        .unwrap_or_default();
    let item = |need: Need, summary: String, key: String| WakeItem {
        source: e.seq,
        task: e.task.clone(),
        need,
        summary,
        key,
    };
    let by_event = || format!("event:{}", e.id);

    if let Some((occasion, summary)) = quark_triggers::occasion(e) {
        if !away.route(&e.project, occasion).wake {
            return None;
        }
        let need = Need::from_occasion(occasion);
        let key = match (need, &e.task, ask_key(e)) {
            (Need::Decision, Some(task), Some(k)) => format!("ask:{task}:{k}"),
            _ => by_event(),
        };
        // An occasion's summary is one short line, for digests. The wake is
        // the only place the coordinator reads a message, so it gets all of it.
        let summary = match inbound(e) {
            Some(m) => format!("{} from {}: {}", m.channel, m.from, m.body.trim()),
            None => summary,
        };
        return Some(item(need, summary, key));
    }

    let kind = e.kind.as_str();
    if let Some(rest) = kind.strip_prefix("dispatch.") {
        let field = |name: &str| {
            e.payload
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        return match rest {
            "escalated" => Some(item(
                Need::DispatchEscalated,
                format!("{task_prefix}match a rule: {}", field("reason")),
                by_event(),
            )),
            "spawn_failed" => Some(item(
                Need::SpawnFailed,
                format!("{task_prefix}could not start: {}", field("reason")),
                by_event(),
            )),
            "host_unhealthy" => Some(item(
                Need::HostUnhealthy,
                format!(
                    "host {} has been {} for {}s",
                    field("host"),
                    field("health"),
                    e.payload
                        .get("unhealthy_secs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                ),
                format!("host:{}", field("host")),
            )),
            _ => None,
        };
    }
    // `quark_verify::kinds::MERGED`: the engine merged and closed the task
    // itself, but only the coordinator knows what was waiting on it.
    if kind == "verify.merged" {
        let pr = e
            .payload
            .get("pull_request")
            .and_then(|v| v.as_str())
            .unwrap_or("its pull request");
        // Name the branch, so a merge into an integration branch is never
        // read as one into the default branch.
        let text = match e.payload.get("base").and_then(|v| v.as_str()) {
            Some(base) => format!(
                "{task_prefix}merged into {base}: {pr}. Start any work that was waiting on \
                 it landing on {base}."
            ),
            None => format!("{task_prefix}merged: {pr}. Start any work that was waiting on it."),
        };
        return Some(item(Need::Merged, text, by_event()));
    }
    // `quark_verify::kinds::STRANDED`: a merge that never reached the
    // default branch. Nothing waiting on it can start yet.
    if kind == "verify.stranded" {
        let field = |name: &str| {
            e.payload
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let (pr, base, default) = (
            field("pull_request"),
            field("base"),
            field("default_branch"),
        );
        return Some(item(
            Need::Stranded,
            format!(
                "{task_prefix}{pr} merged into {base}, not {default}, and nothing will carry \
                 it to {default}: its change is not on {default}. Work waiting on it cannot \
                 start yet. Start a task to land the change on {default}."
            ),
            by_event(),
        ));
    }
    // `quark_verify::kinds::BASE_CLOSED`: the pull request below a stacked
    // one was closed unmerged. Quark does not retarget it.
    if kind == "verify.base_closed" {
        let field = |name: &str| {
            e.payload
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let (pr, base, below, default) = (
            field("pull_request"),
            field("base"),
            field("below"),
            field("default_branch"),
        );
        return Some(item(
            Need::BaseClosed,
            format!(
                "{task_prefix}{pr} is stacked on {base}, whose pull request {below} was closed \
                 without merging. Its branch still carries {below}'s commits, so it cannot \
                 merge as it is. Decide: rebase it onto {default} without them (git rebase \
                 --onto) and change its base to {default}, keep them by retargeting it to \
                 {default} as it is, or close it."
            ),
            by_event(),
        ));
    }
    // `quark_verify::kinds::MERGE_HELD`: standing approval held an
    // automatic merge, or one landed with work left. The reason names
    // the unanswered messages and unpushed commits.
    if kind == "verify.merge_held" {
        let field = |name: &str| {
            e.payload
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let (pr, reason) = (field("pull_request"), field("reason"));
        // A merge that already landed is not held: it landed with work
        // left, or its leftovers could no longer be told.
        let need = if reason.starts_with(&format!("{pr} merged"))
            || reason.starts_with(&format!("{pr} landed"))
        {
            Need::Merged
        } else {
            Need::MergeHeld
        };
        return Some(item(
            need,
            format!("{task_prefix}{reason} ({pr})"),
            by_event(),
        ));
    }
    // A message held back by a menu or an unreadable screen: the
    // coordinator has not been asked about this (a form or
    // permission asks its own decision), so it is woken with the
    // reason and the screen. Form and permission blocks record no
    // event at all.
    if kind == "supervisor.message_held_back" {
        let reason = e
            .payload
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("a message is held back");
        let generation = e
            .payload
            .get("generation")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        return Some(item(
            Need::Blocked,
            format!("{task_prefix}a message waits and cannot be typed yet: {reason}"),
            format!("held_back:{generation}"),
        ));
    }
    // OpenCode refused a form answer or cancel by id: the form
    // stays open and the coordinator can answer again.
    if kind == "supervisor.form_refused" {
        let form_id = e
            .payload
            .get("form_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let error = e
            .payload
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("refused");
        // The plugin marks a refused cancel in the error itself
        // ("cancel refused: ..."); anything else is a refused answer.
        let what = if error.starts_with("cancel refused:") {
            "the cancel"
        } else {
            "the answer"
        };
        return Some(item(
            Need::Blocked,
            format!(
                "{task_prefix}OpenCode refused {what} for form:{form_id}: {error}. \
                 The question is still open; answer it again."
            ),
            format!("form_refused:{form_id}"),
        ));
    }
    // `supervisor.round_limit_told`: a worker in review with a round
    // open could not be started again at its restart limit; it was
    // parked, and the coordinator decides what happens next.
    if kind == "supervisor.round_limit_told" {
        let reason = e
            .payload
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("it could not be started again");
        let generation = e
            .payload
            .get("generation")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        return Some(item(
            Need::RoundLimit,
            format!(
                "{task_prefix}its worker could not be started again while a round was open: \
                 {reason}, so it stays in review, parked. Steer it, relaunch it or cancel it."
            ),
            format!("round_limit:{generation}"),
        ));
    }
    // `supervisor.opencode_woken`: a finished worker's session ran
    // again in a server Quark did not start. Facts only; nothing was
    // stopped.
    if kind == "supervisor.opencode_woken" {
        let field = |name: &str| {
            e.payload
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let worktree = field("worktree");
        let worktree = if worktree.is_empty() {
            "unknown".to_string()
        } else {
            worktree
        };
        let since = time::OffsetDateTime::from_unix_timestamp_nanos(
            (e.payload
                .get("since_ms")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i128)
                * 1_000_000,
        )
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "an unknown time".to_string());
        return Some(item(
            Need::OpencodeWoken,
            format!(
                "{}a finished worker's OpenCode session ({}) ran again after the task ended, in worktree {} (row moved at {}). Another task may have that worktree now; this may be the person opening it on purpose. Nothing was stopped.",
                task_prefix, field("session"), worktree, since
            ),
            by_event(),
        ));
    }
    if e.kind.prefix() == PREFIX {
        return match e.decode::<CoordinatorEvent>() {
            Ok(CoordinatorEvent::Requested { note, by, .. }) => Some(item(
                Need::Requested,
                format!("{task_prefix}{by} asks: {note}"),
                by_event(),
            )),
            Ok(CoordinatorEvent::Answered {
                key, answer, by, ..
            }) => Some(item(
                Need::Answered,
                format!("{task_prefix}{by} answered your question {key}: {answer}"),
                format!("answered:{key}"),
            )),
            Ok(CoordinatorEvent::Decided {
                decision,
                number,
                question,
                answer,
                by,
            }) => Some(item(
                Need::Decided,
                format!(
                    "{task_prefix}FYI: {by} answered decision D-{number}, so it is closed. \
                     The worker already has the answer; nothing to pass on.\nQuestion: {}\n\
                     Answer: {}",
                    question.trim(),
                    answer.trim()
                ),
                format!("decided:{decision}"),
            )),
            _ => None,
        };
    }
    None
}

/// The channel message `e` brought, when it brought one.
fn inbound(e: &Event) -> Option<Inbound> {
    if e.kind.prefix() != CHANNEL {
        return None;
    }
    match e.decode::<ChannelEvent>().ok()? {
        ChannelEvent::Received { message } => Some(message),
        ChannelEvent::Acked { .. } => None,
    }
}

/// The key a worker's question is asked under, when it has one.
fn ask_key(e: &Event) -> Option<String> {
    let p = &e.payload;
    p.pointer("/message/key")
        .or_else(|| p.get("key"))
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use quark_core::worker::{Transport, WorkerEnvelope, WorkerMessage};
    use quark_core::{event::kinds, HostId, NewEvent, ProjectId};
    use serde_json::json;

    use super::*;

    fn ev(seq: u64, task: Option<&str>, kind: &str, payload: serde_json::Value) -> Event {
        NewEvent::new(
            HostId::from("h"),
            ProjectId::from("p"),
            task.map(TaskId::from),
            kind,
            payload,
        )
        .with_seq(Seq(seq))
    }

    fn worker(seq: u64, message: WorkerMessage) -> Event {
        let env = WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: "g1".into(),
            via: Transport::Mcp,
            message,
            file: None,
        };
        ev(
            seq,
            Some("t1"),
            kinds::WORKER,
            serde_json::to_value(env).unwrap(),
        )
    }

    #[test]
    fn an_opencode_wake_up_wakes_once_with_facts() {
        let away = AwayState::default();
        let m = judgment(
            &ev(
                1,
                Some("t1"),
                "supervisor.opencode_woken",
                json!({"generation": "g1", "session": "ses_parent", "worktree": "/w/wt-1", "since_ms": 42}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(m.need, Need::OpencodeWoken);
        assert!(m.summary.contains("ses_parent"));
        assert!(m.summary.contains("/w/wt-1"));
        assert!(m.summary.contains("Nothing was stopped"));
    }

    #[test]
    fn a_review_round_restart_limit_wakes_the_coordinator() {
        let away = AwayState::default();
        let m = judgment(
            &ev(
                1,
                Some("t1"),
                "supervisor.round_limit_told",
                json!({"generation": "g1", "reason": "its restart limit was reached while a round was open"}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(m.need, Need::RoundLimit);
        assert_eq!(m.key, "round_limit:g1");
        assert!(m
            .summary
            .contains("could not be started again while a round was open"));
        assert!(m.summary.contains("its restart limit was reached"));
        assert!(m.summary.contains("stays in review, parked"));
    }

    #[test]
    fn progress_and_signals_never_wake() {
        let away = AwayState::default();
        for m in [
            WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "tests pass".into(),
                key: None,
            },
            WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "paused".into(),
                note: "waiting on CI".into(),
                key: None,
            },
            WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            WorkerMessage::Learned { fact: "x".into() },
        ] {
            assert_eq!(judgment(&worker(1, m), &away), None);
        }
        assert_eq!(
            judgment(&ev(2, Some("t1"), "supervisor.launched", json!({})), &away),
            None
        );
        assert_eq!(
            judgment(
                &ev(3, Some("t1"), "task.transition", json!({"type": "resumed"})),
                &away
            ),
            None
        );
    }

    #[test]
    fn questions_blocks_failures_and_done_wake() {
        let away = AwayState::default();
        let ask = judgment(
            &worker(
                5,
                WorkerMessage::Ask {
                    key: "schema".into(),
                    question: "v14 or v15?".into(),
                },
            ),
            &away,
        )
        .unwrap();
        assert_eq!(ask.need, Need::Decision);
        assert_eq!(ask.key, "ask:t1:schema");
        assert_eq!(ask.source, Seq(5));
        let done = judgment(
            &worker(
                6,
                WorkerMessage::Done {
                    summary: "fix".into(),
                    pull_request: Some("https://x/pr/1".into()),
                    more_pull_requests: vec![],
                },
            ),
            &away,
        )
        .unwrap();
        assert_eq!(done.need, Need::Done);
        assert!(done.summary.contains("https://x/pr/1"));
        let blocked = judgment(
            &worker(
                7,
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "blocked".into(),
                    note: "no creds".into(),
                    key: None,
                },
            ),
            &away,
        )
        .unwrap();
        assert_eq!(blocked.need, Need::Blocked);
    }

    #[test]
    fn a_message_reaches_the_coordinator_whole() {
        let body = format!(
            "From Tempo, your program office:\nSend a status with report_status.\n\n{}",
            "What is blocked, and on what? ".repeat(20)
        );
        let received = ChannelEvent::Received {
            message: Inbound::note("Tempo", body.clone()),
        };
        let e = ev(
            1,
            None,
            received.kind().as_str(),
            serde_json::to_value(&received).unwrap(),
        );
        let got = judgment(&e, &AwayState::default()).unwrap();
        assert_eq!(got.need, Need::Inbound);
        assert_eq!(got.summary, format!("inbox from Tempo: {}", body.trim()));
    }

    #[test]
    fn dispatch_and_explicit_requests_wake() {
        let away = AwayState::default();
        let esc = judgment(
            &ev(
                1,
                Some("t3"),
                "dispatch.escalated",
                json!({"type": "escalated", "reason": "tie"}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(esc.need, Need::DispatchEscalated);
        assert_eq!(esc.summary, "t3: match a rule: tie");
        assert_eq!(
            judgment(
                &ev(
                    2,
                    Some("t3"),
                    "dispatch.held",
                    json!({"type": "held", "reason": "cpu"})
                ),
                &away
            ),
            None
        );
        let host = judgment(
            &ev(
                3,
                None,
                "dispatch.host_unhealthy",
                json!({"type": "host_unhealthy", "host": "mac", "health": "degraded", "unhealthy_secs": 900}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(host.key, "host:mac");
        let req = CoordinatorEvent::Requested {
            note: "check nightly".into(),
            by: "rule nightly".into(),
            generation: None,
            screen: None,
        };
        let r = judgment(
            &ev(
                4,
                None,
                "coordinator.requested",
                serde_json::to_value(&req).unwrap(),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(r.need, Need::Requested);
        assert_eq!(r.summary, "rule nightly asks: check nightly");
    }

    #[test]
    fn a_merged_pull_request_wakes() {
        let away = AwayState::default();
        let m = judgment(
            &ev(
                8,
                Some("t1"),
                "verify.merged",
                json!({"pull_request": "https://x/pr/1", "repo": "o/r", "head": "abc", "method": "squash"}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(m.need, Need::Merged);
        assert_eq!(
            m.summary,
            "t1: merged: https://x/pr/1. Start any work that was waiting on it."
        );
    }

    #[test]
    fn a_merge_names_the_branch_it_landed_on() {
        let m = judgment(
            &ev(
                10,
                Some("t1"),
                "verify.merged",
                json!({"pull_request": "https://x/pr/1", "repo": "o/r", "head": "abc",
                       "method": "squash", "base": "integration/x"}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::Merged);
        assert!(
            m.summary
                .starts_with("t1: merged into integration/x: https://x/pr/1."),
            "{}",
            m.summary
        );
    }

    #[test]
    fn a_merge_that_missed_the_default_branch_wakes() {
        let m = judgment(
            &ev(
                10,
                Some("t1"),
                "verify.stranded",
                json!({"pull_request": "https://x/pr/1", "base": "w1", "default_branch": "main"}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::Stranded);
        assert!(
            m.summary
                .starts_with("t1: https://x/pr/1 merged into w1, not main"),
            "{}",
            m.summary
        );
    }

    #[test]
    fn a_stacked_pull_request_on_a_closed_base_wakes_to_decide() {
        let m = judgment(
            &ev(
                11,
                Some("t1"),
                "verify.base_closed",
                json!({"pull_request": "https://x/pr/2", "base": "w1", "below": "https://x/pr/1", "default_branch": "main"}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::BaseClosed);
        assert!(
            m.summary.starts_with(
                "t1: https://x/pr/2 is stacked on w1, whose pull request https://x/pr/1 was closed"
            ),
            "{}",
            m.summary
        );
        assert!(m.summary.contains("or close it"), "{}", m.summary);
    }

    #[test]
    fn a_held_automatic_merge_wakes_with_what_holds_it() {
        let m = judgment(
            &ev(
                12,
                Some("t1"),
                "verify.merge_held",
                json!({"pull_request": "https://x/pr/3", "reason": "automatic merge of https://x/pr/3 is held: a message the worker has not answered: fix it"}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::MergeHeld);
        assert!(
            m.summary.contains("a message the worker has not answered"),
            "{}",
            m.summary
        );
    }

    #[test]
    fn a_merge_that_landed_with_leftovers_is_not_a_held_merge() {
        let m = judgment(
            &ev(
                13,
                Some("t1"),
                "verify.merge_held",
                json!({"pull_request": "https://x/pr/3", "reason": "https://x/pr/3 merged with 1 still left: a message the worker has not answered: fix it"}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::Merged);
    }

    #[test]
    fn a_merged_pull_request_no_task_opened_wakes() {
        let m = judgment(
            &ev(
                9,
                None,
                "verify.merged",
                json!({"pull_request": "https://x/pr/4", "repo": "o/r", "head": "abc", "method": "squash", "outside": true}),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(m.need, Need::Merged);
        assert_eq!(m.task, None);
        assert_eq!(
            m.summary,
            "merged: https://x/pr/4. Start any work that was waiting on it."
        );
    }

    #[test]
    fn a_held_back_message_and_a_refused_form_answer_wake_the_coordinator() {
        let away = AwayState::default();
        let held = judgment(
            &ev(
                20,
                Some("t1"),
                "supervisor.message_held_back",
                json!({"type": "message_held_back", "generation": "g1", "reason": "a menu is on the worker's screen, so messages wait; screen:\n❯ 1. Yes"}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(held.need, Need::Blocked);
        assert_eq!(held.key, "held_back:g1");
        assert!(
            held.summary.contains("a menu is on the worker's screen"),
            "{}",
            held.summary
        );
        assert!(held.summary.contains("❯ 1. Yes"), "{}", held.summary);
        let refused = judgment(
            &ev(
                21,
                Some("t1"),
                "supervisor.form_refused",
                json!({"type": "form_refused", "generation": "g1", "form_id": "frm_1", "error": "form is closed"}),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(refused.need, Need::Blocked);
        assert_eq!(refused.key, "form_refused:frm_1");
        assert!(
            refused.summary.contains("form:frm_1"),
            "{}",
            refused.summary
        );
        assert!(
            refused.summary.contains("form is closed"),
            "{}",
            refused.summary
        );
        assert!(
            refused.summary.contains("refused the answer"),
            "{}",
            refused.summary
        );
        let refused_cancel = judgment(
            &ev(
                22,
                Some("t1"),
                "supervisor.form_refused",
                json!({"type": "form_refused", "generation": "g1", "form_id": "frm_2", "error": "cancel refused: form is closed"}),
            ),
            &away,
        )
        .unwrap();
        assert!(
            refused_cancel.summary.contains("refused the cancel"),
            "{}",
            refused_cancel.summary
        );
    }

    #[test]
    fn a_worker_s_answered_decision_wakes_as_an_fyi() {
        let decided = CoordinatorEvent::Decided {
            decision: "dec_9".into(),
            number: 194,
            question: "Deploy to dev3?".into(),
            answer: "Yes".into(),
            by: "Matt".into(),
        };
        let d = judgment(
            &ev(
                7,
                Some("t4"),
                "coordinator.decided",
                serde_json::to_value(&decided).unwrap(),
            ),
            &AwayState::default(),
        )
        .unwrap();
        assert_eq!(d.need, Need::Decided);
        assert_eq!(d.key, "decided:dec_9");
        assert_eq!(d.task, Some(TaskId::from("t4")));
        assert!(
            d.summary
                .starts_with("t4: FYI: Matt answered decision D-194"),
            "{}",
            d.summary
        );
        assert!(d.summary.contains("Question: Deploy to dev3?\nAnswer: Yes"));
    }

    #[test]
    fn the_user_s_answer_wakes_and_the_coordinator_s_own_records_do_not() {
        let away = AwayState::default();
        let answered = CoordinatorEvent::Answered {
            key: "storage".into(),
            decision: "dec_1".into(),
            answer: "SQLite".into(),
            by: "Matt".into(),
        };
        let a = judgment(
            &ev(
                5,
                None,
                "coordinator.answered",
                serde_json::to_value(&answered).unwrap(),
            ),
            &away,
        )
        .unwrap();
        assert_eq!(a.need, Need::Answered);
        assert_eq!(a.key, "answered:storage");
        assert_eq!(a.summary, "Matt answered your question storage: SQLite");
        let ended = CoordinatorEvent::TurnEnded {
            turn: None,
            end: Default::default(),
            usage: Default::default(),
        };
        assert_eq!(
            judgment(
                &ev(
                    6,
                    None,
                    "coordinator.turn_ended",
                    serde_json::to_value(&ended).unwrap()
                ),
                &away
            ),
            None
        );
    }
}
