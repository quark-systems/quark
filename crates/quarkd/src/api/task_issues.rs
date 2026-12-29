//! Keeps the issue a task works on in step with the task.
//!
//! `start_task` with an `issue` links the task to it. While the task runs
//! its issue is claimed (`in_progress`); when the task is done its issue is
//! closed with where the work landed, even if an open issue still blocks
//! it. An issue with open children waits for them, since their work is part
//! of it, and closes once the last one has. When the task is cancelled the
//! issue goes back to `open`. A failed task keeps its claim, since it may be
//! relaunched. [`reconcile`] is idempotent and runs after task changes and
//! on a timer.

use std::collections::HashSet;
use std::time::Duration;

use quark_systems::{EventType, TaskState};
use tokio::sync::broadcast::error::RecvError;

use super::{db, AppState};
use crate::issues::IssueError;
use crate::store::TaskIssueLink;
use quark_systems::IssuePatch;

/// How long a burst of changes settles before a reconcile.
const DEBOUNCE: Duration = Duration::from_millis(500);

/// How often every Project is reconciled even when nothing announced a
/// change.
const SWEEP: Duration = Duration::from_secs(5 * 60);

/// Starts the loop: reconciles every Project now, after task changes, and
/// every few minutes.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = state.store.subscribe();
        let mut sweep = tokio::time::interval(SWEEP);
        let mut due: HashSet<String> = HashSet::new();
        let mut settle: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                _ = sweep.tick() => {
                    due.extend(state.store.list_projects().unwrap_or_default().into_iter().map(|p| p.id));
                    settle.get_or_insert_with(tokio::time::Instant::now);
                }
                ev = rx.recv() => match ev {
                    Ok(ev) if wakes(ev.event_type) => {
                        if let Some(pid) = ev.project_id {
                            due.insert(pid);
                            settle = Some(tokio::time::Instant::now() + DEBOUNCE);
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        due.extend(state.store.list_projects().unwrap_or_default().into_iter().map(|p| p.id));
                        settle = Some(tokio::time::Instant::now() + DEBOUNCE);
                    }
                    Err(RecvError::Closed) => return,
                },
                _ = async {
                    match settle {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    settle = None;
                    for pid in std::mem::take(&mut due) {
                        if let Err(e) = reconcile(&state, &pid).await {
                            tracing::info!(project = %pid, error = %e, "keeping task issues in step failed");
                        }
                    }
                }
            }
        }
    })
}

fn wakes(t: EventType) -> bool {
    matches!(t, EventType::TaskCreated | EventType::TaskStateChanged)
}

/// What a link calls for, given the task's state and the issue's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing yet.
    Wait,
    /// Set the issue's status, then record the link's new state.
    Status(&'static str, &'static str),
    /// Close the issue with this reason; the link is closed.
    Close(String),
    /// Record the link's new state; the issue needs no change.
    Record(&'static str),
}

/// The step for `link`, whose issue's status is `status`.
pub fn step(link: &TaskIssueLink, status: &str) -> Step {
    let Some(task) = link.task_state else {
        return Step::Wait;
    };
    match task {
        TaskState::Done if status == "closed" => Step::Record("closed"),
        TaskState::Done => Step::Close(match &link.pull_request_url {
            Some(pr) => format!("Landed in {pr}"),
            None => format!(
                "Done in Quark task {}",
                link.task_title.as_deref().unwrap_or(&link.engine_id)
            ),
        }),
        TaskState::Cancelled if status == "in_progress" => Step::Status("open", "released"),
        TaskState::Cancelled => Step::Record("released"),
        // It may be relaunched: keep the claim.
        TaskState::Failed | TaskState::Unknown => Step::Wait,
        _ if link.state == "claimed" => Step::Wait,
        _ if status == "closed" || status == "in_progress" => Step::Record("claimed"),
        _ => Step::Status("in_progress", "claimed"),
    }
}

