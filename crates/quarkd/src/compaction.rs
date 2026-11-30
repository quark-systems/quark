//! Compacting a Project coordinator's conversation, and how full its
//! context is.
//!
//! A harness compacts on its own only when the context window is nearly
//! full: close to a million tokens on a 1M model, every turn of which reads
//! the whole context again. So Quark compacts earlier. When a coordinator
//! turn ends with its context at the Project's threshold or more (a share
//! of the model's context window, [`CompactionSettings`], default
//! [`COMPACT_AT_PERCENT`]), the engine asks
//! it to wrap up (save what only its conversation holds); when that turn
//! ends, it types the harness's `/compact` with what the summary must keep.
//! Every coordinator harness (Claude Code, Codex, Pi) has `/compact`. The
//! compaction then shows in the conversation as the entry the session log
//! records for it, whoever started it.
//!
//! [`Compactor`] keeps where each coordinator's compaction is, in memory: a
//! restart forgets a compaction under way, and the next full turn starts
//! one again. It also reads each coordinator's newest session log for the
//! context its last turn ended on, for the coordinator's header
//! ([`CoordinatorContext`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use quark_systems::{
    AgentConfig, CompactionPhase, CompactionSettings, CoordinatorContext, Project,
};
use quark_transcript::{locate, read_turns, SessionFormat, SessionRoots, TurnUsage, UsageCursor};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::chat::{ChatError, CoordinatorInput, Delivery};
use crate::coordinator_commands::{self, Asked, CommandError};
use crate::engine::WorkspaceRef;
use crate::store::Store;

/// The share of the context window, in percent, at which Quark compacts a
/// coordinator that has no setting of its own: room is left for the wrap up
/// before the harness would compact on its own.
pub const COMPACT_AT_PERCENT: u8 = 70;

/// The window assumed when Quark does not know the model's.
pub const ASSUMED_WINDOW: u64 = 200_000;

/// What the summary must keep, passed to `/compact`.
pub const KEEP: &str = "Keep the user's standing rules and preferences, the open decisions, \
    every task under way with its id, branch and pull request, what you promised and have not \
    done yet, and what you were about to do next.";

/// How long a `/compact` may go unseen before Quark stops waiting for it.
const COMPACT_TIMEOUT: time::Duration = time::Duration::minutes(15);

/// What follows a coordinator turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Ask for a wrap up: the context holds `tokens`.
    WrapUp {
        tokens: u64,
    },
    /// Type `/compact`.
    Compact,
}

/// Where each coordinator's compaction is, and what its log last said.
#[derive(Debug)]
pub struct Compactor {
    default: CompactionSettings,
    roots: SessionRoots,
    /// IBM Bob's database (`~/.bob/db/bob.db`), where a coordinator on Bob
    /// keeps its conversation, context and model: Bob writes no session log.
    bob_db: PathBuf,
    live: Mutex<HashMap<String, Live>>,
}

#[derive(Debug, Clone)]
struct Live {
    phase: CompactionPhase,
    /// When `phase` began.
    since: OffsetDateTime,
    /// The context when the compaction began.
    before: u64,
    /// The newest log read, and where reading stopped.
    log: Option<(PathBuf, UsageCursor)>,
    context: Option<u64>,
    model: Option<String>,
    /// The model's window as its harness reported it (IBM Bob), which wins
    /// over Quark's own table.
    window: Option<u64>,
    measured_at: Option<String>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            phase: CompactionPhase::Idle,
            since: OffsetDateTime::UNIX_EPOCH,
            before: 0,
            log: None,
            context: None,
            model: None,
            window: None,
            measured_at: None,
        }
    }
}

impl Default for Compactor {
    fn default() -> Self {
        Self::new(
            CompactionSettings {
                auto: true,
                at_percent: COMPACT_AT_PERCENT,
            },
            SessionRoots::default(),
        )
    }
}

impl Compactor {
    pub fn new(default: CompactionSettings, roots: SessionRoots) -> Self {
        Self {
            default,
            roots,
            bob_db: crate::transcripts::default_bob_db(),
            live: Mutex::new(HashMap::new()),
        }
    }

