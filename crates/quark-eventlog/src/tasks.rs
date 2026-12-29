//! Task state as a read model of the log, and the writer that keeps every
//! transition an event.
//!
//! [`TaskStates`] folds `task.transition` events through a
//! [`TaskMachine`] (the reference table by default). It is replay-safe: an
//! event at or below the position it has applied is skipped, so recovery is
//! just [`quark_core::replay`] from wherever it stopped.
//!
//! [`TaskLedger`] is the only way the native engine changes a task: it
//! checks the transition against the machine first, appends the event, and
//! only then updates the model. An illegal transition appends nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::task::ReferenceMachine;
use quark_core::{
    replay, Event, EventLog, HostId, NewEvent, ProjectId, ReadModel, Result, Seq, TaskEvent,
    TaskId, TaskMachine,
};
use quark_systems::TaskState;
use serde::{Deserialize, Serialize};

/// Events read per batch during replay.
const REPLAY_BATCH: usize = 512;

/// One task as the log says it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub project: ProjectId,
    pub task: TaskId,
    pub state: TaskState,
    pub title: Option<String>,
    /// The current worker's generation, from the last `Started`.
    pub generation: Option<String>,
    /// The newest pull request the task reported.
    pub pull_request: Option<String>,
    /// Every pull request the task reported, in the order reported: a
    /// stack's bottom one first. One task can open several.
    #[serde(default)]
    pub pull_requests: Vec<String>,
    /// Pull requests taken off the task. Its worker naming one again does
    /// not bring it back.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_pull_requests: BTreeSet<String>,
    /// Keys of decisions asked and not yet answered.
    pub open_decisions: BTreeSet<String>,
    /// The seq of the last transition applied.
    pub seq: Seq,
    /// Transitions in the log the machine refused (left the state alone).
    pub rejected: u32,
}

impl TaskRecord {
    fn new(project: ProjectId, task: TaskId) -> Self {
        Self {
            project,
            task,
            state: TaskState::Unknown,
            title: None,
            generation: None,
            pull_request: None,
            pull_requests: Vec::new(),
            removed_pull_requests: BTreeSet::new(),
            open_decisions: BTreeSet::new(),
            seq: Seq::ZERO,
            rejected: 0,
        }
    }

    fn absorb(&mut self, event: &TaskEvent) {
        match event {
            TaskEvent::Queued { title } => self.title = Some(title.clone()),
            TaskEvent::Started { generation } => self.generation = Some(generation.clone()),
            TaskEvent::DecisionNeeded { key, .. } => {
                self.open_decisions.insert(key.clone());
            }
            TaskEvent::DecisionAnswered { key } | TaskEvent::DecisionCancelled { key } => {
                self.open_decisions.remove(key);
            }
            TaskEvent::InReview {
                pull_request: Some(pr),
            }
            | TaskEvent::PullRequest { url: pr }
                if self.removed_pull_requests.contains(pr) => {}
            TaskEvent::PullRequestRemoved { url } => {
                self.pull_requests.retain(|p| p != url);
                if self.pull_request.as_ref() == Some(url) {
                    self.pull_request = self.pull_requests.last().cloned();
                }
                self.removed_pull_requests.insert(url.clone());
            }
            TaskEvent::InReview { pull_request } => {
                if let Some(pr) = pull_request {
                    if !self.pull_requests.contains(pr) {
                        self.pull_requests.push(pr.clone());
                    }
                }
                self.pull_request = pull_request.clone();
            }
            // Kept like a reviewed one; the first becomes the task's pull
            // request until a `done` or a later one names another.
            TaskEvent::PullRequest { url } => {
                if !self.pull_requests.contains(url) {
                    self.pull_requests.push(url.clone());
                }
                if self.pull_request.is_none() {
                    self.pull_request = Some(url.clone());
                }
            }
            // Cancelling withdraws the worker's questions: nobody answers
            // them, and a relaunch asks again whatever still matters.
            TaskEvent::Cancelled => self.open_decisions.clear(),
            _ => {}
        }
    }
}

