//! The native coordinator's Brain and Hands in quarkd (slice 6).
//!
//! - [`InputBrain`] delivers a turn by typing its briefing into the
//!   coordinator's session, the way the coordinator chat does, once the
//!   coordinator is between turns ([`hold`]).
//! - [`EngineHands`] carries out the coordinator's tool calls through the
//!   engine adapter and the store: steering, answering, relaunching and
//!   cancelling go to the engine; clearing a finished task goes through
//!   [`crate::clear`]; `ask_user`, `tell_user` and `remember`
//!   become a decision, a coordinator chat message and a memory proposal in
//!   the store. Starting a task and choosing its profile go to the engine's
//!   dispatch ([`EngineAdapter::start_task`], served by the native engine);
//!   acknowledging an inbound message needs the channels API, so it is
//!   refused until that slice runs.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_coordinator::tools::Agent;
use quark_coordinator::{Brain, Hands, ToolCall, Turn};
use quark_core::{CoreError, ProjectId, Result};
use quark_systems::{
    AgentConfig, MemoryChange, MemoryEvidence, MemoryProposalState, MemorySource, MemoryVerdict,
    OutboxState,
};
use time::OffsetDateTime;

use crate::chat::{ChatError, CoordinatorInput, Delivery};
use crate::clear::{ClearError, Cleared};
use crate::engine::{
    EngineAdapter, EngineError, EngineTask, NewTask, StartOutcome, TaskControl, TaskStart,
    WorkspaceRef,
};
use crate::store::{NewProposal, Store, StoreError};

/// Who the engine records as answering a worker for the coordinator.
pub const ANSWERED_BY: &str = "coordinator";
/// Most status lines the `task` tool shows.
const TASK_LINES: usize = 10;

/// The Project's workspace, or why there is none.
async fn workspace(store: &Arc<Store>, project: &ProjectId) -> Result<WorkspaceRef> {
    let id = project.as_str().to_string();
    let store = store.clone();
    let p = tokio::task::spawn_blocking(move || store.get_project(&id))
        .await
        .map_err(|e| CoreError::Backend(e.to_string()))?
        .map_err(|e| CoreError::NotFound(format!("Project {project}: {e}")))?;
    let root = p
        .workspace_path
        .ok_or_else(|| CoreError::Invalid(format!("Project {project} has no workspace")))?;
    Ok(WorkspaceRef {
        project_id: p.id,
        root: root.into(),
    })
}

fn side_chat_error(e: crate::side_chats::SideChatError) -> CoreError {
    use crate::side_chats::SideChatError as E;
    match e {
        E::NotFound => CoreError::NotFound("no such side chat in this Project".into()),
        E::Invalid(m) | E::Busy(m) => CoreError::Invalid(m),
        e => CoreError::Backend(e.to_string()),
    }
}

fn core(e: EngineError) -> CoreError {
    match e {
        EngineError::Invalid(m) => CoreError::Invalid(m),
        EngineError::TaskNotFound(t) => CoreError::NotFound(format!("no task {t}")),
        EngineError::Queued(m) => CoreError::Invalid(m),
        EngineError::WorkspaceNotFound(p) => {
            CoreError::NotFound(format!("no workspace at {}", p.display()))
        }
        EngineError::Unreachable(m) => CoreError::Unreachable(m),
        other => CoreError::Backend(other.to_string()),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> crate::store::Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CoreError::Backend(e.to_string()))?
        .map_err(|e| CoreError::Backend(e.to_string()))
}

/// [`blocking`], with a missing or conflicting record refused with `refused`
/// or the store's own words, so the coordinator reads why.
async fn blocking_refused<T: Send + 'static>(
    refused: String,
    f: impl FnOnce() -> crate::store::Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CoreError::Backend(e.to_string()))?
        .map_err(|e| match e {
            StoreError::NotFound => CoreError::Refused(refused),
            StoreError::Conflict(m) => CoreError::Refused(m),
            e => CoreError::Backend(e.to_string()),
        })
}

/// What the coordinator sees of the questions waiting on it and the
/// decisions the user sees, for `fleet`.
fn pending_lines(pending: &[(String, quark_systems::Decision)]) -> String {
    let mut waiting = Vec::new();
    let mut open = Vec::new();
    for (engine_id, d) in pending {
        let q = one_line(&d.question);
        if d.state == quark_systems::DecisionState::WithCoordinator {
            let (task, key) = engine_id.split_once(':').unwrap_or((engine_id, ""));
            waiting.push(format!("- {task} [key={key}] asked {}: {q}", d.opened_at));
        } else {
            let whose = match crate::store::coordinator_decision_key(engine_id) {
                Some(key) => format!("yours, key={key}"),
                None => match engine_id.split_once(':') {
                    Some((task, key)) if d.task_id.is_some() => {
                        format!("{task}'s question, key={key}")
                    }
                    _ => "quarkd's".into(),
                },
            };
            open.push(format!("- D-{} ({whose}): {q}", d.number));
        }
    }
    let mut out = String::new();
    if !waiting.is_empty() {
        out.push_str(
            "\n\nWorker questions waiting on you (the user does not see these): answer each \
             yourself, or put it to the user with ask_user and `answers`:\n",
        );
        out.push_str(&waiting.join("\n"));
    }
    if !open.is_empty() {
        out.push_str(
            "\n\nOpen decisions the user sees (rewrite one with ask_user, the same key or \
             `answers`; close a worker's with `answer`, withdraw yours with withdraw_decision):\n",
        );
        out.push_str(&open.join("\n"));
    }
    out
}

/// Why a wake must wait before it is typed into a coordinator, if it must.
///
/// A wake typed into a coordinator that is in a turn is not delivered the
/// way the queue assumes: each harness does its own thing with input typed
/// then. Claude Code queues it and passes it on inside the running turn,
/// never logging it as a user message; Kiro CLI steers the running turn with
/// it. Whatever the harness, that turn's end would close the wake's turn,
/// and the wake's own turn end would then close the next one's. So a wake
/// waits for what a queued message from the user waits for
/// ([`crate::outbox`]): the turn's end.
///
/// - `prompt`: a prompt on the coordinator's screen would take the typing.
/// - `compacting`: the engine is about to type a wrap up or `/compact`, or
///   typed `/compact` and the compaction has not shown yet
///   ([`crate::compaction::Compactor::holds_wakes`]). A wake typed first
///   would start the turn the command lands in, and Codex refuses `/compact`
///   while a turn runs.
/// - `message_waiting`: a message the user sent waits for the same turn end
///   and goes in first; the turn it starts then holds the wake.
/// - `typed`: when quarkd last began typing into the coordinator
///   ([`CoordinatorInput::last_typed`]), which started a turn.
/// - `turn_ended`: when the harness last reported a turn end. A turn typed
///   in after it is still running.
/// - `quiet`: the coordinator's transcript has been still for
///   [`crate::outbox::QUIET`]. A harness that was interrupted or started
///   again reports no end for the turn it was in, so a turn begun and still
///   that long is taken to be over, as it is for a queued message.
fn hold(
    now: OffsetDateTime,
    prompt: bool,
    compacting: bool,
    message_waiting: bool,
    typed: Option<OffsetDateTime>,
    turn_ended: Option<OffsetDateTime>,
    quiet: bool,
) -> Option<&'static str> {
    if prompt {
        return Some("a prompt is on its screen");
    }
    if compacting {
        return Some("its conversation is being compacted");
    }
    if message_waiting {
        return Some("a message from the user goes in first");
    }
    let typed = typed?;
    if turn_ended.is_some_and(|ended| ended >= typed) {
        return None;
    }
    if quiet && now - typed >= crate::outbox::QUIET {
        return None;
    }
    Some("it is in a turn")
}

/// Types each turn's briefing into the coordinator's session.
pub struct InputBrain {
    store: Arc<Store>,
    input: Arc<dyn CoordinatorInput>,
    compactor: Option<Arc<crate::compaction::Compactor>>,
    memory: Option<Arc<crate::beads::WorkerMemory>>,
    /// When each Project's wakes last named a memory.
    named: std::sync::Mutex<HashMap<(String, String), Instant>>,
}

/// Most memories a wake names, and most characters of each.
const WAKE_MEMORIES: usize = 5;
const WAKE_MEMORY_CHARS: usize = 300;
/// Longest a wake waits for them.
const WAKE_MEMORY_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a wake does not repeat a memory an earlier one named.
const WAKE_MEMORY_REPEAT: Duration = Duration::from_secs(2 * 60 * 60);

impl InputBrain {
    pub fn new(store: Arc<Store>, input: Arc<dyn CoordinatorInput>) -> Self {
        Self {
            store,
            input,
            compactor: None,
            memory: None,
            named: Default::default(),
        }
    }

    /// Name, in each wake, the memories that bear on it.
    pub fn with_memory(mut self, memory: Arc<crate::beads::WorkerMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// The part of a wake that names what the Project knows about its
    /// items; empty when nothing bears on them or memory is slow to read.
    /// With the keys it names.
    async fn known(&self, project: &ProjectId, turn: &Turn) -> (String, Vec<String>) {
        let none = || (String::new(), Vec::new());
        let Some(memory) = &self.memory else {
            return none();
        };
        let about: Vec<&str> = turn.items.iter().map(|i| i.summary.as_str()).collect();
        let about = about.join("\n");
        let read = memory.telling(project.as_str(), &about, WAKE_MEMORIES);
        let found = match tokio::time::timeout(WAKE_MEMORY_TIMEOUT, read).await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => {
                tracing::warn!(%project, error = %e, "a wake goes without the Project's memories");
                return none();
            }
            Err(_) => return none(),
        };
        let mut named = self.named.lock().unwrap();
        named.retain(|_, at| at.elapsed() < WAKE_MEMORY_REPEAT);
        let new: Vec<_> = found
            .into_iter()
            .filter(|(k, _)| !named.contains_key(&(project.to_string(), k.clone())))
            .collect();
        if new.is_empty() {
            return none();
        }
        let lines: Vec<String> = new
            .iter()
            .map(|(k, text)| {
                let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut cut: String = line.chars().take(WAKE_MEMORY_CHARS).collect();
                if cut.len() < line.len() {
                    cut.push('…');
                }
                format!("    `{k}`: {cut}\n")
            })
            .collect();
        let text = format!(
            "- [memory] What the Project knows that may bear on this (`recall` reads one in full):\n{}",
            lines.concat()
        );
        (text, new.into_iter().map(|(k, _)| k).collect())
    }

    /// Hold a wake while `compactor` compacts its coordinator.
    pub fn with_compactor(mut self, compactor: Arc<crate::compaction::Compactor>) -> Self {
        self.compactor = Some(compactor);
        self
    }
}

#[async_trait]
impl Brain for InputBrain {
    async fn wake(&self, project: &ProjectId, turn: &Turn) -> Result<()> {
        let ws = workspace(&self.store, project).await?;
        let mut briefing = turn.briefing();
        let (known, keys) = self.known(project, turn).await;
        briefing.push_str(&known);
        let sent = self.input.send(&ws, &briefing).await;
        if sent.is_ok() {
            let now = Instant::now();
            let keys = keys.into_iter().map(|k| ((project.to_string(), k), now));
            self.named.lock().unwrap().extend(keys);
        }
        match sent {
            Ok(Delivery::Confirmed) => Ok(()),
            // Typed and submitted into a coordinator that was between turns
            // ([`Brain::ready`]), yet its log did not show it: its harness
            // may log input in a form this build does not read. Typing it
            // again could deliver it twice. The turn stays open: the
            // harness's turn end closes it if the coordinator did get it,
            // and the turn timeout redelivers it if not.
            Ok(Delivery::Unconfirmed) => {
                tracing::warn!(%project, turn = %turn.id, "wake typed but not confirmed");
                Ok(())
            }
            Err(ChatError::Unavailable(m)) => Err(CoreError::Refused(m)),
            Err(ChatError::Failed(m)) => Err(CoreError::Backend(m)),
        }
    }

    async fn ready(&self, project: &ProjectId, turn_ended: Option<OffsetDateTime>) -> bool {
        let prompt = crate::coordinator_prompt::waiting(project.as_str());
        let compacting = self
            .compactor
            .as_ref()
            .is_some_and(|c| c.holds_wakes(project.as_str()));
        let typed = self.input.last_typed(project.as_str());
        let (store, pid) = (self.store.clone(), project.as_str().to_string());
        let read = tokio::task::spawn_blocking(move || {
            let outbox = store.coordinator_outbox(&pid)?;
            let state = |s| outbox.iter().any(|m| m.state == s);
            // A queued message goes in once the one being typed in is done
            // (`claim_next_queued`), and that one is the coordinator's
            // `typed` as soon as its typing starts.
            let waiting = state(OutboxState::Queued) && !state(OutboxState::Sending);
            Ok::<_, StoreError>((waiting, crate::outbox::quiet(&store, &pid)?))
        })
        .await;
        let (message_waiting, quiet) = match read {
            Ok(Ok(read)) => read,
            // Unreadable is not busy: a wake held on it might never go.
            _ => {
                tracing::warn!(%project, "could not read the coordinator's outbox and transcript");
                (false, true)
            }
        };
        let why = hold(
            OffsetDateTime::now_utc(),
            prompt,
            compacting,
            message_waiting,
            typed,
            turn_ended,
            quiet,
        );
        if let Some(why) = why {
            tracing::debug!(%project, why, "wake held");
        }
        why.is_none()
    }
}

/// Carries out the coordinator's calls through the engine and the store.
pub struct EngineHands {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    channels: Option<Arc<quark_triggers::Engine>>,
    side_chats: Option<Arc<crate::side_chats::SideChats>>,
    issues: Option<crate::issues::Issues>,
    health: Option<crate::system_health::Probe>,
    memory: Option<Arc<crate::beads::WorkerMemory>>,
}

impl EngineHands {
    pub fn new(store: Arc<Store>, engine: Arc<dyn EngineAdapter>) -> Self {
        Self {
            store,
            engine,
            channels: None,
            side_chats: None,
            issues: None,
            health: None,
            memory: None,
        }
    }

    /// What `recall` reads.
    pub fn with_memory(mut self, memory: Arc<crate::beads::WorkerMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// The memories that already say something close to `text`, to tell the
    /// coordinator when it proposes a new one. Empty when there are none or
    /// they cannot be read now.
    async fn close_to(&self, project: &str, text: &str, but: &[String]) -> String {
        let Some(memory) = &self.memory else {
            return String::new();
        };
        let read = memory.telling(project, text, 3 + but.len());
        let Ok(Ok(found)) = tokio::time::timeout(WAKE_MEMORY_TIMEOUT, read).await else {
            return String::new();
        };
        let near: Vec<String> = found
            .into_iter()
            .filter(|(k, _)| !but.contains(k) && !k.starts_with(crate::beads::RULE_KEY_PREFIX))
            .take(3)
            .map(|(k, _)| format!("`{k}`"))
            .collect();
        if near.is_empty() {
            return String::new();
        }
        format!(
            " The Project already has {} on this. If the new one takes the place of any, vet it with `endorse` and `replaces`; if one already says it, drop this.",
            near.join(", ")
        )
    }

    /// Works out what splitting `project` as `spec` says would do.
    async fn preview_split(
        &self,
        project: &quark_systems::Project,
        spec: &quark_systems::SplitSpec,
    ) -> Result<quark_systems::BundleManifest> {
        let issues = self
            .issues
            .as_ref()
            .ok_or_else(|| CoreError::Invalid("issues are not available in this daemon".into()))?;
        crate::project_export::preview_teams(&issues.sources(), project, spec)
            .await
            .map(|p| p.manifest)
            .map_err(|e| match e {
                crate::project_export::ExportError::Invalid(why) => CoreError::Invalid(why),
                e => CoreError::Backend(e.to_string()),
            })
    }

    /// Works out what handing over `spec` from `project` would do, and the
    /// name of the Project that takes it.
    async fn preview_transfer(
        &self,
        project: &quark_systems::Project,
        spec: &quark_systems::TransferSpec,
    ) -> Result<quark_systems::TransferPreview> {
        let issues = self
            .issues
            .as_ref()
            .ok_or_else(|| CoreError::Invalid("issues are not available in this daemon".into()))?;
        crate::project_transfer::work_out(&issues.sources(), project, spec)
            .await
            .map(|out| out.preview)
            .map_err(|e| match e {
                crate::project_export::ExportError::Invalid(why) => CoreError::Invalid(why),
                e => CoreError::Backend(e.to_string()),
            })
    }

    /// Answer `system_health`, and note trouble on `start_task`, through
    /// `probe`.
    pub fn with_health(mut self, probe: crate::system_health::Probe) -> Self {
        self.health = Some(probe);
        self
    }

    /// Records a start by the coordinator for a launch about to
    /// happen, returning its id (None when the record failed:
    /// the launch proceeds and reads as not known).
    async fn generation_start(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        cause: quark_systems::GenerationCause,
    ) -> Option<String> {
        let (store, pid, task) = (self.store.clone(), ws.project_id.clone(), task.to_owned());
        match blocking(move || {
            store.record_generation_start_by_actor(
                &pid,
                &task,
                cause,
                crate::store::attribution::GenerationActor::Coordinator,
            )
        })
        .await
        {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!(error = %e, "recording a generation start failed");
                None
            }
        }
    }