    /// The default threshold from `QUARK_COORDINATOR_COMPACT_AT_PERCENT`,
    /// else [`COMPACT_AT_PERCENT`]; `0` turns automatic compaction off by
    /// default.
    pub fn from_env(roots: SessionRoots) -> Self {
        let at = std::env::var("QUARK_COORDINATOR_COMPACT_AT_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u8>().ok());
        let default = match at {
            Some(0) => CompactionSettings {
                auto: false,
                at_percent: COMPACT_AT_PERCENT,
            },
            Some(p) => CompactionSettings {
                auto: true,
                at_percent: p.min(100),
            },
            None => CompactionSettings {
                auto: true,
                at_percent: COMPACT_AT_PERCENT,
            },
        };
        Self::new(default, roots)
    }

    /// Read coordinators on IBM Bob from Bob's database at `db`.
    pub fn with_bob_db(mut self, db: PathBuf) -> Self {
        self.bob_db = db;
        self
    }

    /// The settings of a Project that never set its own.
    pub fn defaults(&self) -> CompactionSettings {
        self.default
    }

    /// The context size, in tokens, at which a coordinator running `agent`
    /// compacts under `settings`: the share of its window, or of
    /// [`ASSUMED_WINDOW`] when the window is unknown. `None` when off.
    pub fn threshold(
        &self,
        project: &str,
        agent: Option<&AgentConfig>,
        settings: CompactionSettings,
    ) -> Option<u64> {
        let (model, context, window) = self
            .live
            .lock()
            .unwrap()
            .get(project)
            .map(|l| (l.model.clone(), l.context, l.window))
            .unwrap_or_default();
        threshold(agent, model.as_deref(), context, window, settings)
    }

    /// Record a coordinator turn that ended with `context` tokens (when
    /// known), and say what follows it: compacting starts at `at` tokens.
    pub fn turn_ended(&self, project: &str, context: Option<u64>, at: Option<u64>) -> Step {
        self.turn_ended_at(project, context, at, OffsetDateTime::now_utc())
    }

    fn turn_ended_at(
        &self,
        project: &str,
        context: Option<u64>,
        at: Option<u64>,
        now: OffsetDateTime,
    ) -> Step {
        let mut live = self.live.lock().unwrap();
        let l = live.entry(project.to_string()).or_default();
        if let Some(c) = context {
            l.context = Some(c);
            l.measured_at = now.format(&Rfc3339).ok();
        }
        match l.phase {
            // The wrap up's turn: compact now, even if it was turned off
            // meanwhile, since the coordinator was told it would be.
            CompactionPhase::WrappingUp => {
                l.phase = CompactionPhase::Compacting;
                l.since = now;
                return Step::Compact;
            }
            CompactionPhase::Compacting => {
                let shrank = context.is_some_and(|c| c < l.before);
                if !shrank && now - l.since < COMPACT_TIMEOUT {
                    return Step::Nothing;
                }
                l.phase = CompactionPhase::Idle;
                if shrank {
                    return Step::Nothing;
                }
            }
            CompactionPhase::Idle => {}
        }
        match (context, at) {
            (Some(tokens), Some(at)) if at > 0 && tokens >= at => {
                l.phase = CompactionPhase::WrappingUp;
                l.since = now;
                l.before = tokens;
                Step::WrapUp { tokens }
            }
            _ => Step::Nothing,
        }
    }

    /// Note the context a turn ended with, before its threshold is read.
    fn seen(&self, project: &str, context: u64) {
        let mut live = self.live.lock().unwrap();
        live.entry(project.to_string()).or_default().context = Some(context);
    }

    /// The user asked to compact now: no wrap up first.
    fn compact_asked(&self, project: &str) {
        let mut live = self.live.lock().unwrap();
        let l = live.entry(project.to_string()).or_default();
        l.phase = CompactionPhase::Compacting;
        l.since = OffsetDateTime::now_utc();
        l.before = l.context.unwrap_or(u64::MAX);
    }

    /// A step could not be taken: nothing is under way.
    fn failed(&self, project: &str) {
        if let Some(l) = self.live.lock().unwrap().get_mut(project) {
            l.phase = CompactionPhase::Idle;
        }
    }

    /// The coordinator's agent, context and compaction, reading what its
    /// newest session log added since the last call. Blocking.
    pub fn context(
        &self,
        store: &Store,
        project: &Project,
    ) -> crate::store::Result<CoordinatorContext> {
        let compaction = store.compaction_settings(&project.id, self.default)?;
        let last_compaction = store.last_coordinator_compaction(&project.id)?;
        let mut read = self
            .live
            .lock()
            .unwrap()
            .get(&project.id)
            .cloned()
            .unwrap_or_default();
        let on_bob = project
            .agent_config
            .as_ref()
            .is_some_and(|a| crate::engine::engine_harness(&a.harness) == "bob");
        if let Some(root) = &project.workspace_path {
            if on_bob {
                read_bob(&self.bob_db, Path::new(root), &mut read);
            } else {
                read_log(
                    &self.roots,
                    Path::new(root),
                    project.agent_config.as_ref(),
                    &mut read,
                );
            }
        }
        let compacted_at = last_compaction
            .as_ref()
            .and_then(|c| c.at.as_deref())
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok());
        let mut live = self.live.lock().unwrap();
        let l = live.entry(project.id.clone()).or_default();
        l.log = read.log;
        // Bob's database is the whole truth for a coordinator on Bob; what
        // an earlier harness's log said is not its.
        if on_bob || read.measured_at >= l.measured_at {
            (l.context, l.model, l.window, l.measured_at) =
                (read.context, read.model, read.window, read.measured_at);
        }
        // A compaction the log recorded after Quark started one ends it.
        if l.phase == CompactionPhase::Compacting && compacted_at.is_some_and(|t| t >= l.since) {
            l.phase = CompactionPhase::Idle;
        }
        // Compacted after the last turn ended: its size is not known again
        // until the next one ends.
        let measured = l
            .measured_at
            .as_deref()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok());
        let context = match (compacted_at, measured) {
            (Some(c), Some(m)) if c > m => None,
            _ => l.context,
        };
        let agent = project.agent_config.clone();
        let window = l
            .window
            .or_else(|| window_tokens(agent.as_ref(), l.model.as_deref(), context));
        let compact_at = threshold(
            agent.as_ref(),
            l.model.as_deref(),
            context,
            l.window,
            compaction,
        );
        let model_seen = l
            .model
            .clone()
            .filter(|m| agent.as_ref().and_then(|a| a.model.as_deref()) != Some(m.as_str()));
        Ok(CoordinatorContext {
            coordinator_id: project.id.clone(),
            agent_config: agent,
            model_seen,
            context_tokens: context,
            window_tokens: window,
            measured_at: l.measured_at.clone(),
            compaction,
            compact_at_tokens: compact_at,
            compacting: l.phase,
            last_compaction,
            switch: store.latest_switch(&project.id)?,
        })
    }
}

