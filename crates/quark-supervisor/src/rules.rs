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
///
/// `known` is every pull request the task already has. A report naming a
/// new one records it at once ([`TaskEvent::PullRequest`]); a `done` that
/// names none still goes to review on the ones the task has, so a pull
/// request reported mid-task is not marked done before it lands. `removed`
/// is what was taken off the task: the message naming one counts as not
/// naming it.
pub fn message_transitions(
    state: TaskState,
    open_decisions: &BTreeSet<String>,
    known: &[String],
    removed: &BTreeSet<String>,
    message: &WorkerMessage,
) -> Vec<TaskEvent> {
    if state.is_finished() {
        return Vec::new();
    }
    let paused = matches!(state, TaskState::Blocked | TaskState::Paused);
    let mut events = Vec::new();
    if let WorkerMessage::Report { state, note, .. } = message {
        match state.to_ascii_lowercase().as_str() {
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
        }
    }
    if let WorkerMessage::Report { pull_requests, .. }
    | WorkerMessage::PullRequest { pull_requests, .. } = message
    {
        for url in pull_requests {
            if !known.contains(url) && !removed.contains(url) {
                events.push(TaskEvent::PullRequest { url: url.clone() });
            }
        }
    }
    match message {
        WorkerMessage::Report { .. } | WorkerMessage::PullRequest { .. } => {}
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
            let mut prs = m.pull_requests();
            prs.retain(|pr| !removed.contains(pr));
            if prs.is_empty() {
                prs = known.to_vec();
            }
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
        | WorkerMessage::Review { .. }
        | WorkerMessage::Signal { .. }
        | WorkerMessage::PermissionAsked { .. }
        | WorkerMessage::PermissionReplied { .. }
        | WorkerMessage::FormAsked { .. }
        | WorkerMessage::FormReplied { .. }
        | WorkerMessage::FormCancelled { .. }
        | WorkerMessage::FormReplyFailed { .. } => {}
    }
    events
}

/// What a review task's message means: its review completes it, and so does
/// a `done` without one, which the review loop then reads as no review. It
/// owns no pull request, whatever it names. A question fails it: nobody is
/// there to answer.
pub fn review_transitions(state: TaskState, message: &WorkerMessage) -> Vec<TaskEvent> {
    if state.is_finished() {
        return Vec::new();
    }
    let failed = |reason: String| vec![TaskEvent::Failed { reason }];
    match message {
        WorkerMessage::Review { .. } | WorkerMessage::Done { .. } => vec![TaskEvent::Completed],
        WorkerMessage::Ask { question, .. } => failed(format!("the reviewer asked: {question}")),
        WorkerMessage::Report { state, note, .. }
            if matches!(state.to_ascii_lowercase().as_str(), "blocked" | "failed") =>
        {
            failed(note.clone())
        }
        _ => Vec::new(),
    }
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
        let events = message_transitions(
            TaskState::Running,
            &BTreeSet::new(),
            &[],
            &BTreeSet::new(),
            &done,
        );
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
            message_transitions(
                TaskState::Running,
                &BTreeSet::new(),
                &[],
                &BTreeSet::new(),
                &plain
            ),
            vec![TaskEvent::Completed]
        );
        // A late `done` from a cancelled or failed task's worker is not a
        // landing.
        for s in [TaskState::Cancelled, TaskState::Failed, TaskState::Done] {
            assert!(
                message_transitions(s, &BTreeSet::new(), &[], &BTreeSet::new(), &plain).is_empty()
            );
            assert!(
                message_transitions(s, &BTreeSet::new(), &[], &BTreeSet::new(), &done).is_empty()
            );
        }
    }

    #[test]
    fn a_pull_request_named_mid_task_is_recorded_and_kept_for_done() {
        let opened = WorkerMessage::Report {
            state: "working".into(),
            note: "opened https://github.com/o/r/pull/7".into(),
            key: None,
            pull_requests: vec!["https://github.com/o/r/pull/7".into()],
        };
        let pr7 = "https://github.com/o/r/pull/7".to_string();
        assert_eq!(
            message_transitions(
                TaskState::Running,
                &BTreeSet::new(),
                &[],
                &BTreeSet::new(),
                &opened
            ),
            vec![TaskEvent::PullRequest { url: pr7.clone() }]
        );
        // Named again: nothing new.
        assert!(message_transitions(
            TaskState::Running,
            &BTreeSet::new(),
            std::slice::from_ref(&pr7),
            &BTreeSet::new(),
            &opened
        )
        .is_empty());
        // A blocked report with one records both.
        let blocked = WorkerMessage::Report {
            state: "blocked".into(),
            note: "needs review".into(),
            key: None,
            pull_requests: vec![pr7.clone()],
        };
        assert_eq!(
            message_transitions(
                TaskState::Running,
                &BTreeSet::new(),
                &[],
                &BTreeSet::new(),
                &blocked
            ),
            vec![
                TaskEvent::Blocked {
                    reason: "needs review".into()
                },
                TaskEvent::PullRequest { url: pr7.clone() }
            ]
        );
        // A `done` naming none goes to review on the known one, not done.
        let plain = WorkerMessage::Done {
            summary: "merged it".into(),
            pull_request: None,
            more_pull_requests: vec![],
        };
        assert_eq!(
            message_transitions(
                TaskState::Running,
                &BTreeSet::new(),
                std::slice::from_ref(&pr7),
                &BTreeSet::new(),
                &plain
            ),
            vec![TaskEvent::InReview {
                pull_request: Some(pr7)
            }]
        );
    }

    #[test]
    fn a_removed_pull_request_named_again_counts_as_not_named() {
        let stray = "https://github.com/o/r/pull/226".to_string();
        let kept = "https://github.com/o/r/pull/7".to_string();
        let removed = BTreeSet::from([stray.clone()]);
        let done = |prs: Vec<String>| WorkerMessage::Done {
            summary: "x".into(),
            pull_request: prs.first().cloned(),
            more_pull_requests: prs.into_iter().skip(1).collect(),
        };
        let run = |known: &[String], m: &WorkerMessage| {
            message_transitions(TaskState::Running, &BTreeSet::new(), known, &removed, m)
        };
        let review = vec![TaskEvent::InReview {
            pull_request: Some(kept.clone()),
        }];
        assert_eq!(run(&[], &done(vec![stray.clone(), kept.clone()])), review);
        assert_eq!(run(&[kept], &done(vec![stray.clone()])), review);
        assert_eq!(run(&[], &done(vec![stray])), vec![TaskEvent::Completed]);
    }

    #[test]
    fn a_review_ends_its_task_and_records_no_pull_request() {
        let say = |m: &WorkerMessage| review_transitions(TaskState::Running, m);
        let named = WorkerMessage::Report {
            state: "working".into(),
            note: String::new(),
            key: None,
            pull_requests: vec!["https://github.com/o/r/pull/7".into()],
        };
        assert!(say(&named).is_empty());
        let review = WorkerMessage::Review {
            summary: "Fine.".into(),
            features: Vec::new(),
            findings: Vec::new(),
        };
        assert_eq!(say(&review), [TaskEvent::Completed]);
        assert!(review_transitions(TaskState::Cancelled, &review).is_empty());
        let ask = WorkerMessage::Ask {
            key: "k".into(),
            question: "Which?".into(),
        };
        assert!(matches!(&say(&ask)[..], [TaskEvent::Failed { .. }]));
    }
}
