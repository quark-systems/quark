//! Records worker messages in the event log.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::worker::{Transport, WorkerEnvelope, WorkerMessage, WorkerProtocol};
use quark_core::{CoreError, EventId, EventLog, HostId, NewEvent, ProjectId, Result, TaskId};

use crate::artifacts::{ArtifactRequest, ArtifactSink};
use crate::memory::ProjectMemory;

/// Counter making every pending form answer and cancel id unique
/// within its generation's clock value, so a refused one can be
/// dropped by id without dropping a newer one for the same form.
static NEXT_ANSWER_ID: AtomicU64 = AtomicU64::new(1);

/// SHA-256 hex of a worker access token. Only the hash is ever stored;
/// the token itself travels only in the worker's environment.
pub fn hash_token(token: &str) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(token.as_bytes()))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time equality for hash strings.
pub fn token_matches(token: &str, expected_hash: &str) -> bool {
    let got = hash_token(token);
    // No early exit on a mismatch; the length difference is folded in.
    let mut diff = (got.len() ^ expected_hash.len()) as u8;
    for (a, b) in got.bytes().zip(expected_hash.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Who is talking: a task and the generation of the worker on it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkerIdentity {
    pub task: TaskId,
    pub generation: String,
    /// The access token, for HTTP transports. `None` for the status-file
    /// transport (`file`) and for pre-token generations.
    pub token: Option<String>,
    /// True for the status-file transport, read by quarkd itself from a
    /// private directory: no token needed there.
    pub file: bool,
}

impl WorkerIdentity {
    pub fn new(task: impl Into<TaskId>, generation: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            generation: generation.into(),
            token: None,
            file: false,
        }
    }
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }
    pub fn via_file(mut self) -> Self {
        self.file = true;
        self
    }

    /// The envelope for `message` arriving on `via`.
    pub fn envelope(&self, via: Transport, message: WorkerMessage) -> WorkerEnvelope {
        WorkerEnvelope {
            task: self.task.clone(),
            generation: self.generation.clone(),
            via,
            message,
            file: None,
        }
    }
}

/// What the recorder needs to know about a live task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub project: ProjectId,
    /// The current worker's generation; messages from any other are refused.
    pub generation: String,
    /// SHA-256 hex of the generation's access token, or `None` for a
    /// generation launched before tokens existed. Such a legacy generation
    /// is accepted by generation id alone, only while it is current.
    pub token_hash: Option<String>,
    /// The harness manifest's `hooks.events`: harness hook name to neutral
    /// signal (`busy`, `turn_end`, `report`).
    pub hook_events: BTreeMap<String, String>,
}

/// Looks up the task a message names. quarkd implements it from its task
/// store (later the event log's read model); [`MemoryTasks`] is the fake.
#[async_trait]
pub trait TaskDirectory: Send + Sync {
    /// The task's binding, or `None` when no such task exists.
    async fn binding(&self, task: &TaskId) -> Result<Option<Binding>>;
}

/// An in-memory [`TaskDirectory`].
#[derive(Debug, Clone, Default)]
pub struct MemoryTasks {
    inner: Arc<Mutex<HashMap<TaskId, Binding>>>,
}

impl MemoryTasks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a task or replaces its binding (a relaunch).
    pub fn bind(&self, task: impl Into<TaskId>, binding: Binding) {
        self.inner.lock().unwrap().insert(task.into(), binding);
    }

    pub fn unbind(&self, task: &TaskId) {
        self.inner.lock().unwrap().remove(task);
    }
}

#[async_trait]
impl TaskDirectory for MemoryTasks {
    async fn binding(&self, task: &TaskId) -> Result<Option<Binding>> {
        Ok(self.inner.lock().unwrap().get(task).cloned())
    }
}

/// How long a message from a generation not yet bound to its task waits
/// for its launch to be recorded.
pub const LAUNCH_GRACE: Duration = Duration::from_secs(5);