/// Read the turns `l`'s log gained since it was last read, keeping the
/// context and model of the last one. A newer log is read from its start.
fn read_log(roots: &SessionRoots, root: &Path, agent: Option<&AgentConfig>, l: &mut Live) {
    let Some((path, format)) = newest_log(roots, root) else {
        return;
    };
    let cursor = match &l.log {
        Some((p, c)) if *p == path => c.clone(),
        _ => UsageCursor::default(),
    };
    let Ok((turns, next)) = read_turns(&path, &cursor, format, true) else {
        return;
    };
    if let Some((t, context)) = turns
        .iter()
        .rev()
        .find_map(|t| turn_context(t, agent).map(|c| (t, c)))
    {
        l.context = Some(context);
        l.model = turn_model(t).or(l.model.take());
        l.measured_at = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| OffsetDateTime::from(t).format(&Rfc3339).ok());
    }
    l.log = Some((path, next));
}

/// The model of a turn's last call that named one.
fn turn_model(t: &TurnUsage) -> Option<String> {
    t.models
        .iter()
        .rev()
        .map(|m| m.model.clone())
        .find(|m| !m.is_empty())
}

/// How full the context was when turn `t` ended, in tokens: the input of
/// its last call, or, for a harness that reports only a share of the
/// window (Kiro), that share of the window of the turn's model.
pub fn turn_context(t: &TurnUsage, agent: Option<&AgentConfig>) -> Option<u64> {
    t.context.or_else(|| {
        let pct = t.context_percent.filter(|p| p.is_finite() && *p >= 0.0)?;
        let window = window_tokens(agent, turn_model(t).as_deref(), None)?;
        Some((window as f64 * pct / 100.0).round() as u64)
    })
}