/// Brings one Project's linked issues in line with their tasks. Does
/// nothing when the Project has nowhere to keep issues yet.
pub async fn reconcile(state: &AppState, project_id: &str) -> Result<(), IssueError> {
    let links = {
        let pid = project_id.to_string();
        db(state, move |s| s.open_task_issues(&pid))
            .await
            .map_err(|e| IssueError::Invalid(e.message().to_string()))?
    };
    let issues = super::beads::issues(state);
    let provider = issues.provider(project_id);
    let by = issues.engine(project_id);
    for link in links {
        if link.task_state.is_none() {
            continue;
        }
        let status = match provider.status(&link.issue_id).await {
            Err(IssueError::Missing(_)) => return Ok(()),
            Err(IssueError::NotFound(_)) => {
                tracing::info!(project = %project_id, issue = %link.issue_id, "a task's issue is not in the tracker; letting it go");
                record(state, project_id, &link.engine_id, "released").await;
                continue;
            }
            r => r?,
        };
        let new_state = match step(&link, &status) {
            Step::Wait => continue,
            Step::Record(s) => s,
            Step::Status(to, s) => {
                let patch = IssuePatch {
                    status: Some(to.to_string()),
                    ..Default::default()
                };
                let r = provider.update(&link.issue_id, &patch, &by).await;
                if !applied(project_id, &link.issue_id, r)? {
                    continue;
                }
                s
            }
            Step::Close(reason) => {
                let children = provider.open_children(&link.issue_id).await?;
                if !children.is_empty() {
                    tracing::debug!(project = %project_id, issue = %link.issue_id, open = children.len(), "a done task's issue waits for its open children");
                    continue;
                }
                // The task is done (its PR landed), so the issue closes even
                // if another open issue still blocks it.
                let patch = IssuePatch {
                    close: Some(reason),
                    ..Default::default()
                };
                let r = provider.update(&link.issue_id, &patch, &by).await;
                if !applied(project_id, &link.issue_id, r)? {
                    continue;
                }
                "closed"
            }
        };
        record(state, project_id, &link.engine_id, new_state).await;
    }
    Ok(())
}

/// Whether a change to one issue went through. A refusal from the tracker
/// about that issue is logged and skipped, so it does not hold up the
/// Project's other issues; it is tried again on the next reconcile.
fn applied(
    project_id: &str,
    issue_id: &str,
    r: Result<(), IssueError>,
) -> Result<bool, IssueError> {
    match r {
        Ok(()) => Ok(true),
        Err(e @ IssueError::Failed(_)) => {
            tracing::info!(project = %project_id, issue = %issue_id, error = %e, "keeping a task issue in step failed");
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

async fn record(state: &AppState, project_id: &str, engine_id: &str, to: &'static str) {
    let (pid, eid) = (project_id.to_string(), engine_id.to_string());
    if let Err(e) = db(state, move |s| s.set_task_issue_state(&pid, &eid, to)).await {
        tracing::warn!(project = %project_id, error = %e.message(), "recording a task issue failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(task: Option<TaskState>, state: &str) -> TaskIssueLink {
        TaskIssueLink {
            engine_id: "t1".into(),
            issue_id: "qk-1".into(),
            state: state.into(),
            task_state: task,
            task_id: None,
            task_title: Some("Fix it".into()),
            pull_request_url: None,
        }
    }

    #[test]
    fn a_running_task_claims_its_issue_once() {
        assert_eq!(step(&link(None, "linked"), "open"), Step::Wait);
        assert_eq!(
            step(&link(Some(TaskState::Running), "linked"), "open"),
            Step::Status("in_progress", "claimed")
        );
        assert_eq!(
            step(&link(Some(TaskState::Queued), "linked"), "in_progress"),
            Step::Record("claimed")
        );
        assert_eq!(
            step(&link(Some(TaskState::InReview), "claimed"), "in_progress"),
            Step::Wait
        );
    }

    #[test]
    fn done_closes_and_cancelled_gives_back() {
        let mut l = link(Some(TaskState::Done), "claimed");
        assert_eq!(
            step(&l, "in_progress"),
            Step::Close("Done in Quark task Fix it".into())
        );
        l.pull_request_url = Some("https://github.com/o/r/pull/7".into());
        assert_eq!(
            step(&l, "in_progress"),
            Step::Close("Landed in https://github.com/o/r/pull/7".into())
        );
        assert_eq!(step(&l, "closed"), Step::Record("closed"));
        let c = link(Some(TaskState::Cancelled), "claimed");
        assert_eq!(step(&c, "in_progress"), Step::Status("open", "released"));
        assert_eq!(step(&c, "open"), Step::Record("released"));
        assert_eq!(
            step(&link(Some(TaskState::Failed), "claimed"), "in_progress"),
            Step::Wait
        );
    }
}