/// The [`WorkerProtocol`] every transport feeds.
///
/// `receive` appends a `worker.message` event and only then answers, so an
/// `Ok` means the message is in the log. A message for an unknown task is
/// refused with [`CoreError::NotFound`] and not recorded (there is no
/// Project to file it under). A message from a replaced generation is
/// recorded, then answered with [`CoreError::Refused`].
pub struct Recorder {
    log: Arc<dyn EventLog>,
    tasks: Arc<dyn TaskDirectory>,
    host: HostId,
    memory: Option<Arc<dyn ProjectMemory>>,
    artifacts: Option<Arc<dyn ArtifactSink>>,
    /// Answers a person gave a harness permission request, waiting for
    /// the harness's plugin to pick one up and reply to its own
    /// permission prompt: `(task, generation, request id)` to `once`,
    /// `always` or `reject`. One entry answers one request.
    pending_permission_answers: Mutex<HashMap<(TaskId, String, String), String>>,
    /// Form answers waiting for the plugin to reply through the harness
    /// API, keyed by `(task, generation, form id)`: each carries its own
    /// id, so a refused one is dropped by id and a later one for the
    /// same form is tried afresh.
    #[allow(clippy::type_complexity)]
    pending_form_answers: Mutex<HashMap<(TaskId, String, String), (String, serde_json::Value)>>,
    /// Form cancels waiting for the plugin to cancel through the
    /// harness API, keyed by `(task, generation, form id)`: each
    /// carries its own id, so a refused one is dropped by id and a
    /// later one for the same form is tried afresh.
    pending_form_cancels: Mutex<HashMap<(TaskId, String, String), String>>,
}

impl Recorder {
    pub fn new(log: Arc<dyn EventLog>, tasks: Arc<dyn TaskDirectory>, host: HostId) -> Self {
        Self {
            log,
            tasks,
            host,
            memory: None,
            artifacts: None,
            pending_permission_answers: Mutex::new(HashMap::new()),
            pending_form_answers: Mutex::new(HashMap::new()),
            pending_form_cancels: Mutex::new(HashMap::new()),
        }
    }

    /// Stash `decision` for the plugin of `generation` to pick up for the
    /// permission request `request_id`, replacing any earlier answer for
    /// that one request.
    pub fn set_permission_answer(
        &self,
        task: &TaskId,
        generation: &str,
        request_id: &str,
        decision: &str,
    ) {
        self.pending_permission_answers.lock().unwrap().insert(
            (task.clone(), generation.to_string(), request_id.to_string()),
            decision.to_string(),
        );
    }

    /// The answer waiting for `(task, generation, request_id)`, if any.
    /// Not consumed: the plugin reads it, replies to the harness, and the
    /// harness's own reply event clears it.
    pub fn permission_answer(
        &self,
        task: &TaskId,
        generation: &str,
        request_id: &str,
    ) -> Option<String> {
        self.pending_permission_answers
            .lock()
            .unwrap()
            .get(&(task.clone(), generation.to_string(), request_id.to_string()))
            .cloned()
    }

    /// Drop the answer waiting for one request, once it has been answered.
    pub fn clear_permission_answer(&self, task: &TaskId, generation: &str, request_id: &str) {
        self.pending_permission_answers.lock().unwrap().remove(&(
            task.clone(),
            generation.to_string(),
            request_id.to_string(),
        ));
    }

    /// Stash `answer` for the plugin of `generation` to reply to form
    /// `form_id` with, replacing any earlier answer for that form.
    pub fn set_form_answer(
        &self,
        task: &TaskId,
        generation: &str,
        form_id: &str,
        answer: serde_json::Value,
    ) -> String {
        let id = format!(
            "{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            NEXT_ANSWER_ID.fetch_add(1, Ordering::Relaxed)
        );
        self.pending_form_answers.lock().unwrap().insert(
            (task.clone(), generation.to_string(), form_id.to_string()),
            (id.clone(), answer),
        );
        id
    }

    pub fn form_answer(
        &self,
        task: &TaskId,
        generation: &str,
        form_id: &str,
    ) -> Option<(String, serde_json::Value)> {
        self.pending_form_answers
            .lock()
            .unwrap()
            .get(&(task.clone(), generation.to_string(), form_id.to_string()))
            .cloned()
    }