/// What Bob's database says about the conversation of the coordinator on
/// Bob in the workspace at `root`: its context, model and window, measured
/// when Bob last wrote the task.
fn read_bob(db: &Path, root: &Path, l: &mut Live) {
    let Some(c) = quark_dispatch::local::bob::conversation(db, root) else {
        return;
    };
    l.context = c.context_tokens;
    l.model = c.model;
    l.window = c.context_window;
    l.measured_at = c
        .updated_ms
        .and_then(|ms| OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok())
        .and_then(|t| t.format(&Rfc3339).ok());
}

/// The context size at which a coordinator compacts under `settings`.
/// `known` is the window its harness reported, if it did.
fn threshold(
    agent: Option<&AgentConfig>,
    model: Option<&str>,
    context: Option<u64>,
    known: Option<u64>,
    settings: CompactionSettings,
) -> Option<u64> {
    if !settings.auto || settings.at_percent == 0 {
        return None;
    }
    let window = known
        .or_else(|| window_tokens(agent, model, context))
        .unwrap_or(ASSUMED_WINDOW);
    Some(window * u64::from(settings.at_percent.min(100)) / 100)
}

/// The newest coordinator session log of the workspace at `root`.
pub fn newest_log(roots: &SessionRoots, root: &Path) -> Option<(PathBuf, SessionFormat)> {
    SessionFormat::COORDINATOR
        .iter()
        .filter_map(|&f| locate(f, root, roots).map(|p| (p, f)))
        .max_by_key(|(p, _)| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
        })
}