type Key = (ProjectId, TaskId);

#[derive(Default)]
struct Inner {
    applied: Seq,
    tasks: BTreeMap<Key, TaskRecord>,
}

/// Every task's state, rebuilt from the log.
pub struct TaskStates<M = ReferenceMachine> {
    machine: M,
    inner: Mutex<Inner>,
}

impl Default for TaskStates<ReferenceMachine> {
    fn default() -> Self {
        Self::new(ReferenceMachine)
    }
}

impl<M: TaskMachine> TaskStates<M> {
    pub fn new(machine: M) -> Self {
        Self {
            machine,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn machine(&self) -> &M {
        &self.machine
    }

    /// The task, if the log has mentioned it.
    pub fn get(&self, project: &ProjectId, task: &TaskId) -> Option<TaskRecord> {
        self.lock()
            .tasks
            .get(&(project.clone(), task.clone()))
            .cloned()
    }

    /// The task's state; `Unknown` before its first event.
    pub fn state(&self, project: &ProjectId, task: &TaskId) -> TaskState {
        self.get(project, task)
            .map_or(TaskState::Unknown, |r| r.state)
    }

    /// Every task, ordered by project then task.
    pub fn all(&self) -> Vec<TaskRecord> {
        self.lock().tasks.values().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn apply_event(&self, event: &Event) {
        let mut inner = self.lock();
        if event.seq <= inner.applied {
            return;
        }
        inner.applied = event.seq;
        if event.kind.as_str() != kinds::TASK {
            return;
        }
        // A transition without a task has nothing to change.
        let Some(task) = event.task.clone() else {
            return;
        };
        let record = inner
            .tasks
            .entry((event.project.clone(), task.clone()))
            .or_insert_with(|| TaskRecord::new(event.project.clone(), task));
        let next = event
            .decode::<TaskEvent>()
            .and_then(|e| self.machine.apply(record.state, &e).map(|s| (s, e)));
        match next {
            Ok((state, e)) => {
                record.state = state;
                record.absorb(&e);
                record.seq = event.seq;
            }
            // The log is the truth even when it holds a transition this
            // machine refuses: keep replaying and count it.
            Err(_) => record.rejected += 1,
        }
    }
}

#[async_trait]
impl<M: TaskMachine> ReadModel for TaskStates<M> {
    async fn applied_through(&self) -> Result<Seq> {
        Ok(self.lock().applied)
    }

    async fn apply(&self, event: &Event) -> Result<()> {
        self.apply_event(event);
        Ok(())
    }

    async fn reset(&self) -> Result<()> {
        *self.lock() = Inner::default();
        Ok(())
    }
}

/// Changes tasks only through the log.
pub struct TaskLedger<M = ReferenceMachine> {
    log: Arc<dyn EventLog>,
    states: Arc<TaskStates<M>>,
    host: HostId,
    write: Arc<tokio::sync::Mutex<()>>,
}

impl<M> Clone for TaskLedger<M> {
    fn clone(&self) -> Self {
        Self {
            log: self.log.clone(),
            states: self.states.clone(),
            host: self.host.clone(),
            write: self.write.clone(),
        }
    }
}

impl TaskLedger<ReferenceMachine> {
    /// A ledger on the reference machine, recovered from `log`.
    pub async fn open(log: Arc<dyn EventLog>, host: HostId) -> Result<Self> {
        Self::with_machine(log, host, ReferenceMachine).await
    }
}

impl<M: TaskMachine + 'static> TaskLedger<M> {
    /// A ledger on `machine`, recovered by replaying `log`.
    pub async fn with_machine(log: Arc<dyn EventLog>, host: HostId, machine: M) -> Result<Self> {
        let states = Arc::new(TaskStates::new(machine));
        replay(log.as_ref(), states.as_ref(), REPLAY_BATCH).await?;
        Ok(Self {
            log,
            states,
            host,
            write: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    /// The read model this ledger keeps current.
    pub fn states(&self) -> Arc<TaskStates<M>> {
        self.states.clone()
    }

    /// Catch up with events other writers appended.
    pub async fn refresh(&self) -> Result<Seq> {
        replay(self.log.as_ref(), self.states.as_ref(), REPLAY_BATCH).await
    }

    /// Record `event` for `task`: refused with
    /// [`quark_core::CoreError::IllegalTransition`] (and nothing appended)
    /// when the machine does not allow it from the task's current state.
    pub async fn record(
        &self,
        project: ProjectId,
        task: TaskId,
        event: TaskEvent,
    ) -> Result<(Seq, TaskState)> {
        let _write = self.write.lock().await;
        self.refresh().await?;
        let current = self.states.state(&project, &task);
        let next = self.states.machine().apply(current, &event)?;
        let new = NewEvent::typed(self.host.clone(), project, Some(task), kinds::TASK, &event)?;
        let seq = self.log.append(new).await?;
        // Apply everything up to and including ours, in order.
        self.refresh().await?;
        debug_assert!(self.states.lock().applied >= seq);
        Ok((seq, next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::fake::MemoryEventLog;
    use quark_core::CoreError;

    fn ids() -> (ProjectId, TaskId) {
        (ProjectId::from("p"), TaskId::from("t1"))
    }

    #[tokio::test]
    async fn ledger_records_and_recovers() {
        let log = Arc::new(MemoryEventLog::new());
        let (p, t) = ids();
        let ledger = TaskLedger::open(log.clone(), HostId::from("h"))
            .await
            .unwrap();
        ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::Queued { title: "x".into() },
            )
            .await
            .unwrap();
        ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::Started {
                    generation: "g1".into(),
                },
            )
            .await
            .unwrap();
        let (_, s) = ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::DecisionNeeded {
                    key: "k".into(),
                    question: "?".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(s, TaskState::NeedsDecision);

        // A fresh ledger on the same log rebuilds the same state.
        let again = TaskLedger::open(log.clone(), HostId::from("h"))
            .await
            .unwrap();
        let r = again.states().get(&p, &t).unwrap();
        assert_eq!(r.state, TaskState::NeedsDecision);
        assert_eq!(r.title.as_deref(), Some("x"));
        assert_eq!(r.generation.as_deref(), Some("g1"));
        assert!(r.open_decisions.contains("k"));
        assert_eq!(r.seq, Seq(3));
    }

    #[tokio::test]
    async fn a_second_decision_stays_open_when_the_first_is_answered() {
        let log = Arc::new(MemoryEventLog::new());
        let (p, t) = ids();
        let ledger = TaskLedger::open(log, HostId::from("h")).await.unwrap();
        for e in [
            TaskEvent::Queued { title: "x".into() },
            TaskEvent::Started {
                generation: "g1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "form:a".into(),
                question: "?".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "form:b".into(),
                question: "?".into(),
            },
        ] {
            ledger.record(p.clone(), t.clone(), e).await.unwrap();
        }
        let r = ledger.states().get(&p, &t).unwrap();
        assert_eq!(r.state, TaskState::NeedsDecision);
        assert_eq!(r.open_decisions.len(), 2);
        let (_, s) = ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::DecisionAnswered {
                    key: "form:a".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(s, TaskState::Running);
        let r = ledger.states().get(&p, &t).unwrap();
        assert_eq!(
            r.open_decisions,
            ["form:b".to_string()].into_iter().collect::<BTreeSet<_>>()
        );
        // The other key is still answerable from Running.
        ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::DecisionAnswered {
                    key: "form:b".into(),
                },
            )
            .await
            .unwrap();
        assert!(ledger
            .states()
            .get(&p, &t)
            .unwrap()
            .open_decisions
            .is_empty());
    }

    #[tokio::test]
    async fn a_task_keeps_every_pull_request_it_reports() {
        let log = Arc::new(MemoryEventLog::new());
        let (p, t) = ids();
        let ledger = TaskLedger::open(log.clone(), HostId::from("h"))
            .await
            .unwrap();
        let pr = |n: u32| TaskEvent::InReview {
            pull_request: Some(format!("https://github.com/o/r/pull/{n}")),
        };
        for e in [
            TaskEvent::Queued { title: "x".into() },
            TaskEvent::Started {
                generation: "g1".into(),
            },
            pr(20),
            pr(21),
            pr(20),
        ] {
            ledger.record(p.clone(), t.clone(), e).await.unwrap();
        }
        let again = TaskLedger::open(log, HostId::from("h")).await.unwrap();
        let r = again.states().get(&p, &t).unwrap();
        assert_eq!(
            r.pull_requests,
            [
                "https://github.com/o/r/pull/20",
                "https://github.com/o/r/pull/21"
            ]
        );
        assert_eq!(
            r.pull_request.as_deref(),
            Some("https://github.com/o/r/pull/20")
        );
    }

    #[tokio::test]
    async fn cancelling_withdraws_open_questions() {
        let log = Arc::new(MemoryEventLog::new());
        let (p, t) = ids();
        let ledger = TaskLedger::open(log.clone(), HostId::from("h"))
            .await
            .unwrap();
        for e in [
            TaskEvent::Queued { title: "x".into() },
            TaskEvent::Started {
                generation: "g1".into(),
            },
            TaskEvent::DecisionNeeded {
                key: "k".into(),
                question: "?".into(),
            },
        ] {
            ledger.record(p.clone(), t.clone(), e).await.unwrap();
        }
        let (_, s) = ledger
            .record(p.clone(), t.clone(), TaskEvent::Cancelled)
            .await
            .unwrap();
        assert_eq!(s, TaskState::Cancelled);
        assert!(ledger
            .states()
            .get(&p, &t)
            .unwrap()
            .open_decisions
            .is_empty());
        // Replayed, the question stays withdrawn.
        let again = TaskLedger::open(log, HostId::from("h")).await.unwrap();
        let r = again.states().get(&p, &t).unwrap();
        assert_eq!(r.state, TaskState::Cancelled);
        assert!(r.open_decisions.is_empty());
    }

    #[tokio::test]
    async fn illegal_transition_appends_nothing() {
        let log = Arc::new(MemoryEventLog::new());
        let (p, t) = ids();
        let ledger = TaskLedger::open(log.clone(), HostId::from("h"))
            .await
            .unwrap();
        let err = ledger
            .record(p.clone(), t.clone(), TaskEvent::Completed)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::IllegalTransition(_)));
        assert!(log.events().is_empty());
        assert_eq!(ledger.states().state(&p, &t), TaskState::Unknown);
    }

    #[tokio::test]
    async fn replay_skips_applied_and_counts_refused() {
        let log = MemoryEventLog::new();
        let (p, t) = ids();
        let push = |e: &TaskEvent| {
            NewEvent::typed(
                HostId::from("h"),
                p.clone(),
                Some(t.clone()),
                kinds::TASK,
                e,
            )
            .unwrap()
        };
        log.append(push(&TaskEvent::Queued { title: "x".into() }))
            .await
            .unwrap();
        // Written by something that skipped the machine: refused on replay.
        log.append(push(&TaskEvent::Completed)).await.unwrap();
        log.append(NewEvent::new(
            HostId::from("h"),
            p.clone(),
            None,
            "worker.message",
            serde_json::json!({}),
        ))
        .await
        .unwrap();
        log.append(push(&TaskEvent::Started {
            generation: "g".into(),
        }))
        .await
        .unwrap();

        let states = TaskStates::default();
        assert_eq!(replay(&log, &states, 2).await.unwrap(), Seq(4));
        let r = states.get(&p, &t).unwrap();
        assert_eq!(r.state, TaskState::Running);
        assert_eq!(r.rejected, 1);

        // Applying an old event again changes nothing.
        let old = log.read(Seq::ZERO, 1).await.unwrap().remove(0);
        states.apply(&old).await.unwrap();
        assert_eq!(states.get(&p, &t).unwrap(), r);
    }
}