    pub fn clear_form_answer(&self, task: &TaskId, generation: &str, form_id: &str) {
        self.pending_form_answers.lock().unwrap().remove(&(
            task.clone(),
            generation.to_string(),
            form_id.to_string(),
        ));
    }

    /// Ask the plugin to cancel form `form_id` through the harness API.
    pub fn set_form_cancel(&self, task: &TaskId, generation: &str, form_id: &str) -> String {
        let id = format!(
            "{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            NEXT_ANSWER_ID.fetch_add(1, Ordering::Relaxed)
        );
        self.pending_form_cancels.lock().unwrap().insert(
            (task.clone(), generation.to_string(), form_id.to_string()),
            id.clone(),
        );
        id
    }

    pub fn form_cancel_requested(
        &self,
        task: &TaskId,
        generation: &str,
        form_id: &str,
    ) -> Option<String> {
        self.pending_form_cancels
            .lock()
            .unwrap()
            .get(&(task.clone(), generation.to_string(), form_id.to_string()))
            .cloned()
    }

    pub fn clear_form_cancel(&self, task: &TaskId, generation: &str, form_id: &str) {
        self.pending_form_cancels.lock().unwrap().remove(&(
            task.clone(),
            generation.to_string(),
            form_id.to_string(),
        ));
    }

    /// Drop a pending answer by its id only: a stale failure for an
    /// older answer must not drop a newer one.
    pub fn clear_form_answer_by_id(
        &self,
        task: &TaskId,
        generation: &str,
        form_id: &str,
        answer_id: &str,
    ) {
        let mut m = self.pending_form_answers.lock().unwrap();
        if m.get(&(task.clone(), generation.to_string(), form_id.to_string()))
            .is_some_and(|(id, _)| id == answer_id)
        {
            m.remove(&(task.clone(), generation.to_string(), form_id.to_string()));
        }
    }

    pub fn clear_form_cancel_by_id(
        &self,
        task: &TaskId,
        generation: &str,
        form_id: &str,
        cancel_id: &str,
    ) {
        let mut m = self.pending_form_cancels.lock().unwrap();
        if m.get(&(task.clone(), generation.to_string(), form_id.to_string()))
            .is_some_and(|id| id == cancel_id)
        {
            m.remove(&(task.clone(), generation.to_string(), form_id.to_string()));
        }
    }

    /// Where the MCP `artifact` tool publishes.
    pub fn with_artifacts(mut self, artifacts: Arc<dyn ArtifactSink>) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// The library, for `who`: only the task's current worker may use it.
    async fn library(&self, who: &WorkerIdentity) -> Result<(&dyn ArtifactSink, ProjectId)> {
        let Some(sink) = &self.artifacts else {
            return Err(CoreError::Unsupported("this Quark has no library".into()));
        };
        let binding = self.binding_of(&who.task, &who.generation).await?;
        if binding.generation != who.generation {
            return Err(CoreError::Refused(format!(
                "worker generation {} on task {} was replaced; stop working on it",
                who.generation, who.task
            )));
        }
        Ok((sink.as_ref(), binding.project))
    }

    /// Publishes a file from `who`'s worktree, or text, to the Project's
    /// library and says what it became.
    pub async fn artifact(&self, who: &WorkerIdentity, req: ArtifactRequest) -> Result<String> {
        let (sink, project) = self.library(who).await?;
        sink.publish(&project, &who.task, req).await
    }

    /// Lists the Project's library for the worker.
    pub async fn artifacts(
        &self,
        who: &WorkerIdentity,
        q: Option<String>,
        kind: Option<String>,
    ) -> Result<String> {
        let (sink, project) = self.library(who).await?;
        sink.list(&project, &who.task, q, kind).await
    }

    /// Reads one artifact for the worker.
    pub async fn read_artifact(
        &self,
        who: &WorkerIdentity,
        id: &str,
        version: Option<i64>,
    ) -> Result<String> {
        let (sink, project) = self.library(who).await?;
        sink.read(&project, &who.task, id, version).await
    }

    /// Resolves a comment on an artifact for the worker.
    pub async fn resolve_comment(
        &self,
        who: &WorkerIdentity,
        id: &str,
        note: Option<String>,
    ) -> Result<String> {
        let (sink, project) = self.library(who).await?;
        sink.resolve_comment(&project, &who.task, id, note).await
    }