/// The context window of the coordinator's model, when Quark knows it,
/// from the providers' published windows (see [`claude_window`]): 1M for
/// current Claude models, 200k for older ones, 272k of input for OpenAI's
/// GPT-5 models. The model its session log names wins over the configured
/// one, which may be an alias. A context seen past a Claude window means
/// the larger window.
pub fn window_tokens(
    agent: Option<&AgentConfig>,
    seen: Option<&str>,
    context: Option<u64>,
) -> Option<u64> {
    let configured = agent
        .and_then(|a| a.model.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    let harness = agent.map(|a| a.harness.as_str()).unwrap_or("");
    let seen = seen.unwrap_or("").to_ascii_lowercase();
    let models: Vec<&str> = [seen.as_str(), configured.as_str()]
        .into_iter()
        .filter(|m| !m.is_empty())
        .collect();
    let window = models
        .iter()
        .find_map(|m| {
            claude_window(m)
                .or_else(|| openai_window(m))
                .or_else(|| gemini_window(m))
        })
        .or_else(|| match harness {
            // The harness's own default model.
            "claude-code" | "claude"
                if models.is_empty() || models.iter().all(|m| *m == "default") =>
            {
                Some(CLAUDE_WINDOW)
            }
            "codex" => Some(GPT5_WINDOW),
            _ => None,
        })?;
    match context {
        Some(c)
            if c > window
                && window < CLAUDE_WINDOW
                && models.iter().any(|m| claude_window(m).is_some()) =>
        {
            Some(CLAUDE_WINDOW)
        }
        Some(c) if c > window => None,
        _ => Some(window),
    }
}

/// Current Claude models' window: Opus and Sonnet from 4.6, Haiku from 5,
/// Fable and Mythos (Anthropic's model overview).
const CLAUDE_WINDOW: u64 = 1_000_000;
/// Older Claude models' window.
const CLAUDE_OLD_WINDOW: u64 = 200_000;
/// GPT-5 models' input window (400k in all, 128k of it output).
const GPT5_WINDOW: u64 = 272_000;

/// A Claude model's window, by id or Claude Code alias: `claude-opus-5-5`,
/// `opus`, `sonnet[1m]`, `anthropic/claude-haiku-4-5`, `claude-3-7-sonnet`.
/// A family named without a version is the latest, so a newer model than
/// Quark knows gets the current window.
fn claude_window(model: &str) -> Option<u64> {
    if model.contains("[1m]") {
        return Some(CLAUDE_WINDOW);
    }
    const FAMILIES: [&str; 5] = ["opus", "sonnet", "haiku", "fable", "mythos"];
    let family = FAMILIES.iter().find(|f| model.contains(*f));
    if family.is_none() && !model.contains("claude") {
        return None;
    }
    // The version: numbers right after the family, or (old ids) right
    // after `claude-`, ignoring a date.
    let numbers = |s: &str| -> Vec<u32> {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|p| !p.is_empty())
            .take_while(|p| p.chars().all(|c| c.is_ascii_digit()) && p.len() < 4)
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    let after = |key: &str| {
        model
            .split_once(key)
            .map(|(_, r)| numbers(r))
            .unwrap_or_default()
    };
    let mut version = family.map(|f| after(f)).unwrap_or_default();
    if version.is_empty() {
        version = after("claude");
    }
    let (major, minor) = match version.as_slice() {
        [] => return Some(CLAUDE_WINDOW),
        [m] => (*m, 0),
        [m, n, ..] => (*m, *n),
    };
    let current = match family.copied() {
        Some("opus" | "sonnet") => (major, minor) >= (4, 6),
        Some("haiku") => major >= 5,
        Some(_) => true,
        None => major >= 5,
    };
    Some(if current {
        CLAUDE_WINDOW
    } else {
        CLAUDE_OLD_WINDOW
    })
}

/// Gemini models' window, as the Antigravity CLI reports it for Gemini 4
/// (`/context`: 1.0M) and Google publishes for Gemini's Pro and Flash.
const GEMINI_WINDOW: u64 = 1_000_000;

/// A Gemini model's window, by the id the Antigravity CLI logs, such as
/// `gemini-4-neon-high` or `gemini-3.8-flash-low`.
fn gemini_window(model: &str) -> Option<u64> {
    let m = model.rsplit('/').next().unwrap_or(model);
    m.starts_with("gemini-").then_some(GEMINI_WINDOW)
}

/// An OpenAI GPT-5 model's input window.
fn openai_window(model: &str) -> Option<u64> {
    let m = model.rsplit('/').next().unwrap_or(model);
    m.starts_with("gpt-5").then_some(GPT5_WINDOW)
}

/// After a coordinator turn that ended with `context` tokens, take the
/// compaction step that follows, in the background.
pub fn after_turn(
    compactor: Arc<Compactor>,
    store: Arc<Store>,
    events: quark_eventlog::SqliteEventLog,
    chat: Arc<dyn CoordinatorInput>,
    project: String,
    context: Option<u64>,
) {
    tokio::spawn(async move {
        let s = store.clone();
        let (id, default) = (project.clone(), compactor.defaults());
        let read = tokio::task::spawn_blocking(move || {
            Ok::<_, crate::store::StoreError>((
                s.compaction_settings(&id, default)?,
                s.get_project(&id)?.agent_config,
            ))
        })
        .await;
        let (settings, agent) = match read {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                tracing::warn!(%project, error = %e, "could not read compaction settings");
                return;
            }
            Err(_) => return,
        };
        if let Some(c) = context {
            // The window follows the size seen, so read it with this turn's.
            compactor.seen(&project, c);
        }
        let at = compactor.threshold(&project, agent.as_ref(), settings);
        match compactor.turn_ended(&project, context, at) {
            Step::Nothing => {}
            Step::WrapUp { tokens } => {
                let ran = coordinator_commands::run(
                    &store,
                    &events,
                    chat.as_ref(),
                    &project,
                    quark_systems::CoordinatorCommand::WrapUp,
                    Asked::ContextFull { tokens },
                )
                .await;
                match ran {
                    Ok(_) => {
                        tracing::info!(%project, tokens, "asked the coordinator to wrap up before compacting")
                    }
                    Err(e) => {
                        compactor.failed(&project);
                        tracing::warn!(%project, error = %e, "could not ask the coordinator to wrap up");
                    }
                }
            }
            Step::Compact => match compact(&store, chat.as_ref(), &project).await {
                Ok(_) => tracing::info!(%project, "asked the coordinator's harness to compact"),
                Err(e) => {
                    compactor.failed(&project);
                    tracing::warn!(%project, error = %e, "could not compact the coordinator");
                }
            },
        }
    });
}

