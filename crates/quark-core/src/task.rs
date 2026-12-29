//! The task state machine: a pure function from state and event to state.

use quark_systems::TaskState;
use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

/// A neutral lifecycle event for one task, carried as the payload of a
/// [`crate::event::kinds::TASK`] event. Every state change is one of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    /// The task was created and waits for dispatch.
    Queued { title: String },
    /// A worker started (or restarted) on the task.
    Started { generation: String },
    /// The worker asked a question only a person can answer.
    DecisionNeeded { key: String, question: String },
    /// A person answered an open decision.
    DecisionAnswered { key: String },
    /// An open decision closed without an answer: cancelled by the
    /// person, or its generation ended. Not an answer.
    DecisionCancelled { key: String },
    /// Firstmate-style `blocked`: the coordinator must act.
    Blocked { reason: String },
    /// A bounded external wait expected to clear on its own.
    Paused { reason: String },
    /// Work resumed after a block or pause.
    Resumed,
    /// A pull request or ready branch is up for review.
    InReview { pull_request: Option<String> },
    /// The worker named a pull request it opened or is working on before
    /// it finished, such as `working: opened https://.../pull/12`. The task
    /// keeps it and the state does not change.
    PullRequest { url: String },
    /// Someone took a pull request off the task: it was never the task's,
    /// or does not exist. The task drops it, ignores it from then on, and
    /// the state does not change.
    PullRequestRemoved { url: String },
    /// The work landed (merged, or the report was delivered). A merge
    /// lands a failed or cancelled task too: its pull request outlived it,
    /// and the forge says the work is in.
    Completed,
    /// The work failed; the worktree is kept.
    Failed { reason: String },
    /// A person or the coordinator stopped the task.
    Cancelled,
}

/// Turns a task's state and one of its events into the next state.
///
/// `apply` must be pure and deterministic so replaying the log rebuilds the
/// same state; illegal transitions are [`CoreError::IllegalTransition`] and
/// leave the caller's state unchanged.
pub trait TaskMachine: Send + Sync {
    fn apply(&self, state: TaskState, event: &TaskEvent) -> Result<TaskState>;
}

/// The reference transition table. Implementations may be stricter but not
/// looser; `quark-eventlog` is expected to reuse this one.
///
/// | From | Event | To |
/// |---|---|---|
/// | `Unknown` | `Queued` | `Queued` |
/// | `Queued`, `Running`, `Blocked`, `Paused`, `Failed`, `Cancelled`, `InReview` | `Started` | `Running` |
/// | `Running` | `DecisionNeeded` | `NeedsDecision` |
/// | `NeedsDecision` | `DecisionNeeded` | `NeedsDecision` (a second question while one is open: the record keeps every open key, so answering one leaves the other open) |
/// | `InReview` | `DecisionNeeded` | `InReview` (a question in review: the coordinator is woken, the task stays in review) |
/// | `NeedsDecision` | `DecisionAnswered` | `Running` |
/// | `NeedsDecision` | `DecisionCancelled` | `Running` |
/// | any other | `DecisionAnswered` / `DecisionCancelled` | unchanged (the worker moved on) |
/// | `Running`, `NeedsDecision` | `Blocked` / `Paused` | `Blocked` / `Paused` |
/// | `Blocked`, `Paused` | `Resumed` | `Running` |
/// | `Running`, `NeedsDecision`, `InReview` | `InReview` | `InReview` (a later pull request) |
/// | any but `Unknown`, `Done`, `Failed`, `Cancelled` | `PullRequest` | unchanged |
/// | any but `Unknown` | `PullRequestRemoved` | unchanged |
/// | `InReview` | `Completed` | `Done` |
/// | `Running`, `NeedsDecision` | `Completed` | `Done` (reports, local-only) |
/// | `Blocked`, `Paused`, `Failed`, `Cancelled` | `Completed` | `Done` (its pull request merged anyway) |
/// | any but `Done`, `Failed`, `Cancelled` | `Failed` | `Failed` |
/// | any but `Done`, `Failed`, `Cancelled` | `Cancelled` | `Cancelled` |
#[derive(Debug, Clone, Copy, Default)]
pub struct ReferenceMachine;