    /// The Project's health when it is not ok, as a line to add to a
    /// result.
    async fn health_note(&self, project: &str) -> Option<String> {
        let h = self
            .health
            .as_ref()?
            .read(false)
            .await
            .for_project(project)
            .without_process_only();
        (h.level != crate::system_health::HealthLevel::Ok).then(|| {
            format!(
                "\nSystem health is {}: {} Call system_health before telling the user when this work will run.",
                match h.level {
                    crate::system_health::HealthLevel::Down => "down",
                    _ => "degraded",
                },
                h.headline
            )
        })
    }

    /// Answer the issue tools through each Project's issue provider.
    pub fn with_issues(mut self, issues: crate::issues::Issues) -> Self {
        self.issues = Some(issues);
        self
    }

    /// Answer `read_side_chat` and `side_chat_status` through `side_chats`.
    pub fn with_side_chats(mut self, side_chats: Arc<crate::side_chats::SideChats>) -> Self {
        self.side_chats = Some(side_chats);
        self
    }

    /// Acknowledge channel messages through `channels` (slice 7), when it
    /// runs.
    pub fn with_channels(mut self, channels: Option<Arc<quark_triggers::Engine>>) -> Self {
        self.channels = channels;
        self
    }

    /// The engine's tasks, without the ones cleared off the board.
    async fn tasks(&self, ws: &WorkspaceRef) -> Result<Vec<EngineTask>> {
        let mut tasks = self.engine.snapshot(ws).await.map_err(core)?.tasks;
        let (store, pid) = (self.store.clone(), ws.project_id.clone());
        let cleared = blocking(move || store.cleared_engine_ids(&pid)).await?;
        tasks.retain(|t| !cleared.contains(&t.id));
        Ok(tasks)
    }
}

fn task_line(t: &EngineTask) -> String {
    let mut line = format!("{} [{}] {}", t.id, t.state.as_str(), t.title);
    if let Some(note) = t.state_note.as_deref().filter(|n| !n.is_empty()) {
        line.push_str(&format!(": {note}"));
    }
    if let Some(pr) = &t.pull_request_url {
        line.push_str(&format!(" ({pr})"));
    }
    if t.unhealthy.is_some() {
        line.push_str(" [unhealthy]");
    }
    if let Some(since) = t.steer_working_since {
        let quiet = since.elapsed().unwrap_or_default();
        line.push_str(&format!(
            " [working on the last steer for {}]",
            duration_words(quiet)
        ));
    } else if let Some(since) = t.unanswered_since {
        let quiet = since.elapsed().unwrap_or_default();
        line.push_str(&format!(
            " [last steer unanswered for {}]",
            duration_words(quiet)
        ));
    }
    line
}

/// One line saying how the current worker was started, only when
/// there is something to say: its own process list, or a fallback
/// with its reason. Nothing for the setting being off or unknown.
fn process_only_line(p: &quark_systems::ProcessOnly) -> Option<String> {
    use quark_systems::ProcessOnlyState as S;
    match p.state {
        S::Wrapped => Some("This worker runs with its own process list.".into()),
        S::Fallback => Some(match &p.reason {
            Some(r) if !r.is_empty() => format!(
                "This worker runs without its own process list although the setting is on: {r}"
            ),
            _ => "This worker runs without its own process list although the setting is on.".into(),
        }),
        S::Off | S::Unknown => None,
    }
}

/// `d` in the largest whole unit: `45s`, `12m`, `3h`, `2d`.
fn duration_words(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn steer_status(m: &quark_systems::TaskMessage) -> String {
    use quark_systems::TaskMessageStatus as S;
    let (word, at) = match m.status {
        S::Queued => ("queued", &m.sent_at),
        S::Delivered => ("delivered", &m.delivered_at),
        S::Read => ("read", &m.read_at),
        S::Answered => ("answered", &m.answered_at),
    };
    match at {
        Some(at) => format!("{word} {at}"),
        None => word.to_string(),
    }
}

/// `text` on one line, cut to a readable length.
fn one_line(text: &str) -> String {
    const MAX: usize = 120;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > MAX {
        format!("{}…", flat.chars().take(MAX).collect::<String>())
    } else {
        flat
    }
}

fn relaunch(agent: Option<&Agent>, note: &str, start_id: Option<String>) -> TaskControl {
    TaskControl::Relaunch {
        harness: agent.map(|a| a.harness.clone()),
        model: agent.and_then(|a| a.model.clone()),
        effort: agent.and_then(|a| a.effort.clone()),
        note: note.to_string(),
        account_env: Vec::new(),
        start_id,
    }
}

fn agent_config(a: &Agent) -> AgentConfig {
    AgentConfig {
        harness: a.harness.clone(),
        model: a.model.clone(),
        effort: a.effort.clone(),
        pool: None,
    }
}

/// What the coordinator is told about a task it started or picked an
/// agent for.
/// Most proposals `memory_proposals` lists.
const MAX_PROPOSAL_LINES: usize = 40;

/// One line per proposal, newest first: id, state, who, when, what.
fn proposal_lines(list: &[quark_systems::MemoryProposal], all: bool) -> String {
    if list.is_empty() {
        return if all {
            "No memory proposals.".into()
        } else {
            "No memory proposals are waiting for review.".into()
        };
    }
    let mut out = String::new();
    for m in list.iter().take(MAX_PROPOSAL_LINES) {
        let state = match m.state {
            MemoryProposalState::Triage => "needs your vetting".to_string(),
            MemoryProposalState::Proposed => "with the user for review".to_string(),
            MemoryProposalState::Accepted => {
                match m.entry.as_ref().and_then(|e| e.beads_key.as_deref()) {
                    Some(key) => format!("accepted as {key}"),
                    None => "accepted".into(),
                }
            }
            MemoryProposalState::Rejected => "rejected: not memory".into(),
            MemoryProposalState::Filed => match &m.issue_id {
                Some(i) => format!("filed as issue {i}: not memory"),
                None => "filed as an issue: not memory".into(),
            },
            MemoryProposalState::Withdrawn => "withdrawn: not memory".into(),
        };
        let change = match (m.change, m.target.as_deref()) {
            (MemoryChange::Revise, Some(k)) => format!("revise {k}: "),
            (MemoryChange::Forget, Some(k)) => format!("forget {k}: "),
            _ => String::new(),
        };
        let date = m.proposed_at.get(..10).unwrap_or(&m.proposed_at);
        let mut text: String = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.chars().count() > 200 {
            text = format!("{}…", text.chars().take(199).collect::<String>());
        }
        out.push_str(&format!(
            "- {} [{state}] from the {}, {date}: {change}{text}",
            m.id,
            match m.source {
                MemorySource::Worker => "worker",
                MemorySource::Coordinator => "coordinator",
            }
        ));
        if m.state == MemoryProposalState::Withdrawn {
            if let Some(r) = &m.reason {
                out.push_str(&format!(" (why: {r})"));
            }
        }
        out.push('\n');
    }
    if list.len() > MAX_PROPOSAL_LINES {
        out.push_str(&format!(
            "- …and {} older.\n",
            list.len() - MAX_PROPOSAL_LINES
        ));
    }
    out
}

/// Most artifacts `artifacts` lists.
const MAX_ARTIFACT_LINES: usize = 60;
/// Most bytes of an artifact `read_artifact` shows.
const MAX_ARTIFACT_TEXT: usize = 64 * 1024;

/// The coordinator, as artifacts name it.
const COORDINATOR: &str = "coordinator";

/// Project `pid`'s library, one line per artifact, for `me` (see [`maker`]).
pub(crate) async fn library_list(
    store: &Arc<Store>,
    pid: &str,
    q: Option<String>,
    kind: Option<&str>,
    me: &str,
) -> Result<String> {
    let filter = crate::store::ArtifactFilter {
        kind: kind.and_then(quark_systems::LibraryKind::parse),
        q,
        ..Default::default()
    };
    let (store, pid) = (store.clone(), pid.to_string());
    let list = blocking(move || store.list_artifacts(&pid, &filter)).await?;
    Ok(artifact_lines(&list, me))
}

/// One artifact of Project `pid`, or of its parent (read-only), as text for
/// `me`: the current version, or `version`.
pub(crate) async fn library_read(
    store: &Arc<Store>,
    pid: &str,
    id: &str,
    version: Option<i64>,
    me: &str,
) -> Result<String> {
    let (store, pid, id) = (store.clone(), pid.to_string(), id.trim().to_string());
    let (project, artifact, versions, comments) =
        blocking_refused(format!("there is no artifact {id}"), move || {
            let (owner, a) = match store.get_artifact(&pid, &id) {
                Ok(a) => (pid, a),
                Err(StoreError::NotFound) => {
                    let parent = store
                        .get_project(&pid)?
                        .parent_id
                        .ok_or(StoreError::NotFound)?;
                    let a = store.get_artifact(&parent, &id)?;
                    (parent, a)
                }
                Err(e) => return Err(e),
            };
            let v = store.artifact_versions(&a.id)?;
            let c = store.artifact_comments(&a.id)?;
            Ok((store.get_project(&owner)?, a, v, c))
        })
        .await?;
    let n = version.unwrap_or(artifact.current_version);
    let v = versions
        .iter()
        .find(|v| v.n == n)
        .cloned()
        .ok_or_else(|| CoreError::NotFound(format!("{} has no version {n}", artifact.slug)))?;
    let read = {
        let v = v.clone();
        tokio::task::spawn_blocking(move || crate::artifacts::read_version(&project, &v))
            .await
            .map_err(|e| CoreError::Backend(e.to_string()))??
    };
    Ok(artifact_text(
        &artifact, &versions, &v, &read, &comments, me,
    ))
}

/// Who made an artifact or version, as `me` reads it: `coordinator`, or a
/// worker's `task:<id>`.
fn maker(by: &str, me: &str) -> String {
    if by == me {
        return "you".into();
    }
    match by.strip_prefix("task:") {
        Some(t) => format!("task {t}'s worker"),
        None if by == "coordinator" => "the coordinator".into(),
        None if by == "user" => "the user".into(),
        None => by.to_string(),
    }
}

/// One line per artifact: slug, kind, version, title, maker, when.
/// Project `pid`'s team named `team`, by id or name.
fn team_of(store: &Store, pid: &str, team: &str) -> crate::store::Result<quark_systems::Project> {
    let team = team.trim();
    let kids = store.project_children(pid)?;
    if kids.is_empty() {
        return Err(StoreError::Conflict(
            "This Project has no teams under it; `group` shows its group.".into(),
        ));
    }
    kids.into_iter()
        .find(|p| p.id == team || p.name.eq_ignore_ascii_case(team))
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "{team:?} is not one of this Project's teams; `group` lists them."
            ))
        })
}

fn split_target(t: &quark_coordinator::tools::PlannedTeam) -> quark_systems::SplitTarget {
    quark_systems::SplitTarget {
        name: t.name.trim().to_string(),
        goal: t.goal.clone(),
        repos: t.repos.clone(),
        issues: t.issues.clone(),
        labels: t.labels.clone(),
        memories: t.memories.clone(),
        artifacts: t.artifacts.clone(),
        instructions: t.instructions.clone(),
        ..Default::default()
    }
}

/// The team as `propose_split` takes it, so a plan can be read, changed and
/// written back whole.
fn planned_team(t: &quark_systems::SplitTarget) -> quark_coordinator::tools::PlannedTeam {
    quark_coordinator::tools::PlannedTeam {
        name: t.name.clone(),
        goal: t.goal.clone(),
        repos: t.repos.clone(),
        issues: t.issues.clone(),
        labels: t.labels.clone(),
        memories: t.memories.clone(),
        artifacts: t.artifacts.clone(),
        instructions: t.instructions.clone(),
    }
}

/// The plan as Quark keeps it: the Project by id, decisions by id.
fn transfer_spec(
    store: &Store,
    pid: &str,
    plan: &quark_coordinator::tools::PlannedTransfer,
) -> Result<quark_systems::TransferSpec> {
    let to = crate::cross_links::find(store, plan.to.trim())
        .map_err(|e| CoreError::Invalid(e.to_string()))?;
    let log = store
        .list_project_decisions(Some(pid), None)
        .map_err(|e| CoreError::Backend(e.to_string()))?;
    let decisions = plan.decisions.iter().map(|d| {
        let n = d
            .trim()
            .trim_start_matches(['D', 'd'])
            .trim_start_matches('-');
        log.iter()
            .find(|x| x.id == *d || (x.number > 0 && n.parse() == Ok(x.number)))
            .map(|x| x.id.clone())
            .ok_or_else(|| CoreError::Invalid(format!("no decision {d:?} in the Project")))
    });
    Ok(quark_systems::TransferSpec {
        to: to.id,
        merge: plan.merge,
        issues: plan.issues.clone(),
        labels: plan.labels.clone(),
        memories: plan.memories.clone(),
        decisions: decisions.collect::<Result<_>>()?,
        artifacts: plan.artifacts.clone(),
    })
}

/// The plan as `propose_transfer` takes it, so it can be read, changed and
/// written back whole.
fn planned_transfer(s: &quark_systems::TransferSpec) -> quark_coordinator::tools::PlannedTransfer {
    quark_coordinator::tools::PlannedTransfer {
        to: s.to.clone(),
        merge: s.merge,
        issues: s.issues.clone(),
        labels: s.labels.clone(),
        memories: s.memories.clone(),
        decisions: s.decisions.clone(),
        artifacts: s.artifacts.clone(),
    }
}

/// What `group` shows: the parent and the teams beside this Project, or
/// the teams under it, with the parent's open decisions and library.
/// The first line of a program office's message to a team ends with this.
const FROM_OFFICE: &str = ", your program office:";

/// How a program office's messages to a team stand, from the headings each
/// has received: when the office last wrote to the team and whether a status
/// report came since. `None` when neither has written.
fn exchange(
    team_id: &str,
    team_got: &BTreeMap<String, OffsetDateTime>,
    office_got: &BTreeMap<String, OffsetDateTime>,
    now: OffsetDateTime,
) -> Option<Exchange> {
    let last = |got: &BTreeMap<String, OffsetDateTime>, start: &str, end: &str| {
        got.iter()
            .filter(|(head, _)| head.starts_with(start) && head.ends_with(end))
            .map(|(_, at)| *at)
            .max()
    };
    let asked = last(team_got, "From ", FROM_OFFICE);
    let told = last(office_got, "Status from ", &format!("({team_id}):"));
    let ago = |at: OffsetDateTime| {
        let m = (now - at).whole_minutes().max(0);
        match m {
            0 => "just now".to_string(),
            1..=59 => format!("{m}m ago"),
            60..=1439 => format!("{}h ago", m / 60),
            _ => format!("{}d ago", m / 1440),
        }
    };
    let (text, unanswered) = match (asked, told) {
        (None, None) => return None,
        (Some(a), Some(t)) if t < a => (
            format!(
                "you messaged it {}, no status report since (last one {})",
                ago(a),
                ago(t)
            ),
            true,
        ),
        (Some(a), None) => (
            format!("you messaged it {}, no status report since", ago(a)),
            true,
        ),
        (_, Some(t)) => (format!("last status report {}", ago(t)), false),
    };
    Some(Exchange { text, unanswered })
}