/// Compact the coordinator now, without a wrap up first. Types `/compact`
/// in the background, since its harness takes a while to record it.
pub async fn compact_now(
    compactor: Arc<Compactor>,
    store: Arc<Store>,
    chat: Arc<dyn CoordinatorInput>,
    project: String,
) -> Result<(), CommandError> {
    let s = store.clone();
    let id = project.clone();
    let p = tokio::task::spawn_blocking(move || s.get_project(&id))
        .await
        .map_err(|e| ChatError::Failed(e.to_string()))??;
    if p.workspace_path.is_none() {
        return Err(CommandError::NoWorkspace);
    }
    compactor.compact_asked(&project);
    tokio::spawn(async move {
        if let Err(e) = compact(&store, chat.as_ref(), &project).await {
            compactor.failed(&project);
            tracing::warn!(%project, error = %e, "could not compact the coordinator");
        }
    });
    Ok(())
}

/// Type `/compact` into the coordinator's session.
async fn compact(
    store: &Arc<Store>,
    chat: &dyn CoordinatorInput,
    project: &str,
) -> Result<Delivery, CommandError> {
    let s = store.clone();
    let id = project.to_string();
    let p = tokio::task::spawn_blocking(move || s.get_project(&id))
        .await
        .map_err(|e| ChatError::Failed(e.to_string()))??;
    let Some(root) = p.workspace_path else {
        return Err(CommandError::NoWorkspace);
    };
    let ws = WorkspaceRef {
        project_id: p.id,
        root: PathBuf::from(root),
    };
    Ok(chat
        .send(&ws, &compact_command(p.agent_config.as_ref()))
        .await?)
}