impl TaskMachine for ReferenceMachine {
    fn apply(&self, state: TaskState, event: &TaskEvent) -> Result<TaskState> {
        use TaskState as S;
        // Nothing fails or is cancelled once it ended; a deliberate cancel
        // stays a cancel, not a failure, whatever its worker does after.
        let ended = matches!(state, S::Done | S::Failed | S::Cancelled);
        let next = match (state, event) {
            (S::Unknown, TaskEvent::Queued { .. }) => Some(S::Queued),
            (
                // `Done` restarts too: a message or relaunch to a finished
                // task whose worktree is still there starts its worker
                // again. A merged task's worktree is gone or its work has
                // landed, and the supervisor refuses those before this.
                S::Queued
                | S::Running
                | S::Blocked
                | S::Paused
                | S::Failed
                | S::Cancelled
                | S::InReview
                | S::Done,
                TaskEvent::Started { .. },
            ) => Some(S::Running),
            (S::Running, TaskEvent::DecisionNeeded { .. }) => Some(S::NeedsDecision),
            // A second question while one is open: stay waiting. The
            // record's `open_decisions` keeps both keys, so answering
            // (or cancelling) one still leaves the other answerable.
            (S::NeedsDecision, TaskEvent::DecisionNeeded { .. }) => Some(S::NeedsDecision),
            // A form in review is asked in place: the task stays in
            // review, and answering or cancelling it keeps it there.
            (S::InReview, TaskEvent::DecisionNeeded { .. }) => Some(S::InReview),
            (S::NeedsDecision, TaskEvent::DecisionAnswered { .. }) => Some(S::Running),
            (S::NeedsDecision, TaskEvent::DecisionCancelled { .. }) => Some(S::Running),
            // A question the worker asked before it blocked, paused or
            // finished is still answered: it closes, the state stays.
            (s, TaskEvent::DecisionAnswered { .. }) => Some(s),
            (s, TaskEvent::DecisionCancelled { .. }) => Some(s),
            (S::Running | S::NeedsDecision, TaskEvent::Blocked { .. }) => Some(S::Blocked),
            (S::Running | S::NeedsDecision, TaskEvent::Paused { .. }) => Some(S::Paused),
            (S::Blocked | S::Paused, TaskEvent::Resumed) => Some(S::Running),
            // A worker can finish without waiting for its question.
            // A worker in review that opens another pull request reports
            // it too; refusing it would lose that pull request.
            (S::Running | S::NeedsDecision | S::InReview, TaskEvent::InReview { .. }) => {
                Some(S::InReview)
            }
            (s, TaskEvent::PullRequest { .. }) if !ended && s != S::Unknown => Some(s),
            (s, TaskEvent::PullRequestRemoved { .. }) if s != S::Unknown => Some(s),
            (S::InReview | S::Running | S::NeedsDecision, TaskEvent::Completed) => Some(S::Done),
            // A pull request outlives its task: merged after the task
            // failed, was cancelled or stopped, the work still landed.
            // Workers' own messages never complete a finished task (see
            // `quark_supervisor::rules`); only a merge does.
            (S::Blocked | S::Paused | S::Failed | S::Cancelled, TaskEvent::Completed) => {
                Some(S::Done)
            }
            (_, TaskEvent::Failed { .. }) if !ended => Some(S::Failed),
            (_, TaskEvent::Cancelled) if !ended => Some(S::Cancelled),
            _ => None,
        };
        next.ok_or_else(|| CoreError::IllegalTransition(format!("{} on {event:?}", state.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[TaskEvent]) -> Result<TaskState> {
        events
            .iter()
            .try_fold(TaskState::Unknown, |s, e| ReferenceMachine.apply(s, e))
    }

    #[test]
    fn a_pull_request_named_mid_task_keeps_the_state() {
        let pr = TaskEvent::PullRequest {
            url: "https://github.com/o/r/pull/1".into(),
        };
        for s in [
            TaskState::Queued,
            TaskState::Running,
            TaskState::NeedsDecision,
            TaskState::Blocked,
            TaskState::Paused,
            TaskState::InReview,
        ] {
            assert_eq!(ReferenceMachine.apply(s, &pr).unwrap(), s);
        }
        for s in [
            TaskState::Unknown,
            TaskState::Done,
            TaskState::Failed,
            TaskState::Cancelled,
        ] {
            assert!(ReferenceMachine.apply(s, &pr).is_err());
        }
    }

    #[test]
    fn ship_task_happy_path() {
        let s = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "k".into(),
                question: "q".into(),
            },
            TaskEvent::DecisionAnswered { key: "k".into() },
            TaskEvent::InReview { pull_request: None },
            TaskEvent::Completed,
        ]);
        assert_eq!(s, Ok(TaskState::Done));
    }