struct Exchange {
    text: String,
    unanswered: bool,
}

/// `exchanges` is how each team's messages stand, by team id.
fn group_text(
    store: &Store,
    pid: &str,
    exchanges: &HashMap<String, Exchange>,
) -> crate::store::Result<String> {
    let me = store.get_project(pid)?;
    let line = |p: &quark_systems::Project| match &p.goal {
        Some(g) if !g.trim().is_empty() => format!("- {} ({}): {}", p.name, p.id, g.trim()),
        _ => format!("- {} ({})", p.name, p.id),
    };
    let mut out = String::new();
    if let Some(parent_id) = &me.parent_id {
        let parent = store.get_project(parent_id)?;
        out.push_str(&format!("Parent (program office):\n{}\n", line(&parent)));
        let teams: Vec<String> = store
            .project_children(parent_id)?
            .iter()
            .filter(|p| p.id != me.id && p.archived_at.is_none())
            .map(line)
            .collect();
        if !teams.is_empty() {
            out.push_str(&format!("\nTeams beside this one:\n{}\n", teams.join("\n")));
            let waits = crate::link_prompt::waits(store, pid)?;
            out.push_str(&if waits.is_empty() {
                "\nNone of your issues is linked to wait for another Project's.\n".to_string()
            } else {
                format!("\nYour issues that wait: {}.\n", waits.join(", "))
            });
        }
        let open = store
            .list_project_decisions(Some(parent_id), Some(quark_systems::DecisionState::Open))?;
        if open.is_empty() {
            out.push_str("\nThe parent has no open decisions.\n");
        } else {
            out.push_str("\nThe parent's open decisions:\n");
            for d in &open {
                out.push_str(&format!("- D-{}: {}\n", d.number, d.question.trim()));
            }
        }
        let library = store.list_artifacts(parent_id, &Default::default())?;
        out.push_str(&format!(
            "\nThe parent's library (read one with read_artifact):\n{}\n",
            artifact_lines(&library, COORDINATOR)
        ));
    }
    let mut teams = Vec::new();
    let mut unanswered = false;
    for p in store.project_children(pid)? {
        if p.archived_at.is_some() {
            continue;
        }
        let working = store
            .list_tasks(&p.id)?
            .iter()
            .filter(|t| t.kind != Some(quark_systems::TaskKind::Review))
            .filter(|t| {
                matches!(
                    t.state,
                    quark_systems::TaskState::Queued
                        | quark_systems::TaskState::Running
                        | quark_systems::TaskState::NeedsDecision
                        | quark_systems::TaskState::Blocked
                        | quark_systems::TaskState::InReview
                )
            })
            .count();
        let open = store
            .list_project_decisions(Some(&p.id), Some(quark_systems::DecisionState::Open))?
            .len();
        let messages = match exchanges.get(&p.id) {
            Some(x) => {
                unanswered |= x.unanswered;
                format!("; {}", x.text)
            }
            None => String::new(),
        };
        let waits = crate::link_prompt::waits(store, &p.id)?;
        let waits = if waits.is_empty() {
            String::new()
        } else {
            format!("; waits: {}", waits.join(", "))
        };
        teams.push(format!(
            "{} [{working} tasks under way, {open} open decisions{messages}{waits}]",
            line(&p)
        ));
    }
    if !teams.is_empty() {
        out.push_str(&format!(
            "This Project is the program office of (message one with send_to_team, give one work with handoff):\n{}\n",
            teams.join("\n")
        ));
    }
    if unanswered {
        out.push_str(
            "\nA message wakes a team's coordinator at once. One that has sent no report a few minutes later has most likely read it and moved on, so do not wait for it: send the message again if you still need the answer.\n",
        );
    }
    if out.is_empty() {
        return Ok("This Project has no group: no parent and no teams under it.".into());
    }
    Ok(out.trim_end().to_string())
}

fn artifact_lines(list: &[quark_systems::Artifact], me: &str) -> String {
    if list.is_empty() {
        return "The library has no artifacts.".into();
    }
    let mut out = String::new();
    for a in list.iter().take(MAX_ARTIFACT_LINES) {
        let date = a.updated_at.get(..10).unwrap_or(&a.updated_at);
        out.push_str(&format!(
            "- {} [{} v{}{}] \"{}\" by {}, {date}",
            a.slug,
            a.kind.as_str(),
            a.current_version,
            if a.pinned { ", pinned" } else { "" },
            a.title,
            maker(&a.created_by, me)
        ));
        if let Some(s) = &a.summary {
            out.push_str(&format!(": {s}"));
        }
        out.push('\n');
    }
    if list.len() > MAX_ARTIFACT_LINES {
        out.push_str(&format!(
            "- …and {} more.\n",
            list.len() - MAX_ARTIFACT_LINES
        ));
    }
    out
}

/// An artifact's details, its versions, and the text of version `v`.
fn artifact_text(
    a: &quark_systems::Artifact,
    versions: &[quark_systems::ArtifactVersion],
    v: &quark_systems::ArtifactVersion,
    body: &[u8],
    comments: &[quark_systems::ArtifactComment],
    me: &str,
) -> String {
    let mut out = format!(
        "{} \"{}\" ({}, {}), version {} of {}, file library/{}/{}.\nVersions:\n",
        a.slug,
        a.title,
        a.kind.as_str(),
        a.id,
        v.n,
        a.current_version,
        a.slug,
        a.file_name
    );
    for x in versions {
        out.push_str(&format!(
            "- v{} by {}, {}{}\n",
            x.n,
            maker(&x.created_by, me),
            x.created_at.get(..10).unwrap_or(&x.created_at),
            x.note
                .as_deref()
                .map(|n| format!(": {n}"))
                .unwrap_or_default()
        ));
    }
    out.push_str(&comment_lines(comments, me));
    match std::str::from_utf8(body) {
        Ok(text) if body.len() <= MAX_ARTIFACT_TEXT => {
            out.push_str(&format!("\n--- {} ---\n{text}", v.path));
        }
        Ok(text) => {
            let mut cut = MAX_ARTIFACT_TEXT;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&format!(
                "\n--- {} (first {} of {} bytes) ---\n{}",
                v.path,
                cut,
                body.len(),
                &text[..cut]
            ));
        }
        Err(_) => out.push_str(&format!(
            "\nIt is a binary file ({}, {} bytes); it has no text to show.",
            v.mime,
            body.len()
        )),
    }
    out
}

/// An artifact's unresolved comments, for whoever revises it. Comment
/// threads are left out: Quark answers those itself.
fn comment_lines(comments: &[quark_systems::ArtifactComment], me: &str) -> String {
    let open: Vec<_> = comments
        .iter()
        .filter(|c| c.state != quark_systems::CommentState::Resolved && !c.is_thread())
        .collect();
    if open.is_empty() {
        return String::new();
    }
    let mut out = String::from("Open comments (resolve_comment each once addressed):\n");
    for c in open {
        let on = c
            .anchor
            .as_ref()
            .map(|a| format!(" on \"{}\"", a.quote.replace('\n', " ")))
            .unwrap_or_default();
        out.push_str(&format!(
            "- {} by {}, v{}{on}: {}\n",
            c.id,
            maker(&c.author, me),
            c.version,
            c.body.replace('\n', " ")
        ));
    }
    out
}

/// How the reason to forget a memory starts when a doc says it now.
pub const MOVED_TO_DOCS: &str = "Moved to the docs: ";

/// A coordinator's proposal to revise or forget the memory `key`.
fn change_proposal(change: MemoryChange, key: &str, text: &str, why: &str) -> Result<NewProposal> {
    let key = key.trim();
    if key.len() > 200 || key.starts_with('-') || key.chars().any(char::is_control) {
        return Err(CoreError::Invalid(format!("{key:?} is not a memory key")));
    }
    let why = why.trim();
    if why.len() > 1000 || why.contains('\n') {
        return Err(CoreError::Invalid("`why` is one line".into()));
    }
    Ok(NewProposal {
        task_event_id: None,
        task_id: None,
        text: text.trim().to_string(),
        evidence: MemoryEvidence::default(),
        source: MemorySource::Coordinator,
        change,
        target: Some(key.to_string()),
        reason: Some(why.to_string()),
        replaces: Vec::new(),
    })
}

fn started(s: &TaskStart) -> String {
    let t = &s.task_id;
    match &s.outcome {
        StartOutcome::Started {
            harness,
            model,
            effort,
            account,
        } => {
            let mut agent = harness.clone();
            if let Some(m) = model {
                agent.push_str(&format!(" {m}"));
            }
            if let Some(e) = effort {
                agent.push_str(&format!(" at {e} effort"));
            }
            if let Some(a) = account {
                agent.push_str(&format!(" (account {a})"));
            }
            format!("Started {t} on {agent}.")
        }
        StartOutcome::Waiting { reason } => {
            format!("Queued {t}: {reason}. It starts when a host has room.")
        }
        StartOutcome::Escalated { reason } => format!(
            "Created {t}, but dispatch left its agent to you: {reason}. Match it to a rule with choose_profile for task {t}."
        ),
    }
}

/// What the coordinator is told when the agent the user named cannot run:
/// the user decides, the coordinator never swaps in another agent.
fn named_cannot_run(t: &str, agent: &Agent, reason: &str) -> String {
    let mut name = agent.harness.clone();
    if let Some(m) = &agent.model {
        name.push_str(&format!(" {m}"));
    }
    format!(
        "Created {t}, but the agent the user named, {name}, cannot run: {reason}. The task waits. \
         Ask the user with ask_user what to do, offering what can run (another account or model of \
         that agent, or the Project's dispatch rules), and do not swap in another agent yourself. \
         Their answer goes to choose_profile for task {t}."
    )
}

/// What the coordinator is told after its `choose_profile`. A pick that
/// escalates again must not read like the first escalation, or the
/// coordinator cannot tell its call was heard.
fn picked(s: &TaskStart) -> String {
    let t = &s.task_id;
    match &s.outcome {
        StartOutcome::Escalated { reason } => format!(
            "Your pick for {t} ran, but dispatch still cannot place it: {reason}. Picking the \
             same rule again gets the same answer until that changes. Take another of the rule's \
             candidates with `candidate`, or ask the user with ask_user what to do."
        ),
        _ => started(s),
    }
}

/// `e` with `note` after its words.
fn with_note(e: CoreError, note: &str) -> CoreError {
    match e {
        CoreError::Invalid(m) => CoreError::Invalid(format!("{m}{note}")),
        CoreError::NotFound(m) => CoreError::NotFound(format!("{m}{note}")),
        CoreError::Refused(m) => CoreError::Refused(format!("{m}{note}")),
        CoreError::Unsupported(m) => CoreError::Unsupported(format!("{m}{note}")),
        CoreError::Backend(m) => CoreError::Backend(format!("{m}{note}")),
        other => other,
    }
}

fn not_yet(what: &str, slice: &str) -> CoreError {
    CoreError::Unsupported(format!("{what} needs {slice}, which is not native yet"))
}

