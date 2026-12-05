//! How worker messages and answers change a task: the supervisor's rules,
//! as pure functions.

use std::collections::BTreeSet;

use quark_core::worker::WorkerMessage;
use quark_core::TaskEvent;
use quark_systems::TaskState;

/// The transitions one worker message asks for, in order. The supervisor
/// records them until the machine refuses one. A finished task's worker
/// changes nothing: a late `done` must not turn a cancel or a failure into
/// done (only a merge lands such a task).
pub fn message_transitions(
    state: TaskState,
    open_decisions: &BTreeSet<String>,
    message: &WorkerMessage,
) -> Vec<TaskEvent> {
    if state.is_finished() {
        return Vec::new();
    }
    let paused = matches!(state, TaskState::Blocked | TaskState::Paused);
    let mut events = Vec::new();
    match message {
        WorkerMessage::Report { state, note, .. } => match state.to_ascii_lowercase().as_str() {
            "blocked" => events.push(TaskEvent::Blocked {
                reason: note.clone(),
            }),
            "paused" => events.push(TaskEvent::Paused {
                reason: note.clone(),
            }),
            "failed" => events.push(TaskEvent::Failed {
                reason: note.clone(),
            }),
            _ if paused => events.push(TaskEvent::Resumed),
            _ => {}
        },
        WorkerMessage::Ask { key, question } => {
            if !open_decisions.contains(key) {
                if paused {
                    events.push(TaskEvent::Resumed);
                }
                events.push(TaskEvent::DecisionNeeded {
                    key: key.clone(),
                    question: question.clone(),
                });
            }
        }
        m @ WorkerMessage::Done { .. } => {
            if paused {
                events.push(TaskEvent::Resumed);
            }
            let prs = m.pull_requests();
            if prs.is_empty() {
                events.push(TaskEvent::Completed);
            }
            // One `InReview` per pull request, in order: the task keeps
            // every one, so a stack's lower ones are never lost.
            events.extend(prs.into_iter().map(|pr| TaskEvent::InReview {
                pull_request: Some(pr),
            }));
        }
        WorkerMessage::Learned { .. }
        | WorkerMessage::Artifact { .. }
        | WorkerMessage::Signal { .. } => {}
    }
    events
}

/// The transitions answering the open decision `key` records; `None` when
/// no such decision is open, which the supervisor refuses.
pub fn answer_transitions(open_decisions: &BTreeSet<String>, key: &str) -> Option<Vec<TaskEvent>> {
    if !open_decisions.contains(key) {
        return None;
    }
    // Recorded whatever the task's state, or the question stays open and
    // is asked again after every answer.
    Some(vec![TaskEvent::DecisionAnswered {
        key: key.to_string(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_done_with_a_stack_reports_every_pull_request_in_order() {
        let done = WorkerMessage::Done {
            summary: "stack".into(),
            pull_request: Some("https://github.com/o/r/pull/20".into()),
            more_pull_requests: vec!["https://github.com/o/r/pull/21".into()],
        };
        let events = message_transitions(TaskState::Running, &BTreeSet::new(), &done);
        assert_eq!(
            events,
            vec![
                TaskEvent::InReview {
                    pull_request: Some("https://github.com/o/r/pull/20".into())
                },
                TaskEvent::InReview {
                    pull_request: Some("https://github.com/o/r/pull/21".into())
                },
            ]
        );
        let plain = WorkerMessage::Done {
            summary: "report".into(),
            pull_request: None,
            more_pull_requests: vec![],
        };
        assert_eq!(
            message_transitions(TaskState::Running, &BTreeSet::new(), &plain),
            vec![TaskEvent::Completed]
        );
        // A late `done` from a cancelled or failed task's worker is not a
        // landing.
        for s in [TaskState::Cancelled, TaskState::Failed, TaskState::Done] {
            assert!(message_transitions(s, &BTreeSet::new(), &plain).is_empty());
            assert!(message_transitions(s, &BTreeSet::new(), &done).is_empty());
        }
    }
}