    /// Where the MCP `recall` tool reads the Project's memories.
    pub fn with_memory(mut self, memory: Arc<dyn ProjectMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Answers a worker's `recall` (see [`crate::memory::recall`]) and records
    /// a `memory.read` event. A failed record is logged, not the worker's
    /// problem: the answer is what counts.
    pub async fn recall(
        &self,
        who: &WorkerIdentity,
        via: &str,
        key: Option<&str>,
        query: Option<&str>,
    ) -> Result<String> {
        let project = self.memory_reader(who).await?;
        let answer = match &self.memory {
            Some(m) => crate::memory::recall(m.as_ref(), &project, key, query).await?,
            None => crate::memory::Recalled {
                text: "This Project has no memories yet.".into(),
                ..Default::default()
            },
        };
        let read = crate::memory::MemoryEvent::Read {
            via: via.to_string(),
            key: key.map(str::to_string),
            query: query.map(str::to_string),
            found: answer.found,
        };
        match NewEvent::typed(
            self.host.clone(),
            project.clone(),
            Some(who.task.clone()),
            kinds::MEMORY_READ,
            &read,
        ) {
            Ok(event) => {
                if let Err(e) = self.log.append(event).await {
                    tracing::warn!(task = %who.task, error = %e, "could not record a memory read");
                }
            }
            Err(e) => tracing::warn!(error = %e, "could not record a memory read"),
        }
        if let (Some(m), false) = (&self.memory, answer.read.is_empty()) {
            m.was_read(&project, Some(&who.task), &answer.read).await;
        }
        Ok(answer.text)
    }

    /// The Project whose memories `who` may read: its task must exist and
    /// `who` must be its current worker.
    async fn memory_reader(&self, who: &WorkerIdentity) -> Result<ProjectId> {
        let binding = self.binding_of(&who.task, &who.generation).await?;
        if binding.generation != who.generation {
            return Err(CoreError::Refused(format!(
                "worker generation {} on task {} was replaced; stop working on it",
                who.generation, who.task
            )));
        }
        Ok(binding.project)
    }

    /// The task's binding as `generation` sees it. A worker can speak (a
    /// start-up hook) before its launch is recorded, more so on a worker
    /// host a round trip away, so a generation not bound yet is given
    /// [`LAUNCH_GRACE`] to appear before the binding is taken as it stands.
    pub async fn binding_of(&self, task: &TaskId, generation: &str) -> Result<Binding> {
        let deadline = tokio::time::Instant::now() + LAUNCH_GRACE;
        loop {
            let found = self.tasks.binding(task).await?;
            let bound = found.as_ref().is_some_and(|b| b.generation == generation);
            if bound || tokio::time::Instant::now() >= deadline {
                return found.ok_or_else(|| CoreError::NotFound(format!("task {task}")));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Check `who`'s token against the current binding, when the current
    /// generation has one. A generation that is not current is left to the
    /// caller's replaced-generation handling (record, then refuse), so its
    /// token is not checked here. The status-file transport is trusted:
    /// quarkd reads it from a private directory.
    pub async fn authorize(&self, who: &WorkerIdentity) -> Result<Binding> {
        let binding = self.binding_of(&who.task, &who.generation).await?;
        if who.file || binding.generation != who.generation || binding.token_hash.is_none() {
            return Ok(binding);
        }
        match &who.token {
            Some(token) if token_matches(token, binding.token_hash.as_deref().unwrap_or("")) => {
                Ok(binding)
            }
            _ => Err(CoreError::Refused(
                "unauthorized: worker access token missing or wrong".into(),
            )),
        }
    }

    /// The task's binding, or `NotFound`.
    pub async fn binding(&self, task: &TaskId) -> Result<Binding> {
        self.tasks
            .binding(task)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("task {task}")))
    }

    /// Like [`WorkerProtocol::receive`] with a caller-chosen event id, so a
    /// transport that may deliver the same message twice (a rescanned status
    /// file, a retried POST) records it once.
    pub async fn receive_as(&self, id: EventId, envelope: WorkerEnvelope) -> Result<EventId> {
        validate(&envelope.message)?;
        let binding = self
            .binding_of(&envelope.task, &envelope.generation)
            .await?;
        let current = binding.generation == envelope.generation;
        let mut event = NewEvent::typed(
            self.host.clone(),
            binding.project,
            Some(envelope.task.clone()),
            kinds::WORKER,
            &envelope,
        )?;
        event.id = id;
        self.log.append(event).await?;
        if !current {
            return Err(CoreError::Refused(format!(
                "worker generation {} on task {} was replaced; stop working on it",
                envelope.generation, envelope.task
            )));
        }
        Ok(id)
    }
}

#[async_trait]
impl WorkerProtocol for Recorder {
    async fn receive(&self, envelope: WorkerEnvelope) -> Result<EventId> {
        self.receive_as(EventId::new(), envelope).await
    }
}

/// Rejects messages missing the text that makes them useful.
fn validate(message: &WorkerMessage) -> Result<()> {
    let empty = |field: &str, value: &str| {
        if value.trim().is_empty() {
            Err(CoreError::Invalid(format!("{field} is empty")))
        } else {
            Ok(())
        }
    };
    match message {
        WorkerMessage::Report { state, .. } => empty("state", state),
        WorkerMessage::PullRequest { note, .. } => empty("note", note),
        WorkerMessage::Ask { key, question } => {
            empty("key", key)?;
            empty("question", question)
        }
        WorkerMessage::Learned { fact } => empty("fact", fact),
        WorkerMessage::Artifact { path, .. } => empty("path", path),
        WorkerMessage::Done { summary, .. } => empty("summary", summary),
        WorkerMessage::Signal { signal } => empty("signal", signal),
        WorkerMessage::PermissionAsked {
            request_id,
            session_id,
            action,
            ..
        } => {
            empty("request_id", request_id)?;
            empty("session_id", session_id)?;
            empty("action", action)
        }
        WorkerMessage::PermissionReplied {
            request_id,
            session_id,
            reply,
        } => {
            empty("request_id", request_id)?;
            empty("session_id", session_id)?;
            if matches!(reply.as_str(), "once" | "always" | "reject") {
                Ok(())
            } else {
                Err(CoreError::Invalid(format!(
                    "permission reply {reply:?} is not once, always or reject"
                )))
            }
        }
        WorkerMessage::Review {
            summary,
            findings,
            features,
        } => {
            empty("summary", summary)?;
            features
                .iter()
                .try_for_each(|f| empty("feature", &f.feature))?;
            findings
                .iter()
                .try_for_each(|f| empty("message", &f.message))
        }
        WorkerMessage::FormAsked {
            form_id,
            session_id,
            ..
        } => {
            empty("form_id", form_id)?;
            empty("session_id", session_id)
        }
        WorkerMessage::FormReplied {
            form_id,
            session_id,
            ..
        } => {
            empty("form_id", form_id)?;
            empty("session_id", session_id)
        }
        WorkerMessage::FormCancelled {
            form_id,
            session_id,
        } => {
            empty("form_id", form_id)?;
            empty("session_id", session_id)
        }
        WorkerMessage::FormReplyFailed {
            form_id,
            session_id,
            error,
            ..
        } => {
            empty("form_id", form_id)?;
            empty("session_id", session_id)?;
            empty("error", error)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use quark_core::fake::MemoryEventLog;

    pub(crate) fn setup() -> (Arc<Recorder>, MemoryEventLog, MemoryTasks) {
        let log = MemoryEventLog::new();
        let tasks = MemoryTasks::new();
        tasks.bind(
            "t1",
            Binding {
                project: ProjectId::from("p"),
                generation: "g2".into(),
                token_hash: Some(hash_token("tok-g2")),
                hook_events: BTreeMap::from([
                    ("Stop".to_string(), "turn_end".to_string()),
                    ("UserPromptSubmit".to_string(), "busy".to_string()),
                    ("Notify".to_string(), "report".to_string()),
                ]),
            },
        );
        let recorder = Recorder::new(
            Arc::new(log.clone()),
            Arc::new(tasks.clone()),
            HostId::from("h"),
        );
        (Arc::new(recorder), log, tasks)
    }

    fn learned(generation: &str) -> WorkerEnvelope {
        WorkerIdentity::new("t1", generation).via_file().envelope(
            Transport::Mcp,
            WorkerMessage::Learned {
                fact: "tests need tmux".into(),
            },
        )
    }

    #[tokio::test]
    async fn records_before_answering() {
        let (rec, log, _) = setup();
        let id = rec.receive(learned("g2")).await.unwrap();
        let events = log.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, id);
        assert_eq!(events[0].kind.as_str(), kinds::WORKER);
        assert_eq!(events[0].project.as_str(), "p");
        assert_eq!(events[0].task.as_ref().unwrap().as_str(), "t1");
        assert_eq!(events[0].decode::<WorkerEnvelope>().unwrap(), learned("g2"));
    }

    #[tokio::test]
    async fn old_generation_is_recorded_then_refused() {
        let (rec, log, _) = setup();
        let err = rec.receive(learned("g1")).await.unwrap_err();
        assert!(matches!(err, CoreError::Refused(_)), "{err}");
        assert_eq!(log.events().len(), 1);
    }

    #[tokio::test]
    async fn unknown_task_is_not_recorded() {
        let (rec, log, tasks) = setup();
        tasks.unbind(&TaskId::from("t1"));
        let err = rec.receive(learned("g2")).await.unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)), "{err}");
        assert!(log.events().is_empty());
    }