#[async_trait]
impl Hands for EngineHands {
    async fn run(&self, project: &ProjectId, call: &ToolCall) -> Result<String> {
        let ws = workspace(&self.store, project).await?;
        if let ToolCall::Issues { .. }
        | ToolCall::Issue { .. }
        | ToolCall::CreateIssue { .. }
        | ToolCall::UpdateIssue { .. } = call
        {
            let issues = self.issues.as_ref().ok_or_else(|| {
                CoreError::Invalid("issues are not available in this daemon".into())
            })?;
            return crate::coordinator_issues::run(issues, &ws.project_id, call)
                .await
                .unwrap_or_else(|| Err(CoreError::Invalid("not an issue tool".into())));
        }
        match call {
            ToolCall::Fleet {} => {
                let tasks = self.tasks(&ws).await?;
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let pending = blocking(move || store.pending_for_coordinator(&pid)).await?;
                let list = if tasks.is_empty() {
                    "No tasks.".to_string()
                } else {
                    tasks.iter().map(task_line).collect::<Vec<_>>().join("\n")
                };
                Ok(format!("{list}{}", pending_lines(&pending)))
            }
            ToolCall::SystemHealth {} => {
                let probe = self.health.as_ref().ok_or_else(|| {
                    CoreError::Unsupported("system health is not available in this daemon".into())
                })?;
                Ok(probe
                    .read(false)
                    .await
                    .for_project(ws.project_id.as_str())
                    .render())
            }
            ToolCall::Task { task } => {
                let tasks = self.tasks(&ws).await?;
                let t = tasks
                    .iter()
                    .find(|t| t.id == task.as_str())
                    .ok_or_else(|| CoreError::NotFound(format!("no task {task}")))?;
                let tail = self
                    .engine
                    .status_tail(&ws, task.as_str(), 0)
                    .await
                    .map_err(core)?;
                let mut out = task_line(t);
                if let Some(line) = process_only_line(&t.process_only) {
                    out.push_str(&format!("\n{line}"));
                }
                let skip = tail.entries.len().saturating_sub(TASK_LINES);
                if tail.entries.len() > skip {
                    out.push_str("\nRecent messages:");
                    for e in &tail.entries[skip..] {
                        out.push_str(&format!("\n- {}", e.raw));
                    }
                }
                let steers = self
                    .engine
                    .messages(&ws, task.as_str())
                    .await
                    .map_err(core)?;
                let skip = steers.len().saturating_sub(TASK_LINES);
                if steers.len() > skip {
                    out.push_str("\nYour steers (delivered = the worker has not reacted since):");
                    for m in &steers[skip..] {
                        out.push_str(&format!("\n- [{}] {}", steer_status(m), one_line(&m.text)));
                    }
                }
                Ok(out)
            }
            ToolCall::Screen { task } => {
                let screen = self.engine.screen(&ws, task.as_str()).await.map_err(core)?;
                let screen = screen.trim_end();
                if screen.trim().is_empty() {
                    return Ok(format!("{task}'s screen is blank."));
                }
                Ok(format!("{task}'s screen:\n```\n{screen}\n```"))
            }
            ToolCall::Steer {
                task,
                text,
                interrupt,
            } => {
                let start_id = self
                    .generation_start(&ws, task.as_str(), quark_systems::GenerationCause::Wake)
                    .await;
                if *interrupt {
                    self.engine
                        .send_message_now(&ws, task.as_str(), text, start_id)
                        .await
                        .map_err(core)?;
                    return Ok(format!("Sent to {task}."));
                }
                self.engine
                    .send_message(&ws, task.as_str(), text, start_id)
                    .await
                    .map_err(core)?;
                Ok(format!("Sent to {task}."))
            }
            ToolCall::Answer { task, key, answer } => {
                let hold = format!("{task}:{key}");
                let start_id = self
                    .generation_start(&ws, task.as_str(), quark_systems::GenerationCause::Wake)
                    .await;
                self.engine
                    .answer(&ws, &hold, answer, ANSWERED_BY, start_id)
                    .await
                    .map_err(core)?;
                let (store, pid, text) =
                    (self.store.clone(), ws.project_id.clone(), answer.clone());
                let closed =
                    blocking(move || store.coordinator_answered(&pid, &hold, &text, ANSWERED_BY))
                        .await?;
                Ok(match closed {
                    Some(d) if d.number > 0 => format!(
                        "Answered {task}'s question {key}; decision {} is closed in the log.",
                        d.number
                    ),
                    _ => format!("Answered {task}'s question {key}."),
                })
            }
            ToolCall::Relaunch { task, note, agent } => {
                let start_id = self
                    .generation_start(
                        &ws,
                        task.as_str(),
                        quark_systems::GenerationCause::Relaunch,
                    )
                    .await;
                self.engine
                    .control(
                        &ws,
                        task.as_str(),
                        &relaunch(agent.as_ref(), note, start_id),
                    )
                    .await
                    .map_err(core)?;
                Ok(format!("Relaunched {task}."))
            }
            ToolCall::Cancel { task, .. } => {
                // A queued task never had a worker or a worktree; look
                // first so the answer says so.
                let queued = self
                    .engine
                    .queued_refusal(&ws, task.as_str())
                    .await
                    .map_err(core)?
                    .is_some();
                self.engine
                    .control(&ws, task.as_str(), &TaskControl::Cancel)
                    .await
                    .map_err(core)?;
                // Open questions go with it, whether the task was
                // queued or started in between.
                let (store, pid, engine_task) =
                    (self.store.clone(), ws.project_id.clone(), task.to_string());
                let withdrawn = blocking(move || {
                    match store.task_ids_by_engine(&pid)?.remove(engine_task.as_str()) {
                        Some(id) => store.withdraw_task_decisions(&id, "the task was cancelled"),
                        None => Ok(Vec::new()),
                    }
                })
                .await?;
                let questions = match withdrawn.len() {
                    0 => String::new(),
                    n => format!(
                        " Its {n} open question{} withdrawn.",
                        if n == 1 { " is" } else { "s are" }
                    ),
                };
                Ok(if queued {
                    format!(
                        "Cancelled {task} while it was waiting to start; it will not run.{questions}"
                    )
                } else {
                    format!("Cancelled {task}; its worktree is kept.{questions}")
                })
            }
            ToolCall::Clear { task, discard, .. } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let id = blocking(move || store.task_ids_by_engine(&pid))
                    .await?
                    .remove(task.as_str())
                    .ok_or_else(|| CoreError::NotFound(format!("no task {task}")))?;
                match crate::clear::clear(&self.store, &self.engine, &id, *discard).await {
                    Ok(Cleared::Cleared(_)) => Ok(format!(
                        "Cleared {task}: its session is stopped, its worktree given back{} and it is off the board.",
                        if *discard { " with its uncommitted changes discarded" } else { "" }
                    )),
                    Ok(Cleared::Kept {
                        uncommitted,
                        unpushed_commits,
                        ..
                    }) => Err(CoreError::Refused(format!(
                        "Not cleared: {task}'s worktree has {}. Land that work or relaunch {task} to finish it; clear with `discard` only if the user said to throw it away.",
                        crate::clear::unlanded(uncommitted, unpushed_commits)
                    ))),
                    Err(ClearError::Store(StoreError::Conflict(m))) => Err(CoreError::Refused(m)),
                    Err(ClearError::Store(StoreError::NotFound)) => {
                        Err(CoreError::NotFound(format!("no task {task}")))
                    }
                    Err(ClearError::Engine(e)) => Err(core(e)),
                    Err(e) => Err(CoreError::Backend(e.to_string())),
                }
            }
            ToolCall::AskUser {
                key,
                question,
                answers: None,
                parent: true,
                ..
            } => {
                let mut brief = call.brief().unwrap_or_default();
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (key, question) = (key.clone(), question.clone());
                let (parent, d) = blocking_refused("nothing to ask".into(), move || {
                    let me = store.get_project(&pid)?;
                    let Some(parent_id) = me.parent_id.clone() else {
                        return Err(StoreError::Conflict(
                            "This Project has no parent; ask the user with `ask_user` without `parent`.".into(),
                        ));
                    };
                    let parent = store.get_project(&parent_id)?;
                    brief.context = Some(format!(
                        "From {}: {}",
                        me.name,
                        brief.context.as_deref().unwrap_or("").trim()
                    ));
                    brief.team = Some(me.id.clone());
                    let key = crate::store::child_decision_key(&me.id, &key);
                    let d = store.ask_from_coordinator(&parent.id, &key, &question, brief, None)?;
                    Ok((parent, d))
                })
                .await?;
                Ok(format!(
                    "Asked in {} (decision {}). The answer wakes you and its coordinator; keep the rest of the work moving.",
                    parent.name, d.number
                ))
            }
            ToolCall::AskUser { parent: true, .. } => Err(CoreError::Invalid(
                "`answers` and `parent` do not go together: a worker's question is asked in this Project".into(),
            )),
            ToolCall::AskUser {
                key,
                question,
                answers,
                ..
            } => {
                let brief = call.brief().unwrap_or_default();
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (key, question) = (key.clone(), question.clone());
                let hold = answers.as_ref().map(|a| a.hold());
                let refused = match answers {
                    Some(a) => format!(
                        "{} has no pending question {}: it was answered or withdrawn. Read `task {}` for what it asks now.",
                        a.task, a.key, a.task
                    ),
                    None => "nothing to ask".into(),
                };
                let d = blocking_refused(refused, move || {
                    store.ask_from_coordinator(&pid, &key, &question, brief, hold.as_deref())
                })
                .await?;
                Ok(match d.task_id {
                    Some(_) => format!(
                        "Asked the user (decision {}) in place of the worker's question; their answer goes to the worker. Keep the rest of the work moving.",
                        d.number
                    ),
                    None => format!(
                        "Asked the user (decision {}). Their answer wakes you; keep the rest of the work moving.",
                        d.number
                    ),
                })
            }
            ToolCall::WithdrawDecision { number, reason } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (n, why) = (*number, reason.clone());
                blocking_refused(format!("there is no decision {n}"), move || {
                    store.withdraw_decision(&pid, n, &why)
                })
                .await?;
                Ok(format!(
                    "Withdrew decision {number}; it is closed in the log."
                ))
            }
            // Retired: the reply already shows in the chat, and a copy here
            // doubled it. `parse` refuses new calls before they get here.
            ToolCall::TellUser { .. } => Err(CoreError::Invalid(
                quark_coordinator::tools::TELL_USER_RETIRED.into(),
            )),
            ToolCall::Recall { key, query } => {
                let memory = self.memory.as_ref().ok_or_else(|| {
                    CoreError::Invalid("memories are not available in this daemon".into())
                })?;
                let given = |s: &Option<String>| {
                    s.as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                };
                let (key, query) = (given(key), given(query));
                let pid = ProjectId::new(ws.project_id.clone());
                let answer = quark_worker::memory::recall(
                    memory.as_ref(),
                    &pid,
                    key.as_deref(),
                    query.as_deref(),
                )
                .await?;
                if !answer.read.is_empty() {
                    quark_worker::ProjectMemory::was_read(
                        memory.as_ref(),
                        &pid,
                        None,
                        &answer.read,
                    )
                    .await;
                }
                Ok(answer.text)
            }
            ToolCall::Remember { fact, replaces } => {
                crate::memory::validate_text(fact).map_err(CoreError::Invalid)?;
                let replaces: Vec<String> = replaces.iter().map(|k| k.trim().into()).collect();
                let near = self.close_to(&ws.project_id, fact, &replaces).await;
                let proposal = NewProposal {
                    task_event_id: None,
                    task_id: None,
                    text: fact.trim().to_string(),
                    evidence: MemoryEvidence::default(),
                    source: MemorySource::Coordinator,
                    change: MemoryChange::Add,
                    target: None,
                    reason: None,
                    replaces,
                };
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let made = blocking(move || store.propose_memory(&pid, proposal)).await?;
                let id = made.map_or(String::new(), |m| format!(" as {}", m.id));
                Ok(format!(
                    "Proposed for Project memory{id}; the user reviews it.{near}"
                ))
            }
            ToolCall::ReviseMemory { key, text, why } => {
                crate::memory::validate_text(text).map_err(CoreError::Invalid)?;
                let proposal = change_proposal(MemoryChange::Revise, key, text, why)?;
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                blocking(move || store.propose_memory(&pid, proposal)).await?;
                Ok(format!(
                    "Proposed revising memory {}; the user reviews it.",
                    key.trim()
                ))
            }
            ToolCall::ForgetMemory { key, why, moved_to } => {
                let why = match moved_to {
                    Some(doc) => format!("{MOVED_TO_DOCS}{}. {why}", doc.trim()),
                    None => why.clone(),
                };
                let proposal = change_proposal(MemoryChange::Forget, key, &why, &why)?;
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                blocking(move || store.propose_memory(&pid, proposal)).await?;
                Ok(format!(
                    "Proposed forgetting memory {}; the user reviews it.",
                    key.trim()
                ))
            }
            ToolCall::MemoryProposals { state } => {
                let all = state.as_deref() == Some("all");
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let mut list = blocking(move || store.list_memory_proposals(&pid, None)).await?;
                if !all {
                    list.retain(|m| m.state.is_open());
                }
                list.reverse();
                Ok(proposal_lines(&list, all))
            }
            ToolCall::RemovePullRequest { url, .. } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let at = url.trim().to_string();
                let pr =
                    blocking_refused(format!("this Project tracks no pull request {at}"), {
                        let at = at.clone();
                        move || store.pull_request_by_url(&pid, &at)
                    })
                    .await?;
                crate::pr_center::remove(&self.store, self.engine.as_ref(), &pr.id)
                    .await
                    .map_err(|e| CoreError::Backend(e.to_string()))?;
                Ok(format!(
                    "Removed {at} from the Project's pull requests and its tasks. A task in review whose other pull requests all landed is done within a minute."
                ))
            }
            ToolCall::MergePullRequest {
                url,
                said,
                head,
                cancel,
            } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let at = url.trim().to_string();
                let pr = blocking_refused(format!("this Project tracks no pull request {at}"), {
                    let (store, at) = (store.clone(), at.clone());
                    move || store.pull_request_by_url(&pid, &at)
                })
                .await?;
                if *cancel {
                    let ended = blocking(move || store.cancel_merge_request(&pr.id)).await?;
                    return Ok(if ended {
                        format!("Cancelled: Quark no longer merges {at} on the user's ask. A merge already under way may still finish.")
                    } else {
                        format!("Nothing to cancel: no merge of {at} is waiting on the user's ask.")
                    });
                }
                let said = said.trim().to_string();
                let head = head.as_deref().map(str::trim).map(str::to_string);
                blocking(move || {
                    crate::pr_center::request_merge(&store, &pr, &said, head.as_deref())
                })
                    .await?
                    .map_err(CoreError::Refused)
            }
            ToolCall::ReleaseMerge { url, head } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let at = url.trim().to_string();
                let head = head.trim().to_string();
                let lookup = store.clone();
                let pr = blocking_refused(format!("this Project tracks no pull request {at}"), {
                    let at = at.clone();
                    move || lookup.pull_request_by_url(&pid, &at)
                })
                .await?;
                if pr.head_sha.as_deref() != Some(head.as_str()) {
                    return Err(CoreError::Refused(format!(
                        "{at} is on {}, not {head}: release the head it is on now, or the head the hold names",
                        pr.head_sha.as_deref().unwrap_or("(no head)")
                    )));
                }
                let store = store.clone();
                let released = blocking_refused(
                    format!("{at} was never a draft Quark saw, so it needs no release"),
                    {
                        let id = pr.id.clone();
                        let head = head.clone();
                        move || store.release_approved_head(&id, &head)
                    },
                )
                .await?;
                if !released {
                    return Err(CoreError::Refused(format!(
                        "{at} was never a draft Quark saw, so it needs no release"
                    )));
                }
                Ok(format!(
                    "Released {head} of {at}: standing approval may merge it by itself again. A further push is held again."
                ))
            }
            ToolCall::WithdrawMemory { id, reason } => {
                let reason = reason.trim();
                if reason.len() > 1000 || reason.contains('\n') {
                    return Err(CoreError::Invalid("`reason` is one line".into()));
                }
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (i, r) = (id.trim().to_string(), reason.to_string());
                blocking_refused(format!("there is no memory proposal {id}"), move || {
                    store.withdraw_memory_proposal(&pid, &i, &r)
                })
                .await?;
                Ok(format!(
                    "Withdrew memory proposal {}; it is off the user's review queue and never becomes memory.",
                    id.trim()
                ))
            }
            ToolCall::VetMemory {
                id,
                verdict,
                text,
                replaces,
                issue,
                reason,
            } => {
                let reason = reason.trim();
                if reason.len() > 1000 || reason.contains('\n') {
                    return Err(CoreError::Invalid("`reason` is one line".into()));
                }
                let verdict = match (verdict.as_str(), issue) {
                    ("endorse", _) => {
                        if let Some(t) = text {
                            crate::memory::validate_text(t).map_err(CoreError::Invalid)?;
                        }
                        MemoryVerdict::Endorse {
                            text: text.as_ref().map(|t| t.trim().to_string()),
                            replaces: replaces.iter().map(|k| k.trim().into()).collect(),
                        }
                    }
                    ("file", Some(i)) => MemoryVerdict::File { issue: i.clone() },
                    _ => MemoryVerdict::Drop,
                };
                let told = match &verdict {
                    MemoryVerdict::Endorse { .. } => "sent it on for the user's review",
                    MemoryVerdict::File { .. } => "recorded it as filed; it will not be memory",
                    MemoryVerdict::Drop => "dropped it; it will not be memory",
                };
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (i, r) = (id.trim().to_string(), reason.to_string());
                blocking_refused(format!("there is no memory proposal {id}"), move || {
                    store.vet_memory_proposal(&pid, &i, verdict, &r)
                })
                .await?;
                Ok(format!("Vetted memory proposal {}: {told}.", id.trim()))
            }
            ToolCall::StartTask {
                title,
                brief,
                repo,
                agent,
                rule,
                issue,
                skill,
                ..
            } => {
                let task = NewTask {
                    title: title.clone(),
                    brief: brief.clone(),
                    repo: repo.clone(),
                    agent: agent.as_ref().map(agent_config),
                    rule: rule.clone(),
                    skill: skill.clone(),
                };
                if let Some(issue) = issue {
                    let (store, pid, i) =
                        (self.store.clone(), ws.project_id.clone(), issue.clone());
                    blocking_refused(format!("there is no issue {issue}"), move || {
                        if let Some(team) = store.issue_leaving(&pid, &i)? {
                            return Err(StoreError::Conflict(format!(
                                "{i} is moving to the team {team} in the split under way; its coordinator starts the work."
                            )));
                        }
                        match store.issue_transferring(&pid, &i)? {
                            Some(to) => Err(StoreError::Conflict(format!(
                                "{i} is moving to {to} in the transfer under way; its coordinator starts the work."
                            ))),
                            None => Ok(()),
                        }
                    })
                    .await?;
                }
                let start = match self.engine.start_task(&ws, &task).await {
                    Ok(s) => s,
                    Err(e) => {
                        let e = core(e);
                        return Err(match self.health_note(&ws.project_id).await {
                            Some(note) => with_note(e, &note),
                            None => e,
                        });
                    }
                };
                // The coordinator started this task on its own. The
                // accountable person is the Project's owner as they
                // are NOW (a change of owner since the first task
                // must not keep sending new work to the former
                // owner); older tasks keep their own copy. Only a
                // turn surely opened by one verified person's
                // message would name that person instead — Quark
                // cannot tell that today, so the owner (else the
                // declared person on a Quark without sign-in) is
                // used. A failure to record attribution must not
                // lose the start itself.
                {
                    let (store, pid) = (self.store.clone(), ws.project_id.clone());
                    let tid = start.task_id.clone();
                    if let Err(e) = blocking(move || {
                        let owner = store.project_owner(&pid)?;
                        let local = store.local_person()?;
                        let accountable = crate::store::attribution::accountable_for(
                            None,
                            owner.as_ref(),
                            local.as_ref(),
                        );
                        store.record_task_start(
                            &pid,
                            &tid,
                            crate::store::attribution::StarterInput::Coordinator,
                            &accountable,
                            None,
                        )
                    })
                    .await
                    {
                        tracing::warn!(error = %e, "recording task start attribution failed");
                    }
                }
                let mut out = match (&start.outcome, agent) {
                    (StartOutcome::Escalated { reason }, Some(a)) => {
                        named_cannot_run(&start.task_id, a, reason)
                    }
                    _ => started(&start),
                };
                if let Some(issue) = issue {
                    let (store, pid) = (self.store.clone(), ws.project_id.clone());
                    let (tid, iid) = (start.task_id.clone(), issue.clone());
                    blocking(move || store.link_task_issue(&pid, &tid, &iid)).await?;
                    out.push_str(&format!(
                        " It works on {issue}: Quark claims the issue while the task runs and closes it when the work lands."
                    ));
                }
                if let Some(note) = self.health_note(&ws.project_id).await {
                    out.push_str(&note);
                }
                Ok(out)
            }
            ToolCall::ChooseProfile {
                task,
                agent,
                rule,
                candidate,
                ..
            } => {
                let start = match (agent, rule) {
                    (Some(agent), _) => {
                        self.engine
                            .choose_profile(&ws, task.as_str(), &agent_config(agent))
                            .await
                    }
                    (None, Some(rule)) => {
                        let candidate = candidate.map(|n| n as usize);
                        self.engine
                            .choose_rule(&ws, task.as_str(), rule, candidate)
                            .await
                    }
                    (None, None) => {
                        return Err(CoreError::Invalid("give `rule` or `agent`".into()))
                    }
                }
                .map_err(core)?;
                Ok(picked(&start))
            }
            ToolCall::AckMessage { channel, id } => {
                let channels = self.channels.as_ref().ok_or_else(|| {
                    not_yet("acknowledging a message", "the channels API (slice 7)")
                })?;
                channels.ack(project, channel, id, ANSWERED_BY).await?;
                Ok(format!("Acknowledged {channel} message {id}."))
            }
            ToolCall::PublishArtifact {
                path,
                content,
                name,
                title,
                kind,
                slug,
                summary,
                note,
            } => {
                let kind = match kind.as_deref() {
                    Some(k) => Some(quark_systems::LibraryKind::parse(k).ok_or_else(|| {
                        CoreError::Invalid(format!(
                            "kind is doc, page, diagram, image, data or file, not {k:?}"
                        ))
                    })?),
                    None => None,
                };
                let (file_name, body) = match (path, content) {
                    (Some(p), _) => {
                        let (root, p) = (ws.root.clone(), p.clone());
                        tokio::task::spawn_blocking(move || {
                            crate::artifacts::read_inside(&root, &p)
                        })
                        .await
                        .map_err(|e| CoreError::Backend(e.to_string()))??
                    }
                    (None, Some(c)) => (name.clone().unwrap_or_default(), c.clone().into_bytes()),
                    (None, None) => {
                        return Err(CoreError::Invalid("give `path` or `content`".into()))
                    }
                };
                let changed = crate::artifacts::publish(
                    &self.store,
                    &ws.project_id,
                    crate::artifacts::NewVersion {
                        slug: slug.clone(),
                        title: Some(title.clone()),
                        kind,
                        summary: summary.clone(),
                        note: note.clone(),
                        created_by: "coordinator".into(),
                        file_name,
                        body,
                        ..Default::default()
                    },
                )
                .await?;
                Ok(crate::artifacts::published_line(&changed))
            }
            ToolCall::Artifacts { q, kind } => {
                library_list(
                    &self.store,
                    &ws.project_id,
                    q.clone(),
                    kind.as_deref(),
                    COORDINATOR,
                )
                .await
            }
            ToolCall::ReadArtifact { id, version } => {
                library_read(&self.store, &ws.project_id, id, *version, COORDINATOR).await
            }
            ToolCall::Group {} => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let mut exchanges = HashMap::new();
                if let Some(channels) = &self.channels {
                    let (s, p) = (store.clone(), pid.clone());
                    let teams = blocking(move || s.project_children(p.as_str())).await?;
                    let mine = channels.headed(&ProjectId::new(pid.clone())).await;
                    let now = OffsetDateTime::now_utc();
                    for team in teams {
                        let theirs = channels.headed(&ProjectId::new(team.id.clone())).await;
                        if let Some(x) = exchange(&team.id, &theirs, &mine, now) {
                            exchanges.insert(team.id, x);
                        }
                    }
                }
                blocking(move || group_text(&store, pid.as_str(), &exchanges)).await
            }
            ToolCall::ReportStatus { text } => {
                let (store, pid, said) =
                    (self.store.clone(), ws.project_id.clone(), text.clone());
                let (me, parent, unlinked) = blocking_refused("no parent".into(), move || {
                    let me = store.get_project(&pid)?;
                    let parent = match &me.parent_id {
                        Some(p) => store.get_project(p)?,
                        None => {
                            return Err(StoreError::Conflict(
                                "This Project has no parent to report to.".into(),
                            ))
                        }
                    };
                    let unlinked = crate::link_prompt::for_status(&store, &pid, &said)?;
                    Ok((me, parent, unlinked))
                })
                .await?;
                let channels = self.channels.as_ref().ok_or_else(|| {
                    not_yet("reporting to the parent", "the channels API (slice 7)")
                })?;
                let note = quark_triggers::Inbound::note(
                    me.name.clone(),
                    format!("Status from {} ({}):\n{}", me.name, me.id, text.trim()),
                );
                channels
                    .receive(&ProjectId::new(parent.id.clone()), note)
                    .await?;
                Ok(format!("Told {}'s coordinator.{unlinked}", parent.name))
            }
            ToolCall::GroupMemory { key } => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let holder = blocking_refused("no group".into(), move || {
                    let me = store.get_project(&pid)?;
                    match me.parent_id {
                        Some(p) => store.get_project(&p),
                        None if !store.project_children(&pid)?.is_empty() => Ok(me),
                        None => Err(StoreError::Conflict(
                            "This Project has no group, so no group memory; `recall` reads its own."
                                .into(),
                        )),
                    }
                })
                .await?;
                let issues = self.issues.as_ref().ok_or_else(|| {
                    CoreError::Invalid("memories are not available in this daemon".into())
                })?;
                let all = issues
                    .memories(&holder.id)
                    .await
                    .map_err(|e| CoreError::Backend(e.to_string()))?;
                Ok(match key.as_deref().map(str::trim) {
                    Some(k) => all
                        .iter()
                        .find(|(key, _)| key == k)
                        .map(|(key, v)| format!("{key}: {v}"))
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("{} has no memory {k}", holder.name))
                        })?,
                    None if all.is_empty() => format!("{} has no memories yet.", holder.name),
                    None => {
                        let mut out = format!("{}'s memory, which every team follows:\n", holder.name);
                        for (k, v) in &all {
                            let first = v.lines().next().unwrap_or("").trim();
                            out.push_str(&format!("- {k}: {first}\n"));
                        }
                        out.trim_end().to_string()
                    }
                })
            }
            ToolCall::SendToTeam { team, text } => {
                let (store, pid, name) = (self.store.clone(), ws.project_id.clone(), team.clone());
                let (me, team) = blocking_refused(format!("no team {name}"), move || {
                    Ok((store.get_project(&pid)?, team_of(&store, &pid, &name)?))
                })
                .await?;
                let channels = self.channels.as_ref().ok_or_else(|| {
                    not_yet("messaging a team", "the channels API (slice 7)")
                })?;
                let note = quark_triggers::Inbound::note(
                    me.name.clone(),
                    format!("From {}{FROM_OFFICE}\n{}", me.name, text.trim()),
                );
                channels.receive(&ProjectId::new(team.id.clone()), note).await?;
                Ok(format!("Sent to {}'s coordinator.", team.name))
            }
            ToolCall::SplitPlan {} => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (project, split) =
                    blocking(move || Ok((store.get_project(&pid)?, store.project_split(&pid)?)))
                        .await?;
                let Some(split) = split else {
                    return Ok(
                        "There is no plan to split this Project. Write one with `propose_split` when the user asks."
                            .into(),
                    );
                };
                if let Some(done) = crate::split_brief::done(&split) {
                    return Ok(done);
                }
                // Readable even when it no longer fits, or it could not be mended.
                let what = match self.preview_split(&project, &split.spec).await {
                    Ok(preview) => crate::split_brief::text(&split, &preview),
                    Err(CoreError::Invalid(why)) => format!(
                        "Split plan, revision {} (last changed by {}). It no longer fits the Project and cannot be applied until you revise it: {why}",
                        split.revision, split.updated_by
                    ),
                    Err(e) => return Err(e),
                };
                let teams: Vec<_> = split.spec.targets.iter().map(planned_team).collect();
                let teams = serde_json::to_string(&teams)
                    .map_err(|e| CoreError::Invalid(e.to_string()))?;
                Ok(format!(
                    "{what}\n\nThe whole plan, as `propose_split` takes it. To revise it, send all of `teams` with your changes and revision {}; what you leave out is dropped:\n{teams}",
                    split.revision
                ))
            }
            ToolCall::ProposeSplit {
                teams,
                path,
                revision,
            } => {
                let teams = match path {
                    Some(path) => {
                        let (root, file) = (ws.root.clone(), path.clone());
                        let (_, body) = tokio::task::spawn_blocking(move || {
                            crate::artifacts::read_inside(&root, &file)
                        })
                        .await
                        .map_err(|e| CoreError::Backend(e.to_string()))??;
                        quark_coordinator::tools::teams_in(&body)
                            .map_err(|e| CoreError::Invalid(format!("{path}: {e}")))?
                    }
                    None => teams.clone(),
                };
                let spec = quark_systems::SplitSpec {
                    targets: teams.iter().map(split_target).collect(),
                    parent: None,
                };
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (project, now) =
                    blocking(move || Ok((store.get_project(&pid)?, store.project_split(&pid)?)))
                        .await?;
                if let Some(done) = now.as_ref().and_then(crate::split_brief::done) {
                    return Err(CoreError::Refused(done));
                }
                let preview = self.preview_split(&project, &spec).await?;
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let base = revision.unwrap_or(0);
                let split = blocking_refused("this Project is gone".into(), move || {
                    store.save_project_split(&pid, base, &spec, COORDINATOR)
                })
                .await?;
                Ok(crate::split_brief::text(&split, &preview))
            }
            ToolCall::TransferPlan {} => {
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let (project, plan, to) = blocking(move || {
                    let plan = store.project_transfer(&pid)?;
                    let to = plan.as_ref().map(|t| {
                        store
                            .get_project(&t.spec.to)
                            .map_or_else(|_| t.spec.to.clone(), |p| p.name)
                    });
                    Ok((store.get_project(&pid)?, plan, to.unwrap_or_default()))
                })
                .await?;
                let Some(plan) = plan else {
                    return Ok(
                        "There is no plan to hand work to another Project. Write one with `propose_transfer` when the user asks."
                            .into(),
                    );
                };
                if let Some(done) = crate::transfer_brief::done(&plan, &to) {
                    return Ok(done);
                }
                // Readable even when it no longer fits, or it could not be mended.
                let what = match self.preview_transfer(&project, &plan.spec).await {
                    Ok(preview) => crate::transfer_brief::text(&plan, &preview),
                    Err(CoreError::Invalid(why)) => format!(
                        "Transfer plan, revision {} (last changed by {}). It no longer fits and cannot be applied until you revise it: {why}",
                        plan.revision, plan.updated_by
                    ),
                    Err(e) => return Err(e),
                };
                let whole = serde_json::to_string(&planned_transfer(&plan.spec))
                    .map_err(|e| CoreError::Invalid(e.to_string()))?;
                Ok(format!(
                    "{what}\n\nThe whole plan, as `propose_transfer` takes it. To revise it, send all of `plan` with your changes and revision {}; what you leave out is dropped:\n{whole}",
                    plan.revision
                ))
            }
            ToolCall::ProposeTransfer { plan, revision } => {
                let (store, pid, plan) =
                    (self.store.clone(), ws.project_id.clone(), plan.clone());
                let (project, now) =
                    blocking(move || Ok((store.get_project(&pid)?, store.project_transfer(&pid)?)))
                        .await?;
                if now.is_some_and(|t| t.state == quark_systems::SplitState::Applying) {
                    return Err(CoreError::Refused(
                        "The last transfer is being applied. The user finishes or undoes it first."
                            .into(),
                    ));
                }
                let spec = transfer_spec(&self.store, &ws.project_id, &plan)?;
                let preview = self.preview_transfer(&project, &spec).await?;
                let (store, pid) = (self.store.clone(), ws.project_id.clone());
                let base = revision.unwrap_or(0);
                let plan = blocking_refused("this Project is gone".into(), move || {
                    store.save_project_transfer(&pid, base, &spec, COORDINATOR)
                })
                .await?;
                Ok(crate::transfer_brief::text(&plan, &preview))
            }
            ToolCall::Handoff {
                team,
                title,
                description,
                issue_type,
                priority,
                labels,
            } => {
                let (store, pid, name) = (self.store.clone(), ws.project_id.clone(), team.clone());
                let (me, team) = blocking_refused(format!("no team {name}"), move || {
                    Ok((store.get_project(&pid)?, team_of(&store, &pid, &name)?))
                })
                .await?;
                let issues = self.issues.as_ref().ok_or_else(|| {
                    CoreError::Invalid("issues are not available in this daemon".into())
                })?;
                let new = quark_systems::NewIssue {
                    title: title.trim().to_string(),
                    description: description.clone().unwrap_or_default(),
                    issue_type: issue_type.clone(),
                    priority: *priority,
                    labels: labels.clone(),
                    blocked_by: Vec::new(),
                    parent: None,
                };
                crate::beads::validate_drafts(&[crate::issues::draft_of(&new)])
                    .map_err(CoreError::Invalid)?;
                let provider = issues.provider(&team.id);
                let id = crate::issues::create_one(
                    provider.as_ref(),
                    &new,
                    &issues.coordinator(&ws.project_id),
                )
                .await
                .map_err(|e| CoreError::Refused(e.to_string()))?;
                if let Some(channels) = &self.channels {
                    let note = quark_triggers::Inbound::note(
                        me.name.clone(),
                        format!(
                            "{} handed you {id}: {}. Read it with `issue {id}`.",
                            me.name,
                            new.title
                        ),
                    );
                    if let Err(e) = channels.receive(&ProjectId::new(team.id.clone()), note).await {
                        tracing::warn!(team = %team.id, error = %e, "could not tell the team about a handoff");
                    }
                }
                Ok(format!("Filed {id} in {}: {}.", team.name, new.title))
            }
            ToolCall::ResolveComment { id, note } => {
                let (store, pid, id) = (
                    self.store.clone(),
                    ws.project_id.clone(),
                    id.trim().to_string(),
                );
                let note = note
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string);
                let c = blocking_refused(format!("there is no comment {id}"), move || {
                    store.resolve_comment(&pid, &id, "coordinator", note.as_deref(), true)
                })
                .await?;
                Ok(format!(
                    "Resolved comment {}; the user sees your note on it.",
                    c.id
                ))
            }
            ToolCall::ReadSideChat { id, question } => {
                let chats = self.side_chats.as_ref().ok_or_else(|| {
                    CoreError::Invalid("side chats are off in this daemon".into())
                })?;
                let answer = chats
                    .ask_for_coordinator(&ws.project_id, id.trim(), question)
                    .await
                    .map_err(side_chat_error)?;
                Ok(format!("Side chat {} answers:\n{answer}", id.trim()))
            }
            ToolCall::SideChatStatus { id, text } => {
                let chats = self.side_chats.as_ref().ok_or_else(|| {
                    CoreError::Invalid("side chats are off in this daemon".into())
                })?;
                chats
                    .status(&ws.project_id, id.trim(), text)
                    .await
                    .map_err(side_chat_error)?;
                Ok(format!(
                    "Noted on side chat {}'s trail; the user sees it there.",
                    id.trim()
                ))
            }
            ToolCall::Issues { .. }
            | ToolCall::Issue { .. }
            | ToolCall::CreateIssue { .. }
            | ToolCall::UpdateIssue { .. } => unreachable!("answered above"),
            // The coordinator answers it from the Project's prompt.
            ToolCall::LoadSkill { .. } => Err(CoreError::Invalid(
                "load_skill is answered by the coordinator".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use quark_core::TaskId;
    use quark_systems::{CreateProject, DecisionState, TaskState};

    use super::*;
    use crate::engine::{FleetSnapshot, Hold, StatusEntry, StubEngine, StubWrite};

    fn setup() -> (Arc<Store>, Arc<StubEngine>, ProjectId) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let p = store
            .create_project(CreateProject {
                name: "Quark".into(),
                goal: None,
                workspace_path: Some("/ws".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        let engine = Arc::new(StubEngine::new());
        (store, engine, ProjectId::new(p.id))
    }

    fn task(id: &str, state: TaskState) -> EngineTask {
        EngineTask {
            id: id.into(),
            title: format!("{id} title"),
            kind: None,
            state,
            state_note: Some("note".into()),
            state_source: None,
            harness: None,
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            warnings: Vec::new(),
            session_ended: false,
        }
    }

    #[test]
    fn process_only_line_only_when_there_is_something_to_say() {
        use quark_systems::ProcessOnlyState as S;
        assert_eq!(
            process_only_line(&quark_systems::ProcessOnly::wrapped()).as_deref(),
            Some("This worker runs with its own process list.")
        );
        assert_eq!(
            process_only_line(&quark_systems::ProcessOnly::fallback(
                "no bubblewrap".into()
            ))
            .as_deref(),
            Some(
                "This worker runs without its own process list although the setting is on: no bubblewrap"
            )
        );
        assert_eq!(process_only_line(&quark_systems::ProcessOnly::off()), None);
        assert_eq!(
            process_only_line(&quark_systems::ProcessOnly::unknown()),
            None
        );
        // A fallback without a reason still says so, without a colon.
        assert_eq!(
            process_only_line(&quark_systems::ProcessOnly {
                state: S::Fallback,
                reason: None,
            })
            .as_deref(),
            Some("This worker runs without its own process list although the setting is on.")
        );
    }

    #[test]
    fn task_line_says_a_worker_is_working_on_its_last_steer() {
        let mut working = task("t1", TaskState::Running);
        working.steer_working_since = Some(std::time::SystemTime::now());
        working.unanswered_since = Some(std::time::SystemTime::now());
        assert_eq!(
            task_line(&working),
            "t1 [running] t1 title: note [working on the last steer for 0s]"
        );
        let waiting = task("t1", TaskState::InReview);
        assert_eq!(task_line(&waiting), "t1 [in_review] t1 title: note");
    }

    #[tokio::test]
    async fn reads_steers_answers_and_controls_go_to_the_engine() {
        let (store, engine, p) = setup();
        engine.set_snapshot(FleetSnapshot {
            tasks: vec![task("t1", TaskState::NeedsDecision)],
        });
        engine.push_status(
            "t1",
            StatusEntry {
                kind: "needs-decision".into(),
                decision_key: Some("schema".into()),
                note: "v14 or v15?".into(),
                raw: "needs-decision [key=schema]: v14 or v15?".into(),
            },
        );
        engine.set_holds(vec![Hold {
            id: "t1:schema".into(),
            task_id: Some("t1".into()),
            question: "v14 or v15?".into(),
            ..Default::default()
        }]);
        let hands = EngineHands::new(store, engine.clone());
        let t1 = TaskId::from("t1");

        let fleet = hands.run(&p, &ToolCall::Fleet {}).await.unwrap();
        assert_eq!(fleet, "t1 [needs_decision] t1 title: note");
        let one = hands
            .run(&p, &ToolCall::Task { task: t1.clone() })
            .await
            .unwrap();
        assert!(one.contains("needs-decision [key=schema]"), "{one}");
        engine.set_screen(
            "t1",
            " Allow execution of: 'make'?\n ● 1. Yes\n   2. No\n\n\n",
        );
        let screen = hands
            .run(&p, &ToolCall::Screen { task: t1.clone() })
            .await
            .unwrap();
        assert_eq!(
            screen,
            "t1's screen:\n```\n Allow execution of: 'make'?\n ● 1. Yes\n   2. No\n```"
        );
        assert!(hands
            .run(
                &p,
                &ToolCall::Task {
                    task: TaskId::from("nope")
                }
            )
            .await
            .is_err());

        hands
            .run(
                &p,
                &ToolCall::Steer {
                    task: t1.clone(),
                    text: "rebase first".into(),
                    interrupt: false,
                },
            )
            .await
            .unwrap();
        hands
            .run(
                &p,
                &ToolCall::Answer {
                    task: t1.clone(),
                    key: "schema".into(),
                    answer: "v15".into(),
                },
            )
            .await
            .unwrap();
        hands
            .run(
                &p,
                &ToolCall::Relaunch {
                    task: t1.clone(),
                    note: "pick up from the failing test".into(),
                    agent: Some(Agent {
                        harness: "codex".into(),
                        model: None,
                        effort: Some("high".into()),
                    }),
                },
            )
            .await
            .unwrap();
        hands
            .run(
                &p,
                &ToolCall::Cancel {
                    task: t1,
                    reason: "superseded".into(),
                },
            )
            .await
            .unwrap();
        let writes = engine.writes();
        assert_eq!(
            writes[0],
            StubWrite::Message {
                task_id: "t1".into(),
                text: "rebase first".into()
            }
        );
        assert_eq!(
            writes[1],
            StubWrite::Answer {
                hold_id: "t1:schema".into(),
                answer: "v15".into(),
                answered_by: ANSWERED_BY.into()
            }
        );
        assert!(matches!(
            &writes[2],
            StubWrite::Control { action: TaskControl::Relaunch { harness: Some(h), effort: Some(e), .. }, .. }
                if h == "codex" && e == "high"
        ));
        assert_eq!(
            writes[3],
            StubWrite::Control {
                task_id: "t1".into(),
                action: TaskControl::Cancel
            }
        );
    }

    #[tokio::test]
    async fn cancelling_a_queued_task_says_it_had_not_started() {
        let (store, engine, p) = setup();
        let snapshot = FleetSnapshot {
            tasks: vec![task("t1", TaskState::Queued)],
        };
        store.apply_snapshot(p.as_str(), &snapshot).unwrap();
        // An open question on the queued task goes with the cancel.
        store
            .apply_holds(
                p.as_str(),
                &[Hold {
                    id: "t1:k1".into(),
                    task_id: Some("t1".into()),
                    question: "which one?".into(),
                    ..Default::default()
                }],
                "2026-01-01T00:00:00Z",
            )
            .unwrap();
        engine.set_snapshot(snapshot);
        engine.set_queued("t1", true);
        let hands = EngineHands::new(store.clone(), engine.clone());
        let out = hands
            .run(
                &p,
                &ToolCall::Cancel {
                    task: TaskId::from("t1"),
                    reason: "not needed".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            out,
            "Cancelled t1 while it was waiting to start; it will not run. Its 1 open question is withdrawn."
        );
        assert!(store
            .list_decisions(Some(DecisionState::Open))
            .unwrap()
            .is_empty());
        assert!(store.list_decisions(None).unwrap().iter().any(|d| d
            .answer_why
            .as_deref()
            .is_some_and(|w| w.contains("Withdrawn: the task was cancelled"))));
        assert_eq!(
            engine.writes(),
            vec![StubWrite::Control {
                task_id: "t1".into(),
                action: TaskControl::Cancel
            }]
        );
    }

    #[tokio::test]
    async fn clear_tidies_a_finished_task_and_takes_it_out_of_the_fleet() {
        let (store, engine, p) = setup();
        let snapshot = FleetSnapshot {
            tasks: vec![
                task("t1", TaskState::Failed),
                task("t2", TaskState::Running),
            ],
        };
        store.apply_snapshot(p.as_str(), &snapshot).unwrap();
        engine.set_snapshot(snapshot);
        let hands = EngineHands::new(store.clone(), engine.clone());
        let clear = |t: &str, discard: bool| ToolCall::Clear {
            task: TaskId::from(t),
            reason: "done with it".into(),
            discard,
        };

        let refused = hands.run(&p, &clear("t2", false)).await.unwrap_err();
        assert!(matches!(refused, CoreError::Refused(_)), "{refused:?}");
        engine.set_unlanded("t1", true);
        let kept = hands.run(&p, &clear("t1", false)).await.unwrap_err();
        assert!(kept.to_string().contains("uncommitted changes"), "{kept}");
        let out = hands.run(&p, &clear("t1", true)).await.unwrap();
        assert!(out.starts_with("Cleared t1"), "{out}");
        assert!(out.contains("discarded"), "{out}");
        assert!(engine.writes().contains(&StubWrite::DiscardWorktree {
            task_id: "t1".into()
        }));
        assert!(matches!(
            hands.run(&p, &clear("nope", false)).await,
            Err(CoreError::NotFound(_))
        ));

        let fleet = hands.run(&p, &ToolCall::Fleet {}).await.unwrap();
        assert_eq!(fleet, "t2 [running] t2 title: note");
    }

    #[tokio::test]
    async fn ask_user_and_remember_land_in_the_store_and_tell_user_is_refused() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        let ask = ToolCall::parse(
            "ask_user",
            &serde_json::json!({
                "key": "storage",
                "question": "SQLite or Postgres?",
                "context": "v1 stores a few thousand rows.",
                "options": ["SQLite", {"label": "Postgres", "consequence": "needs a server"}],
                "recommended": "SQLite",
                "recommended_why": "no server to run"
            }),
        )
        .unwrap();
        let out = hands.run(&p, &ask).await.unwrap();
        assert!(out.contains("decision 1"), "{out}");
        let open = store
            .list_project_decisions(Some(p.as_str()), Some(DecisionState::Open))
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].question, "SQLite or Postgres?");
        assert_eq!(open[0].brief.asked_by.as_deref(), Some("coordinator"));
        assert_eq!(open[0].brief.recommended.as_deref(), Some("SQLite"));
        assert_eq!(open[0].brief.options.len(), 2);

        // The reply already shows in the chat; tell_user only doubled it.
        assert!(hands
            .run(
                &p,
                &ToolCall::TellUser {
                    text: "PR #12 merged.".into(),
                },
            )
            .await
            .is_err());
        hands
            .run(
                &p,
                &ToolCall::Remember {
                    fact: "Run cargo nextest, not cargo test.".into(),
                    replaces: Vec::new(),
                },
            )
            .await
            .unwrap();
        let proposals = store.list_memory_proposals(p.as_str(), None).unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].source, MemorySource::Coordinator);
        assert!(engine.writes().is_empty());
    }

    #[tokio::test]
    async fn the_coordinator_plans_a_split_it_cannot_apply() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid) = crate::artifacts::tests::project_with_repo(dir.path());
        let (engine, p) = (Arc::new(StubEngine::new()), ProjectId::new(pid));
        let home = tempfile::tempdir().unwrap();
        // Without bd there are no issues, and the rest of a plan still works.
        let beads = crate::beads::Beads::new(Some("/nowhere/bd".into()), String::new());
        let hands = EngineHands::new(store.clone(), engine.clone()).with_issues(
            crate::issues::Issues::new(Arc::new(beads), store.clone(), home.path().into()),
        );
        let run = |name: &str, args: serde_json::Value| {
            let call = ToolCall::parse(name, &args).unwrap();
            let (hands, p) = (&hands, &p);
            async move { hands.run(p, &call).await }
        };
        let none = run("split_plan", serde_json::json!({})).await.unwrap();
        assert!(none.contains("no plan"), "{none}");
        let plan = serde_json::json!({"teams": [{"name": "Engine"}, {"name": "Lake"}]});
        let said = run("propose_split", plan.clone()).await.unwrap();
        assert!(said.contains("revision 1"), "{said}");
        assert!(said.contains("Only the user can apply"), "{said}");
        let read = run("split_plan", serde_json::json!({})).await.unwrap();
        assert!(read.starts_with(&said), "{read}");
        // A person's change comes back whole, ready to revise.
        let spec: quark_systems::SplitSpec = serde_json::from_value(serde_json::json!({
            "targets": [
                {"name": "Engine", "goal": "Serve reads.", "labels": ["engine"], "repos": [],
                 "instructions": "Keep it fast."},
                {"name": "Lake"}
            ]
        }))
        .unwrap();
        store
            .save_project_split(p.as_str(), 1, &spec, "Dana")
            .unwrap();
        let read = run("split_plan", serde_json::json!({})).await.unwrap();
        let teams: serde_json::Value = serde_json::from_str(read.lines().last().unwrap()).unwrap();
        let again = serde_json::json!({"revision": 2, "teams": teams});
        run("propose_split", again).await.unwrap();
        let kept = store.project_split(p.as_str()).unwrap().unwrap();
        assert_eq!((kept.revision, &kept.spec), (3, &spec));
        // The same teams from a file, for lists too long to send.
        let ws = store.get_project(p.as_str()).unwrap().workspace_path;
        let ws = std::path::PathBuf::from(ws.unwrap());
        std::fs::write(ws.join("split.json"), teams.to_string()).unwrap();
        let file = |path: &str| serde_json::json!({"revision": 3, "path": path});
        run("propose_split", file("split.json")).await.unwrap();
        let from_file = store.project_split(p.as_str()).unwrap().unwrap();
        assert_eq!((from_file.revision, from_file.spec), (4, kept.spec));
        std::fs::write(ws.join("split.json"), r#"[{"nam": "Lake"}]"#).unwrap();
        let err = run("propose_split", file("split.json")).await.unwrap_err();
        assert!(err.to_string().contains("split.json"), "{err}");
        let err = run("propose_split", file("/etc/hosts")).await.unwrap_err();
        assert!(err.to_string().contains("outside"), "{err}");
        // A plan the Project outgrew can still be read and mended.
        let gone: quark_systems::SplitSpec = serde_json::from_value(serde_json::json!({
            "targets": [{"name": "Engine", "issues": ["x-9"]}]
        }))
        .unwrap();
        store
            .save_project_split(p.as_str(), 4, &gone, "Dana")
            .unwrap();
        let read = run("split_plan", serde_json::json!({})).await.unwrap();
        assert!(read.contains("no longer fits"), "{read}");
        assert!(read.contains("revision 5"), "{read}");
        assert!(
            read.ends_with(r#"[{"name":"Engine","issues":["x-9"]}]"#),
            "{read}"
        );
        // Naming what is not there, and writing over a plan unread.
        let bad =
            serde_json::json!({"revision": 5, "teams": [{"name": "Lake", "issues": ["x-1"]}]});
        let err = run("propose_split", bad).await.unwrap_err();
        assert!(err.to_string().contains("x-1"), "{err}");
        let err = run("propose_split", plan).await.unwrap_err();
        assert!(err.to_string().contains("read it again"), "{err}");

        store
            .start_split(p.as_str(), 5, &Default::default())
            .unwrap();
        store.finish_split(p.as_str()).unwrap();
        let edit = serde_json::json!({"revision": 5, "teams": [{"name": "Lake"}]});
        assert!(run("propose_split", edit).await.is_err());
        let read = run("split_plan", serde_json::json!({})).await.unwrap();
        assert!(read.contains("was split"), "{read}");
    }

    #[tokio::test]
    async fn the_coordinator_plans_a_transfer_it_cannot_apply() {
        let (store, engine, p) = setup();
        let home = tempfile::tempdir().unwrap();
        let beads = crate::beads::Beads::new(Some("/nowhere/bd".into()), String::new());
        let hands = EngineHands::new(store.clone(), engine.clone()).with_issues(
            crate::issues::Issues::new(Arc::new(beads), store.clone(), home.path().into()),
        );
        let run = |name: &str, args: serde_json::Value| {
            let call = ToolCall::parse(name, &args).unwrap();
            let (hands, p) = (&hands, &p);
            async move { hands.run(p, &call).await }
        };
        let none = run("transfer_plan", serde_json::json!({})).await.unwrap();
        assert!(none.contains("no plan"), "{none}");
        let input = serde_json::from_value(serde_json::json!({"name": "Lake"})).unwrap();
        let lake = store.create_project(input).unwrap().id;
        let merge = serde_json::json!({"plan": {"to": "lake", "merge": true}});
        let said = run("propose_transfer", merge.clone()).await.unwrap();
        assert!(said.contains("Merge into Lake, revision 1"), "{said}");
        assert!(said.contains("Only the user can apply"), "{said}");
        let kept = store.project_transfer(p.as_str()).unwrap().unwrap();
        assert_eq!((kept.spec.to, kept.spec.merge), (lake.clone(), true));

        // It reads back whole, and an unread change is refused.
        let read = run("transfer_plan", serde_json::json!({})).await.unwrap();
        assert!(read.starts_with(&said), "{read}");
        let plan: serde_json::Value = serde_json::from_str(read.lines().last().unwrap()).unwrap();
        let again = serde_json::json!({"revision": 1, "plan": plan});
        run("propose_transfer", again).await.unwrap();
        let err = run("propose_transfer", merge).await.unwrap_err();
        assert!(err.to_string().contains("read it again"), "{err}");
        for (plan, why) in [
            (serde_json::json!({"to": "Nobody", "merge": true}), "Nobody"),
            (
                serde_json::json!({"to": "Lake", "decisions": ["D-9"]}),
                "D-9",
            ),
            (serde_json::json!({"to": "Lake", "issues": ["x-1"]}), "x-1"),
            (serde_json::json!({"to": "Lake"}), "hand over"),
        ] {
            let edit = serde_json::json!({"revision": 2, "plan": plan});
            let err = run("propose_transfer", edit).await.unwrap_err();
            assert!(err.to_string().contains(why), "{why}: {err}");
        }

        store
            .start_transfer(p.as_str(), 2, &Default::default())
            .unwrap();
        let read = run("transfer_plan", serde_json::json!({})).await.unwrap();
        assert!(read.contains("being applied"), "{read}");
        let edit = serde_json::json!({"revision": 2, "plan": {"to": lake, "merge": true}});
        assert!(run("propose_transfer", edit).await.is_err());
    }

    #[tokio::test]
    async fn a_team_reads_its_group_and_asks_in_its_parent() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        let none = hands.run(&p, &ToolCall::Group {}).await.unwrap();
        assert!(none.contains("no group"), "{none}");
        let ask = |parent: bool| {
            ToolCall::parse(
                "ask_user",
                &serde_json::json!({
                    "key": "gateway",
                    "question": "Who owns the gateway routes?",
                    "context": "Two teams change them.",
                    "options": ["Engine", "Agent Access"],
                    "recommended": "Engine",
                    "recommended_why": "it serves them",
                    "parent": parent
                }),
            )
            .unwrap()
        };
        assert!(hands.run(&p, &ask(true)).await.is_err());

        let office = store
            .create_project(CreateProject {
                name: "Tempo".into(),
                goal: Some("Run the program.".into()),
                workspace_path: Some("/office".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        store
            .set_project_parent(p.as_str(), Some(&office.id))
            .unwrap();
        let group = hands.run(&p, &ToolCall::Group {}).await.unwrap();
        assert!(
            group.contains("Tempo") && group.contains("Run the program."),
            "{group}"
        );
        assert!(group.contains("no open decisions"), "{group}");

        let out = hands.run(&p, &ask(true)).await.unwrap();
        assert!(out.contains("Asked in Tempo (decision 1)"), "{out}");
        let there = store
            .list_project_decisions(Some(&office.id), Some(DecisionState::Open))
            .unwrap();
        assert_eq!(there.len(), 1);
        assert_eq!(
            there[0].brief.context.as_deref(),
            Some("From Quark: Two teams change them.")
        );
        assert_eq!(there[0].brief.team.as_deref(), Some(p.as_str()));
        assert!(store
            .list_project_decisions(Some(p.as_str()), None)
            .unwrap()
            .is_empty());
        let group = hands.run(&p, &ToolCall::Group {}).await.unwrap();
        assert!(
            group.contains("D-1: Who owns the gateway routes?"),
            "{group}"
        );
        let office_view = hands
            .run(&ProjectId::new(office.id.clone()), &ToolCall::Group {})
            .await
            .unwrap();
        assert!(office_view.contains("program office of"), "{office_view}");
        assert!(
            office_view.contains("Quark")
                && office_view.contains("[0 tasks under way, 0 open decisions]"),
            "{office_view}"
        );
        let office_p = ProjectId::new(office.id.clone());
        let err = hands
            .run(
                &office_p,
                &ToolCall::SendToTeam {
                    team: "Nobody".into(),
                    text: "hi".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not one of this Project's teams"),
            "{err}"
        );
        // A team has no teams of its own to message.
        assert!(hands
            .run(
                &p,
                &ToolCall::SendToTeam {
                    team: "Tempo".into(),
                    text: "hi".into(),
                },
            )
            .await
            .is_err());

        // Without the channels API there is nowhere to report to.
        assert!(hands
            .run(
                &p,
                &ToolCall::ReportStatus {
                    text: "Writer spike landed.".into()
                }
            )
            .await
            .is_err());
    }

    #[tokio::test]
    async fn the_coordinator_vets_workers_learnings() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        let learned = store
            .propose_memory(
                p.as_str(),
                NewProposal {
                    task_event_id: None,
                    task_id: None,
                    text: "the gateway needs an override".into(),
                    evidence: MemoryEvidence::default(),
                    source: MemorySource::Worker,
                    change: MemoryChange::Add,
                    target: None,
                    reason: None,
                    replaces: Vec::new(),
                },
            )
            .unwrap()
            .unwrap();
        let listed = hands
            .run(&p, &ToolCall::MemoryProposals { state: None })
            .await
            .unwrap();
        assert!(
            listed.contains(&format!(
                "{} [needs your vetting] from the worker",
                learned.id
            )),
            "{listed}"
        );
        let out = hands
            .run(
                &p,
                &ToolCall::VetMemory {
                    id: learned.id.clone(),
                    verdict: "file".into(),
                    text: None,
                    issue: Some("qk-3".into()),
                    reason: "It is a follow-up.".into(),
                    replaces: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert!(out.contains("recorded it as filed"), "{out}");
        let after = store.get_memory_proposal(p.as_str(), &learned.id).unwrap();
        assert_eq!(after.state, MemoryProposalState::Filed);
        assert_eq!(after.issue_id.as_deref(), Some("qk-3"));

        // The user's review queue is the coordinator's to manage too.
        hands
            .run(
                &p,
                &ToolCall::Remember {
                    fact: "The box is up.".into(),
                    replaces: Vec::new(),
                },
            )
            .await
            .unwrap();
        let queued = store
            .list_memory_proposals(p.as_str(), Some(MemoryProposalState::Proposed))
            .unwrap()
            .remove(0);
        let out = hands
            .run(
                &p,
                &ToolCall::VetMemory {
                    id: queued.id.clone(),
                    verdict: "drop".into(),
                    text: None,
                    issue: None,
                    reason: "Snapshot state.".into(),
                    replaces: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert!(out.contains("dropped it"), "{out}");
        assert_eq!(
            store
                .get_memory_proposal(p.as_str(), &queued.id)
                .unwrap()
                .state,
            MemoryProposalState::Withdrawn
        );
    }

    #[tokio::test]
    async fn the_coordinator_publishes_lists_and_reads_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid) = crate::artifacts::tests::project_with_repo(dir.path());
        let p = ProjectId::new(pid.clone());
        let hands = EngineHands::new(store.clone(), Arc::new(StubEngine::new()));
        let publish = |content: &str, note: Option<&str>| ToolCall::PublishArtifact {
            path: None,
            content: Some(content.into()),
            name: Some("options.md".into()),
            title: "Storage options".into(),
            kind: None,
            slug: None,
            summary: Some("A versus B".into()),
            note: note.map(str::to_string),
        };
        let said = hands.run(&p, &publish("# A or B\n", None)).await.unwrap();
        assert!(said.contains("storage-options version 1"), "{said}");
        let said = hands
            .run(&p, &publish("# A or B\n\nPick A.\n", Some("Recommend A")))
            .await
            .unwrap();
        assert!(said.contains("version 2"), "{said}");
        // A file in the workspace, and one outside it.
        let ws = std::path::PathBuf::from(store.get_project(&pid).unwrap().workspace_path.unwrap());
        std::fs::write(ws.join("flow.mmd"), "graph TD; A-->B").unwrap();
        let from_file = ToolCall::PublishArtifact {
            path: Some("flow.mmd".into()),
            content: None,
            name: None,
            title: "Flow".into(),
            kind: None,
            slug: None,
            summary: None,
            note: None,
        };
        assert!(hands.run(&p, &from_file).await.unwrap().contains("diagram"));
        let outside = ToolCall::PublishArtifact {
            path: Some("../../etc/passwd".into()),
            content: None,
            name: None,
            title: "Flow".into(),
            kind: None,
            slug: None,
            summary: None,
            note: None,
        };
        assert!(hands.run(&p, &outside).await.is_err());

        let list = hands
            .run(
                &p,
                &ToolCall::Artifacts {
                    q: None,
                    kind: None,
                },
            )
            .await
            .unwrap();
        assert!(
            list.contains("- storage-options [doc v2] \"Storage options\" by you"),
            "{list}"
        );
        assert!(list.contains("flow [diagram v1]"), "{list}");
        let read = hands
            .run(
                &p,
                &ToolCall::ReadArtifact {
                    id: "storage-options".into(),
                    version: Some(1),
                },
            )
            .await
            .unwrap();
        assert!(read.contains("version 1 of 2"), "{read}");
        assert!(
            read.contains("- v2 by you, ") && read.contains(": Recommend A"),
            "{read}"
        );
        assert!(read.ends_with("# A or B\n"), "{read}");
        assert!(hands
            .run(
                &p,
                &ToolCall::ReadArtifact {
                    id: "nope".into(),
                    version: None
                }
            )
            .await
            .is_err());

        // The user's comment shows in read_artifact until the coordinator resolves it.
        let art = store.get_artifact(&pid, "storage-options").unwrap();
        let anchor = quark_systems::CommentAnchor {
            quote: "Pick A.".into(),
            prefix: None,
            suffix: None,
            element: None,
        };
        let c = store
            .add_artifact_comment(&pid, &art.id, 2, Some(&anchor), "Say why A", "user")
            .unwrap();
        let current = ToolCall::ReadArtifact {
            id: "storage-options".into(),
            version: None,
        };
        let read = hands.run(&p, &current).await.unwrap();
        assert!(
            read.contains(&format!(
                "- {} by the user, v2 on \"Pick A.\": Say why A",
                c.id
            )),
            "{read}"
        );
        let said = hands
            .run(
                &p,
                &ToolCall::ResolveComment {
                    id: c.id.clone(),
                    note: Some("Added the reason in v3".into()),
                },
            )
            .await
            .unwrap();
        assert!(said.contains("Resolved comment"), "{said}");
        let done = &store.artifact_comments(&art.id).unwrap()[0];
        assert_eq!(done.state, quark_systems::CommentState::Resolved);
        assert_eq!(done.resolved_by.as_deref(), Some("coordinator"));
        assert!(!hands
            .run(&p, &current)
            .await
            .unwrap()
            .contains("Open comments"));
        assert!(hands
            .run(
                &p,
                &ToolCall::ResolveComment {
                    id: "cmt_nope".into(),
                    note: None
                }
            )
            .await
            .is_err());
    }

    #[tokio::test]
    async fn the_coordinator_lists_and_withdraws_its_memory_proposals() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        for fact in ["Keep it small.", "The box is up."] {
            hands
                .run(
                    &p,
                    &ToolCall::Remember {
                        fact: fact.into(),
                        replaces: Vec::new(),
                    },
                )
                .await
                .unwrap();
        }
        let list = store.list_memory_proposals(p.as_str(), None).unwrap();
        let (keep, drop) = (list[0].id.clone(), list[1].id.clone());
        store
            .reject_memory_proposal(p.as_str(), &keep, "matt")
            .unwrap();
        let pending = hands
            .run(&p, &ToolCall::MemoryProposals { state: None })
            .await
            .unwrap();
        assert!(
            pending.contains(&drop) && !pending.contains(&keep),
            "{pending}"
        );
        let out = hands
            .run(
                &p,
                &ToolCall::WithdrawMemory {
                    id: drop.clone(),
                    reason: "The box was torn down.".into(),
                },
            )
            .await
            .unwrap();
        assert!(out.starts_with("Withdrew memory proposal"), "{out}");
        let all = hands
            .run(
                &p,
                &ToolCall::MemoryProposals {
                    state: Some("all".into()),
                },
            )
            .await
            .unwrap();
        assert!(all.contains("[rejected: not memory]"), "{all}");
        assert!(
            all.contains("[withdrawn: not memory]") && all.contains("why: The box was torn down."),
            "{all}"
        );
        let none = hands
            .run(&p, &ToolCall::MemoryProposals { state: None })
            .await
            .unwrap();
        assert_eq!(none, "No memory proposals are waiting for review.");
        let refused = hands
            .run(
                &p,
                &ToolCall::WithdrawMemory {
                    id: keep,
                    reason: "x".into(),
                },
            )
            .await;
        assert!(refused.is_err());
        assert!(engine.writes().is_empty());
    }

    #[tokio::test]
    async fn revise_and_forget_memory_are_proposals_for_review() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        let out = hands
            .run(
                &p,
                &ToolCall::ReviseMemory {
                    key: "build-quirk".into(),
                    text: "Run tests with --test-threads=2.".into(),
                    why: "The limit was raised.".into(),
                },
            )
            .await
            .unwrap();
        assert!(out.contains("revising memory build-quirk"), "{out}");
        hands
            .run(
                &p,
                &ToolCall::ForgetMemory {
                    key: "old-stack".into(),
                    why: "The stack was deleted.".into(),
                    moved_to: None,
                },
            )
            .await
            .unwrap();
        let refused = hands
            .run(
                &p,
                &ToolCall::ForgetMemory {
                    key: "--all".into(),
                    why: "x".into(),
                    moved_to: None,
                },
            )
            .await;
        assert!(refused.is_err());
        let proposals = store.list_memory_proposals(p.as_str(), None).unwrap();
        assert_eq!(proposals.len(), 2);
        assert_eq!(proposals[0].change, MemoryChange::Revise);
        assert_eq!(proposals[0].target.as_deref(), Some("build-quirk"));
        assert_eq!(proposals[0].text, "Run tests with --test-threads=2.");
        assert_eq!(
            proposals[0].reason.as_deref(),
            Some("The limit was raised.")
        );
        assert_eq!(proposals[1].change, MemoryChange::Forget);
        assert_eq!(proposals[1].target.as_deref(), Some("old-stack"));
        assert!(engine.writes().is_empty());
    }

    #[tokio::test]
    async fn start_task_and_choose_profile_go_to_the_engines_dispatch() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store.clone(), engine.clone());
        let start = ToolCall::StartTask {
            title: "Fix the parser".into(),
            brief: "It drops trailing commas.".into(),
            repo: Some("app".into()),
            agent: None,
            rule: None,
            user_named: false,
            issue: Some("qk-7".into()),
            skill: None,
        };
        let out = hands.run(&p, &start).await.unwrap();
        assert!(
            out.starts_with("Created stub-1") && out.contains("choose_profile"),
            "{out}"
        );
        assert!(out.contains("It works on qk-7"), "{out}");
        assert_eq!(
            store.task_issue(p.as_str(), "stub-1").unwrap().as_deref(),
            Some("qk-7")
        );
        let choose = ToolCall::ChooseProfile {
            task: TaskId::from("stub-1"),
            agent: Some(Agent {
                harness: "codex".into(),
                model: Some("gpt-5.5".into()),
                effort: Some("high".into()),
            }),
            rule: None,
            candidate: None,
            user_named: true,
        };
        let out = hands.run(&p, &choose).await.unwrap();
        assert_eq!(out, "Started stub-1 on codex gpt-5.5 at high effort.");
        let writes = engine.writes();
        assert!(matches!(
            &writes[0],
            StubWrite::StartTask { task } if task.repo.as_deref() == Some("app") && task.agent.is_none()
        ));
        assert!(matches!(
            &writes[1],
            StubWrite::ChooseProfile { task_id, agent } if task_id == "stub-1" && agent.harness == "codex"
        ));

        // Or the dispatch rule the task fits.
        let by_rule = ToolCall::ChooseProfile {
            task: TaskId::from("stub-1"),
            agent: None,
            rule: Some("rule_1".into()),
            candidate: None,
            user_named: false,
        };
        let out = hands.run(&p, &by_rule).await.unwrap();
        assert_eq!(out, "Started stub-1 on stub-rule_1.");
        assert!(matches!(
            &engine.writes()[2],
            StubWrite::ChooseRule { task_id, rule, candidate: None } if task_id == "stub-1" && rule == "rule_1"
        ));

        // Or one of that rule's own candidates.
        let by_candidate = ToolCall::ChooseProfile {
            task: TaskId::from("stub-1"),
            agent: None,
            rule: Some("Complex".into()),
            candidate: Some(2),
            user_named: false,
        };
        hands.run(&p, &by_candidate).await.unwrap();
        assert!(matches!(
            &engine.writes()[3],
            StubWrite::ChooseRule { rule, candidate: Some(2), .. } if rule == "Complex"
        ));

        // An agent the user named skips the rules.
        let named = ToolCall::StartTask {
            title: "Scout the parser".into(),
            brief: "Find why it drops commas.".into(),
            repo: Some("app".into()),
            agent: Some(Agent {
                harness: "claude".into(),
                model: Some("fable".into()),
                effort: None,
            }),
            rule: None,
            user_named: true,
            issue: None,
            skill: None,
        };
        let out = hands.run(&p, &named).await.unwrap();
        assert_eq!(out, "Started stub-2 on claude fable.");
        assert!(matches!(
            &engine.writes()[4],
            StubWrite::StartTask { task } if task.agent.as_ref().is_some_and(|a| a.harness == "claude")
        ));
        // One that cannot run goes to the user, not to another agent.
        let told = named_cannot_run(
            "stub-2",
            &Agent {
                harness: "claude".into(),
                model: Some("fable".into()),
                effort: None,
            },
            "no signed-in claude account",
        );
        assert!(
            told.contains(
                "the agent the user named, claude fable, cannot run: no signed-in claude account"
            ) && told.contains("ask_user")
                && told.contains("do not swap in another agent"),
            "{told}"
        );

        // An engine without dispatch refuses.
        engine.fail_writes(Some("no"));
        assert!(hands.run(&p, &start).await.is_err());
    }

    #[test]
    fn a_pick_that_escalates_again_says_so() {
        let start = TaskStart {
            task_id: "t1".into(),
            outcome: StartOutcome::Escalated {
                reason: "provider kiro unmeasured (unknown: Not logged in)".into(),
            },
        };
        let out = picked(&start);
        assert!(
            out.starts_with("Your pick for t1 ran, but dispatch still cannot place it: provider kiro unmeasured"),
            "{out}"
        );
        assert_ne!(out, started(&start));
        // It points to the rule's other candidates or the user, never to an
        // agent of the coordinator's own choosing.
        assert!(
            out.contains("`candidate`") && out.contains("ask_user"),
            "{out}"
        );
        assert!(!out.contains("\"agent\""), "{out}");
    }

    #[tokio::test]
    async fn a_team_and_its_program_office_message_each_other() {
        let (store, engine, team) = setup();
        let office = store
            .create_project(CreateProject {
                name: "Tempo".into(),
                goal: None,
                workspace_path: Some("/office".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        store
            .set_project_parent(team.as_str(), Some(&office.id))
            .unwrap();
        let office_p = ProjectId::new(office.id.clone());
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(quark_eventlog::SqliteEventLog::open(dir.path().join("e.db")).unwrap());
        let channels = Arc::new(
            quark_triggers::Engine::open(
                log,
                quark_core::HostId::from("h"),
                Arc::new(quark_triggers::NoEffects),
                Arc::new(quark_triggers::Processes),
            )
            .await
            .unwrap(),
        );
        let hands = EngineHands::new(store, engine).with_channels(Some(channels.clone()));
        let out = hands
            .run(
                &team,
                &ToolCall::ReportStatus {
                    text: "Writer spike landed.".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(out, "Told Tempo's coordinator.");
        let inbox = channels.inbox(&office_p).await;
        assert_eq!(inbox.len(), 1);
        assert!(
            inbox[0].body.contains("Status from Quark"),
            "{:?}",
            inbox[0]
        );
        assert!(inbox[0].body.contains("Writer spike landed."));

        let out = hands
            .run(
                &office_p,
                &ToolCall::SendToTeam {
                    team: "quark".into(),
                    text: "The gateway is yours.".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(out, "Sent to Quark's coordinator.");
        let inbox = channels.inbox(&team).await;
        assert_eq!(inbox.len(), 1);
        assert!(inbox[0].body.contains("From Tempo, your program office"));

        // The office sees that nothing came back, until something does.
        let group = hands.run(&office_p, &ToolCall::Group {}).await.unwrap();
        assert!(
            group.contains("you messaged it just now, no status report since (last one just now)")
                && group.contains("send the message again"),
            "{group}"
        );
        hands
            .run(
                &team,
                &ToolCall::ReportStatus {
                    text: "Took the gateway.".into(),
                },
            )
            .await
            .unwrap();
        let group = hands.run(&office_p, &ToolCall::Group {}).await.unwrap();
        assert!(group.contains("; last status report just now]"), "{group}");
        assert!(!group.contains("send the message again"), "{group}");

        // Handling the notes changes nothing.
        for project in [&office_p, &team] {
            for m in channels.inbox(project).await {
                channels
                    .ack(project, &m.channel, &m.id, "user")
                    .await
                    .unwrap();
            }
        }
        assert_eq!(
            hands.run(&office_p, &ToolCall::Group {}).await.unwrap(),
            group
        );
    }

    #[tokio::test]
    async fn ack_message_marks_the_inbox_message_handled() {
        let (store, engine, p) = setup();
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(quark_eventlog::SqliteEventLog::open(dir.path().join("e.db")).unwrap());
        let channels = Arc::new(
            quark_triggers::Engine::open(
                log,
                quark_core::HostId::from("h"),
                Arc::new(quark_triggers::NoEffects),
                Arc::new(quark_triggers::Processes),
            )
            .await
            .unwrap(),
        );
        let note = quark_triggers::Inbound::note("user", "ship the docs too");
        let id = note.id.clone();
        channels.receive(&p, note).await.unwrap();
        let hands = EngineHands::new(store, engine).with_channels(Some(channels.clone()));
        let ack = ToolCall::AckMessage {
            channel: "inbox".into(),
            id: id.clone(),
        };
        hands.run(&p, &ack).await.unwrap();
        assert!(channels.inbox(&p).await.is_empty());
        // Again is a no-op; an unknown message is not found.
        hands.run(&p, &ack).await.unwrap();
        let unknown = ToolCall::AckMessage {
            channel: "inbox".into(),
            id: "nope".into(),
        };
        assert!(matches!(
            hands.run(&p, &unknown).await,
            Err(CoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn what_needs_later_slices_is_refused() {
        let (store, engine, p) = setup();
        let hands = EngineHands::new(store, engine);
        let ack = ToolCall::AckMessage {
            channel: "slack".into(),
            id: "m1".into(),
        };
        assert!(matches!(
            hands.run(&p, &ack).await,
            Err(CoreError::Unsupported(_))
        ));
    }

    /// Records what is typed, and when the last of it was.
    #[derive(Default)]
    struct Typed(Mutex<Vec<String>>, Mutex<Option<OffsetDateTime>>);

    #[async_trait]
    impl CoordinatorInput for Typed {
        async fn send(
            &self,
            _: &WorkspaceRef,
            text: &str,
        ) -> std::result::Result<Delivery, ChatError> {
            self.0.lock().unwrap().push(text.to_string());
            *self.1.lock().unwrap() = Some(OffsetDateTime::now_utc());
            Ok(Delivery::Confirmed)
        }

        async fn interrupt(&self, _: &WorkspaceRef) -> std::result::Result<(), ChatError> {
            Ok(())
        }

        fn last_typed(&self, _: &str) -> Option<OffsetDateTime> {
            *self.1.lock().unwrap()
        }
    }

    #[tokio::test]
    async fn memory_that_bears_on_the_work_reaches_the_coordinator() {
        let (store, engine, p) = setup();
        let home = tempfile::tempdir().unwrap();
        let bd = crate::memory_book::tests::fake_bd(
            home.path(),
            p.as_str(),
            &[
                (
                    "gateway-lock",
                    "Two gateway processes on one stack fight over the Glue lock.",
                ),
                ("icons", "Icons squeezed to dots need flex none."),
                (
                    "quark-rule-merge",
                    "Merge your own pull requests once CI is green.",
                ),
            ],
        );
        let memory = Arc::new(
            crate::beads::WorkerMemory::new(Some(bd), home.path().into()).with_store(store.clone()),
        );

        // A wake names what bears on its items, and not again soon after.
        let typed = Arc::new(Typed::default());
        let brain = InputBrain::new(store.clone(), typed.clone()).with_memory(memory.clone());
        let turn = Turn {
            id: format!("{p}#1"),
            items: vec![quark_coordinator::WakeItem {
                source: quark_core::Seq(1),
                task: None,
                need: quark_coordinator::Need::Inbound,
                summary: "the gateway cannot take the Glue lock".into(),
                key: "k".into(),
            }],
            attempt: 1,
        };
        brain.wake(&p, &turn).await.unwrap();
        brain.wake(&p, &turn).await.unwrap();
        let sent = typed.0.lock().unwrap().clone();
        let extra = sent[0].strip_prefix(&turn.briefing()).unwrap();
        assert!(extra.starts_with("- [memory] "), "{extra}");
        assert!(
            extra.contains("\n    `gateway-lock`: Two gateway"),
            "{extra}"
        );
        assert!(
            !extra.contains("icons") && !extra.contains("merge"),
            "{extra}"
        );
        assert_eq!(sent[1], turn.briefing());

        let hands = EngineHands::new(store.clone(), engine).with_memory(memory);
        let recall = |key: Option<&str>, query: Option<&str>| ToolCall::Recall {
            key: key.map(Into::into),
            query: query.map(Into::into),
        };
        let out = hands
            .run(&p, &recall(None, Some("lock gateway")))
            .await
            .unwrap();
        assert!(out.starts_with("## gateway-lock\n"), "{out}");
        hands
            .run(&p, &recall(Some("gateway-lock"), None))
            .await
            .unwrap();
        let book = store.memory_book(p.as_str()).unwrap();
        let reads = |k: &str| book.iter().find(|e| e.key == k).unwrap().reads;
        assert_eq!((reads("gateway-lock"), reads("icons")), (2, 0));

        // A new fact close to one the Project has says so.
        let fact = |replaces: Vec<String>| ToolCall::Remember {
            fact: "The gateway now queues for the Glue lock instead of failing.".into(),
            replaces,
        };
        let out = hands.run(&p, &fact(vec![])).await.unwrap();
        assert!(out.contains("already has `gateway-lock`"), "{out}");
        let out = hands
            .run(&p, &fact(vec!["gateway-lock".into()]))
            .await
            .unwrap();
        assert!(!out.contains("already has"), "{out}");
        let made = store.list_memory_proposals(p.as_str(), None).unwrap();
        assert_eq!(made[1].replaces, ["gateway-lock"]);
    }

    #[tokio::test]
    async fn the_brain_types_the_briefing() {
        let (store, _, p) = setup();
        let typed = Arc::new(Typed::default());
        let brain = InputBrain::new(store, typed.clone());
        let turn = Turn {
            id: format!("{p}#1"),
            items: vec![],
            attempt: 1,
        };
        brain.wake(&p, &turn).await.unwrap();
        assert_eq!(typed.0.lock().unwrap().as_slice(), [turn.briefing()]);
        let none = InputBrain::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(crate::chat::NoSessions),
        );
        assert!(none.wake(&p, &turn).await.is_err());
    }

    #[test]
    fn a_wake_holds_for_a_prompt_a_waiting_message_or_a_running_turn() {
        use time::Duration;
        let now = OffsetDateTime::now_utc();
        let ago = |s: i64| Some(now - Duration::seconds(s));
        // Nothing typed since quarkd started, whatever the log says.
        assert_eq!(hold(now, false, false, false, None, None, false), None);
        assert_eq!(hold(now, false, false, false, None, ago(5), false), None);
        // Typed after the last reported turn end: the turn is running, even
        // through a pause in its transcript shorter than the outbox waits.
        let turn = Some("it is in a turn");
        assert_eq!(hold(now, false, false, false, ago(5), ago(60), false), turn);
        assert_eq!(hold(now, false, false, false, ago(5), None, false), turn);
        assert_eq!(hold(now, false, false, false, ago(5), ago(60), true), turn);
        assert_eq!(
            hold(now, false, false, false, ago(600), ago(900), false),
            turn
        );
        // Its end was reported: the next wake goes in at once.
        assert_eq!(hold(now, false, false, false, ago(5), ago(1), false), None);
        assert_eq!(hold(now, false, false, false, ago(5), ago(5), false), None);
        // No end reported (an interrupted or restarted harness), and still
        // for as long as a queued message waits.
        assert_eq!(hold(now, false, false, false, ago(31), ago(60), true), None);
        assert_eq!(hold(now, false, false, false, ago(31), None, true), None);
        // A prompt on the screen and the user's own waiting message come
        // first, even between turns.
        assert_eq!(
            hold(now, true, false, false, None, None, true),
            Some("a prompt is on its screen")
        );
        assert_eq!(
            hold(now, false, false, true, ago(5), ago(1), true),
            Some("a message from the user goes in first")
        );
        // So does a compaction: `/compact` typed into the wake's turn would
        // be refused.
        assert_eq!(
            hold(now, false, true, false, None, ago(1), true),
            Some("its conversation is being compacted")
        );
    }

    #[tokio::test]
    async fn the_brain_is_ready_between_turns_only() {
        let (store, _, p) = setup();
        let typed = Arc::new(Typed::default());
        let brain = InputBrain::new(store.clone(), typed.clone());
        let ws = WorkspaceRef {
            project_id: p.as_str().into(),
            root: "/ws".into(),
        };
        // Nothing typed yet.
        assert!(brain.ready(&p, None).await);

        // The engine types a note (a changed agent, a memory entry): the
        // coordinator is in a turn until its harness reports the end.
        let before = OffsetDateTime::now_utc();
        typed.send(&ws, "Engine note: Restarted.").await.unwrap();
        assert!(!brain.ready(&p, None).await);
        assert!(!brain.ready(&p, Some(before)).await);
        assert!(brain.ready(&p, Some(OffsetDateTime::now_utc())).await);

        // A message the user queued for the end of that turn goes in before
        // the wake does.
        let ended = Some(OffsetDateTime::now_utc());
        let queued = store
            .new_outbox_message(p.as_str(), "and the docs", OutboxState::Queued)
            .unwrap();
        assert!(!brain.ready(&p, ended).await);
        // Typed in, it starts a turn of its own.
        let sending = store.claim_next_queued(p.as_str()).unwrap().unwrap();
        assert_eq!(sending.id, queued.id);
        typed.send(&ws, &sending.text).await.unwrap();
        store.finish_outbox_delivery(&sending.id, Ok(true)).unwrap();
        assert!(!brain.ready(&p, ended).await);
        assert!(brain.ready(&p, Some(OffsetDateTime::now_utc())).await);
    }
}