/// What compacts the coordinator's harness: `/compact` with what to keep,
/// or bare for Kiro, whose `/compact` takes no instructions (the wrap up
/// before it has saved what matters).
fn compact_command(agent: Option<&AgentConfig>) -> String {
    match agent.map(|a| crate::engine::engine_harness(&a.harness)) {
        Some("kiro") => "/compact".to_string(),
        _ => format!("/compact {KEEP}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Option<u64> = Some(100);

    #[test]
    fn a_full_turn_wraps_up_then_compacts_then_waits_for_it_to_shrink() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        assert_eq!(c.turn_ended_at("p", Some(90), ON, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(120), ON, t0),
            Step::WrapUp { tokens: 120 }
        );
        // The wrap up's own turn.
        assert_eq!(c.turn_ended_at("p", Some(130), ON, t0), Step::Compact);
        // Still full: the compaction has not shown yet.
        assert_eq!(c.turn_ended_at("p", Some(135), ON, t0), Step::Nothing);
        // Smaller: compacted, and nothing more until it fills again.
        assert_eq!(c.turn_ended_at("p", Some(20), ON, t0), Step::Nothing);
        assert_eq!(c.turn_ended_at("p", Some(60), ON, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(101), ON, t0),
            Step::WrapUp { tokens: 101 }
        );
    }

    #[test]
    fn a_coordinator_on_bob_reads_its_context_model_and_window_from_bob() {
        use quark_systems::CreateProject;
        let dir = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(dir.path()).unwrap().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let db = dir.path().join("bob.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT,
             directory TEXT, env TEXT, costs TEXT, created_at INTEGER, updated_at INTEGER,
             task_type TEXT NOT NULL DEFAULT 'normal');",
        )
        .unwrap();
        con.execute(
            "INSERT INTO tasks VALUES ('t', ?1, NULL, '', ?2, ?3, 0, 1794872480803, 'normal')",
            rusqlite::params![
                format!("file:{}", ws.display()),
                r#"{"model":{"id":"premium-ide","contextWindow":270000}}"#,
                r#"{"cost":0.43,"contextTokens":54000}"#
            ],
        )
        .unwrap();
        drop(con);
        let store = Store::open_in_memory().unwrap();
        let project = store
            .create_project(CreateProject {
                name: "Gluon".into(),
                goal: None,
                workspace_path: Some(ws.display().to_string()),
                repos: vec![],
                // Switched from Claude Code: no model or effort of its own.
                agent_config: Some(AgentConfig {
                    harness: "bob".into(),
                    model: None,
                    effort: None,
                    pool: None,
                }),
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        let c = Compactor::default().with_bob_db(db);
        // What the Claude Code coordinator's log said before the switch.
        c.seen(&project.id, 110_000);
        let ctx = c.context(&store, &project).unwrap();
        assert_eq!(ctx.context_tokens, Some(54_000));
        assert_eq!(ctx.model_seen.as_deref(), Some("premium-ide"));
        assert_eq!(ctx.window_tokens, Some(270_000));
        // 80% by default of Bob's window, not of a 1M Claude window.
        assert_eq!(
            ctx.compact_at_tokens,
            Some(270_000 * u64::from(ctx.compaction.at_percent) / 100)
        );
        assert_eq!(
            c.threshold(&project.id, project.agent_config.as_ref(), ctx.compaction),
            ctx.compact_at_tokens
        );
    }

    #[test]
    fn a_coordinator_on_kiro_reads_its_context_as_a_share_of_the_window() {
        use quark_systems::CreateProject;
        let dir = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(dir.path()).unwrap().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let kiro = dir.path().join("kiro");
        let sess = kiro.join("sessions/abc/sess_1");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(
            sess.join("session.json"),
            serde_json::json!({"id": "sess_1", "modelId": "claude-opus-5.5",
                "workspacePaths": [ws.display().to_string()]})
            .to_string(),
        )
        .unwrap();
        let lines = [
            serde_json::json!({"id": "u1", "timestamp": "2026-11-30T21:31:20Z",
                "payload": {"type": "user", "content": "wake"}}),
            serde_json::json!({"id": "m1", "payload": {"type": "session_metadata",
                "key": "contextUsage", "value": {"usagePercentage": 74.5}}}),
            serde_json::json!({"id": "s1", "payload": {"type": "usage_summary",
                "executionId": "e1", "promptTurnSummaries": [{"unit": "credit", "usage": 2.5}]}}),
            serde_json::json!({"id": "x1", "payload": {"type": "turn_end", "executionId": "e1"}}),
        ];
        let log: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(sess.join("messages.jsonl"), log).unwrap();
        let store = Store::open_in_memory().unwrap();
        let project = store
            .create_project(CreateProject {
                name: "Tempo".into(),
                goal: None,
                workspace_path: Some(ws.display().to_string()),
                repos: vec![],
                agent_config: Some(AgentConfig {
                    harness: "kiro".into(),
                    model: Some("claude-opus-5.5".into()),
                    effort: Some("medium".into()),
                    pool: None,
                }),
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        let roots = SessionRoots {
            kiro: vec![kiro],
            ..Default::default()
        };
        let c = Compactor::new(
            CompactionSettings {
                auto: true,
                at_percent: 70,
            },
            roots,
        );
        let ctx = c.context(&store, &project).unwrap();
        assert_eq!(ctx.window_tokens, Some(1_000_000));
        assert_eq!(ctx.context_tokens, Some(745_000));
        assert!(ctx.measured_at.is_some());
        assert_eq!(ctx.compact_at_tokens, Some(700_000));
    }

    #[test]
    fn kiro_compacts_with_a_bare_command() {
        let agent = |harness: &str| AgentConfig {
            harness: harness.into(),
            model: None,
            effort: None,
            pool: None,
        };
        assert_eq!(compact_command(Some(&agent("kiro"))), "/compact");
        assert_eq!(
            compact_command(Some(&agent("claude-code"))),
            format!("/compact {KEEP}")
        );
        assert_eq!(compact_command(None), format!("/compact {KEEP}"));
    }

    #[test]
    fn a_compaction_never_seen_is_given_up_on() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        c.turn_ended_at("p", Some(120), ON, t0);
        c.turn_ended_at("p", Some(120), ON, t0);
        let later = t0 + COMPACT_TIMEOUT + time::Duration::seconds(1);
        assert_eq!(
            c.turn_ended_at("p", Some(125), ON, later),
            Step::WrapUp { tokens: 125 }
        );
    }

    #[test]
    fn off_or_unknown_never_compacts() {
        let c = Compactor::default();
        assert_eq!(c.turn_ended("p", Some(1_000_000), None), Step::Nothing);
        assert_eq!(c.turn_ended("p", None, ON), Step::Nothing);
        assert_eq!(c.turn_ended("p", Some(1_000_000), Some(0)), Step::Nothing);
    }

    #[test]
    fn the_threshold_is_a_share_of_the_window() {
        let at = |percent, model: Option<&str>, context| {
            let agent = AgentConfig {
                harness: "claude-code".into(),
                model: model.map(Into::into),
                effort: None,
                pool: None,
            };
            let s = CompactionSettings {
                auto: true,
                at_percent: percent,
            };
            threshold(Some(&agent), None, context, None, s)
        };
        // Claude Code's default model: 1M.
        assert_eq!(at(70, None, None), Some(700_000));
        assert_eq!(at(70, Some("claude-haiku-4-5"), None), Some(140_000));
        // Seen past 200k: a 1M window.
        assert_eq!(
            at(50, Some("claude-haiku-4-5"), Some(300_000)),
            Some(500_000)
        );
        assert_eq!(at(0, None, None), None);
        let off = CompactionSettings {
            auto: false,
            at_percent: 70,
        };
        assert_eq!(threshold(None, None, None, None, off), None);
        // Unknown window: the assumed one.
        let pi = AgentConfig {
            harness: "pi".into(),
            model: Some("kimi-k2".into()),
            effort: None,
            pool: None,
        };
        let s = CompactionSettings {
            auto: true,
            at_percent: 50,
        };
        assert_eq!(threshold(Some(&pi), None, None, None, s), Some(100_000));
    }

    #[test]
    fn the_window_follows_the_model() {
        let agent = |harness: &str, model: Option<&str>| AgentConfig {
            harness: harness.into(),
            model: model.map(Into::into),
            effort: None,
            pool: None,
        };
        // An agy coordinator's Gemini model, as its transcript names it.
        let g = agent("antigravity", None);
        assert_eq!(
            window_tokens(Some(&g), Some("gemini-4-neon-high"), Some(15_000)),
            Some(1_000_000)
        );
        assert_eq!(window_tokens(Some(&g), None, None), None);
        // Claude Code's default and its aliases are current models: 1M.
        let a = agent("claude-code", None);
        assert_eq!(window_tokens(Some(&a), None, Some(50_000)), Some(1_000_000));
        for m in [
            "opus",
            "sonnet",
            "haiku",
            "opus[1m]",
            "claude-opus-5-5",
            "claude-sonnet-4-6",
            "claude-haiku-5-5",
            "claude-fable-5-1",
            "anthropic/claude-opus-4-8",
        ] {
            assert_eq!(
                window_tokens(Some(&agent("claude-code", Some(m))), None, None),
                Some(1_000_000),
                "{m}"
            );
        }
        // Older models: 200k, unless asked for with [1m] or seen past it.
        for m in [
            "claude-haiku-4-5",
            "claude-opus-4-5-20251101",
            "claude-sonnet-4-5",
            "claude-3-7-sonnet-latest",
            "claude-opus-4-1",
        ] {
            assert_eq!(
                window_tokens(Some(&agent("claude-code", Some(m))), None, None),
                Some(200_000),
                "{m}"
            );
        }
        let a = agent("claude-code", Some("claude-sonnet-4-5"));
        assert_eq!(
            window_tokens(Some(&a), None, Some(400_000)),
            Some(1_000_000)
        );
        assert_eq!(
            window_tokens(
                Some(&agent("claude-code", Some("sonnet-4-5[1m]"))),
                None,
                None
            ),
            Some(1_000_000)
        );
        // The model the log names wins over the alias.
        let a = agent("claude-code", Some("haiku"));
        assert_eq!(
            window_tokens(Some(&a), Some("claude-haiku-4-5-20251001"), None),
            Some(200_000)
        );
        let a = agent("codex", Some("gpt-5-codex"));
        assert_eq!(window_tokens(Some(&a), None, None), Some(272_000));
        assert_eq!(
            window_tokens(Some(&agent("codex", None)), None, None),
            Some(272_000)
        );
        let a = agent("pi", Some("kimi-k2"));
        assert_eq!(window_tokens(Some(&a), None, None), None);
        assert_eq!(
            window_tokens(Some(&agent("pi", Some("openai/gpt-5.1"))), None, None),
            Some(272_000)
        );
        assert_eq!(
            window_tokens(None, Some("claude-sonnet-5-5"), None),
            Some(1_000_000)
        );
    }
}