    #[tokio::test]
    async fn a_message_before_its_launch_is_recorded_waits_for_it() {
        let (rec, log, tasks) = setup();
        let later = tasks.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            later.bind(
                "t1",
                Binding {
                    project: ProjectId::from("p"),
                    generation: "g3".into(),
                    token_hash: Some(hash_token("tok-g3")),
                    hook_events: BTreeMap::new(),
                },
            );
        });
        rec.receive(learned("g3")).await.unwrap();
        assert_eq!(log.events().len(), 1);
    }

    #[tokio::test]
    async fn legacy_generation_accepts_no_token_only_while_current() {
        let (rec, log, tasks) = setup();
        // A generation launched before tokens: no hash on the binding.
        tasks.bind(
            "t1",
            Binding {
                project: ProjectId::from("p"),
                generation: "g9".into(),
                token_hash: None,
                hook_events: BTreeMap::new(),
            },
        );
        let who = WorkerIdentity::new("t1", "g9");
        assert!(rec.authorize(&who).await.is_ok());
        // A token-protected generation refuses no token and a wrong one.
        tasks.bind(
            "t1",
            Binding {
                project: ProjectId::from("p"),
                generation: "g2".into(),
                token_hash: Some(hash_token("tok-g2")),
                hook_events: BTreeMap::new(),
            },
        );
        assert!(matches!(
            rec.authorize(&WorkerIdentity::new("t1", "g2")).await,
            Err(CoreError::Refused(_))
        ));
        assert!(matches!(
            rec.authorize(&WorkerIdentity::new("t1", "g2").with_token("wrong"))
                .await,
            Err(CoreError::Refused(_))
        ));
        assert!(rec
            .authorize(&WorkerIdentity::new("t1", "g2").with_token("tok-g2"))
            .await
            .is_ok());
        assert!(log.events().is_empty());
    }

    #[tokio::test]
    async fn empty_text_is_invalid() {
        let (rec, log, _) = setup();
        let env = WorkerIdentity::new("t1", "g2")
            .envelope(Transport::Mcp, WorkerMessage::Learned { fact: " ".into() });
        assert!(matches!(
            rec.receive(env).await.unwrap_err(),
            CoreError::Invalid(_)
        ));
        assert!(log.events().is_empty());
    }

    #[tokio::test]
    async fn same_id_records_once() {
        let (rec, log, _) = setup();
        let id = EventId::new();
        rec.receive_as(id, learned("g2")).await.unwrap();
        rec.receive_as(id, learned("g2")).await.unwrap();
        assert_eq!(log.events().len(), 1);
    }
}