    #[test]
    fn relaunch_after_failure() {
        let s = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::Failed {
                reason: "crash".into(),
            },
            TaskEvent::Started {
                generation: "2".into(),
            },
        ]);
        assert_eq!(s, Ok(TaskState::Running));
    }

    #[test]
    fn done_is_terminal_except_for_a_restart() {
        let err = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::Completed,
            TaskEvent::Cancelled,
        ]);
        assert!(matches!(err, Err(CoreError::IllegalTransition(_))));
        // A message or relaunch starts a finished task's worker again.
        let s = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::Completed,
            TaskEvent::Started {
                generation: "2".into(),
            },
        ]);
        assert_eq!(s, Ok(TaskState::Running));
    }

    #[test]
    fn an_answer_after_the_worker_moved_on_keeps_the_state() {
        let asked = [
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "k".into(),
                question: "q".into(),
            },
            TaskEvent::Blocked {
                reason: "polling".into(),
            },
        ];
        let answered = TaskEvent::DecisionAnswered { key: "k".into() };
        let s = run(&[&asked[..], std::slice::from_ref(&answered)].concat());
        assert_eq!(s, Ok(TaskState::Blocked));
        let s = run(&[
            &asked[..],
            &[TaskEvent::Resumed, TaskEvent::Completed, answered],
        ]
        .concat());
        assert_eq!(s, Ok(TaskState::Done));
    }

    #[test]
    fn a_second_pull_request_keeps_the_task_in_review() {
        let pr = |n: &str| TaskEvent::InReview {
            pull_request: Some(format!("https://github.com/o/r/pull/{n}")),
        };
        let s = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            pr("1"),
            pr("2"),
        ]);
        assert_eq!(s, Ok(TaskState::InReview));
    }

    #[test]
    fn a_cancel_is_not_a_failure() {
        let started = [
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
        ];
        let cancelled = [&started[..], &[TaskEvent::Cancelled]].concat();
        assert_eq!(run(&cancelled), Ok(TaskState::Cancelled));
        let late_failure = TaskEvent::Failed {
            reason: "exited".into(),
        };
        assert!(run(&[&cancelled[..], std::slice::from_ref(&late_failure)].concat()).is_err());
        // Relaunched after the cancel, then cancelled again.
        let again = [
            &cancelled[..],
            &[
                TaskEvent::Started {
                    generation: "2".into(),
                },
                TaskEvent::Cancelled,
            ],
        ]
        .concat();
        assert_eq!(run(&again), Ok(TaskState::Cancelled));
    }

    #[test]
    fn a_merge_lands_a_cancelled_or_failed_task() {
        let started = [
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::InReview {
                pull_request: Some("https://github.com/o/r/pull/1".into()),
            },
        ];
        for end in [
            TaskEvent::Cancelled,
            TaskEvent::Failed {
                reason: "crash".into(),
            },
        ] {
            let s = run(&[&started[..], &[end, TaskEvent::Completed]].concat());
            assert_eq!(s, Ok(TaskState::Done));
        }
        // Done stays done.
        let twice = run(&[&started[..], &[TaskEvent::Completed, TaskEvent::Completed]].concat());
        assert!(twice.is_err());
    }

    #[test]
    fn a_question_in_review_stays_in_review_and_closes_without_moving() {
        let asked = run(&[
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::InReview { pull_request: None },
            TaskEvent::DecisionNeeded {
                key: "k".into(),
                question: "q".into(),
            },
        ]);
        assert_eq!(asked, Ok(TaskState::InReview));
        for close in [
            TaskEvent::DecisionAnswered { key: "k".into() },
            TaskEvent::DecisionCancelled { key: "k".into() },
        ] {
            assert_eq!(
                ReferenceMachine.apply(TaskState::InReview, &close),
                Ok(TaskState::InReview)
            );
        }
        assert_eq!(
            ReferenceMachine.apply(
                TaskState::NeedsDecision,
                &TaskEvent::DecisionCancelled { key: "k".into() }
            ),
            Ok(TaskState::Running)
        );
    }

    #[test]
    fn a_second_question_keeps_needs_decision_and_answering_one_leaves_the_other() {
        let asked = [
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "form:a".into(),
                question: "a?".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "form:b".into(),
                question: "b?".into(),
            },
        ];
        assert_eq!(run(&asked), Ok(TaskState::NeedsDecision));
        // Answering one moves to Running as before; the record still
        // holds the other key, so its answer (or cancel) is accepted
        // from Running by the unchanged catch-all rows.
        let one_answered = [
            &asked[..],
            &[TaskEvent::DecisionAnswered {
                key: "form:a".into(),
            }],
        ]
        .concat();
        assert_eq!(run(&one_answered), Ok(TaskState::Running));
        for close in [
            TaskEvent::DecisionAnswered {
                key: "form:b".into(),
            },
            TaskEvent::DecisionCancelled {
                key: "form:b".into(),
            },
        ] {
            assert_eq!(
                run(&[&one_answered[..], std::slice::from_ref(&close)].concat()),
                Ok(TaskState::Running)
            );
        }
    }

    #[test]
    fn a_worker_can_finish_with_its_question_open() {
        let asked = [
            TaskEvent::Queued { title: "t".into() },
            TaskEvent::Started {
                generation: "1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "k".into(),
                question: "q".into(),
            },
        ];
        let done = run(&[&asked[..], &[TaskEvent::Completed]].concat());
        assert_eq!(done, Ok(TaskState::Done));
        let review = run(&[&asked[..], &[TaskEvent::InReview { pull_request: None }]].concat());
        assert_eq!(review, Ok(TaskState::InReview));
    }
}
