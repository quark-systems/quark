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
//! ends, it types the harness's `/compact`, with what the summary must keep
//! where the harness takes instructions ([`compact_command`]). Every
//! coordinator harness has `/compact`. The compaction then shows in the
//! conversation as the entry the session log records for it, whoever
//! started it.
//!
//! Typing the command proves nothing: Codex sends a `/compact` that carries
//! instructions to its model as an ordinary message, and refuses one typed
//! while a turn runs, and either way nothing is compacted. So each typed
//! command is an [`Attempt`], and the session log says what became of it
//! ([`Seen`]): [`watch`] reads the log until the compaction shows, and a turn
//! that ends meanwhile reads it too. A command that did not compact is
//! typed once more (without instructions when the harness took them for a
//! message), then given up on with a warning, and nothing is started again
//! for [`COMPACT_TIMEOUT`].
//!
//! Both the wrap up and the command go in between turns, like a wake
//! ([`crate::coordinator_hands`]): what follows a turn is settled before the
//! wake queue hears the turn ended, the queue holds its wake while a step is
//! about to be typed or a compaction has not shown yet
//! ([`Compactor::holds_wakes`]), and a step waits for the next turn end when
//! a message from the user is queued for this one.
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
use quark_systems::{OutboxState, TranscriptEntry, TranscriptRole};
use quark_transcript::{
    locate, read_from, read_turns, SessionFormat, SessionRoots, TurnUsage, UsageCursor,
};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::chat::{ChatError, CoordinatorInput};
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

/// How long a `/compact` may go unseen before Quark stops waiting for it,
/// and how long it waits after giving one up before it starts another.
const COMPACT_TIMEOUT: time::Duration = time::Duration::minutes(15);

/// How long a typed `/compact` may go without a compaction in the session
/// log before it is typed again, or given up on. A harness records the
/// compaction when it is done, and summarising a full context takes minutes.
const UNSEEN_AFTER: time::Duration = time::Duration::minutes(7);

/// How many times `/compact` is typed for one compaction.
const MAX_TRIES: u8 = 2;

/// How often [`watch`] reads the session log.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the wake queue is held for a step that is about to be typed.
const PENDING_FOR: time::Duration = time::Duration::seconds(30);

/// How long the wake queue is held for a typed `/compact` that has not
/// shown. A wake typed into a harness that is still compacting after this
/// waits in the harness's own queue.
const HOLD_WAKES_FOR: time::Duration = time::Duration::minutes(3);

/// What follows a coordinator turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Ask for a wrap up: the context holds `tokens`.
    WrapUp {
        tokens: u64,
    },
    /// Type `/compact`: after the wrap up, or again when the one typed
    /// before did not compact.
    Compact,
}

/// What a coordinator's session log holds after a `/compact` was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// A compaction, at `before` tokens when the log says.
    Compacted { before: Option<u64> },
    /// The command as a message from the user: the harness sent it to its
    /// model instead of running it.
    Prompt,
    /// Another message started a turn, and no compaction.
    Turn,
    /// Nothing that says either way.
    Nothing,
}

/// One typing of `/compact`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// Which typing this is for the compaction under way, from 1.
    pub number: u8,
    typed_at: OffsetDateTime,
    /// The session log and its length just before the command was typed.
    /// `None` when there was no log to read.
    from: Option<(PathBuf, u64)>,
}

/// What [`watch`] does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    Wait,
    Done,
    /// Type the command again.
    Again,
}

/// Where each coordinator's compaction is, and what its log last said.
#[derive(Debug)]
pub struct Compactor {
    default: CompactionSettings,
    roots: SessionRoots,
    /// IBM Bob's database (`~/.bob/db/bob.db`), where a coordinator on Bob
    /// keeps its conversation, context and model: Bob writes no session log.
    bob_db: PathBuf,
    /// [`UNSEEN_AFTER`] and [`WATCH_EVERY`].
    unseen_after: time::Duration,
    watch_every: std::time::Duration,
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
    /// The `/compact` typed last for the compaction under way.
    attempt: Option<Attempt>,
    /// When a step was decided that has not been typed yet.
    pending: Option<OffsetDateTime>,
    /// The harness took `/compact` with instructions for a message: type
    /// it bare.
    bare: bool,
    /// Nothing is started before this: the last compaction was given up.
    not_before: Option<OffsetDateTime>,
    /// The context the conversation held after the last compaction. A
    /// compaction that left it at the threshold or more is not repeated
    /// until the context has grown by a quarter.
    floor: Option<u64>,
    /// How many turn ends' contexts `floor` is still taken from: the lower
    /// of the first two after the compaction. Claude Code's `Stop` hook
    /// runs before its log holds the turn's last reply, so the context
    /// read at a turn end is the turn before's, and the first one after a
    /// compaction is from before it.
    floor_due: u8,
}

impl Live {
    /// `project`'s conversation was compacted, at `before` tokens when the
    /// session log says.
    fn finished(&mut self, project: &str, before: Option<u64>) {
        match before.or(Some(self.before).filter(|b| *b != u64::MAX && *b > 0)) {
            Some(before) => {
                tracing::info!(%project, before, "the coordinator's harness compacted its conversation")
            }
            None => {
                tracing::info!(%project, "the coordinator's harness compacted its conversation")
            }
        }
        self.phase = CompactionPhase::Idle;
        self.attempt = None;
        self.pending = None;
        self.floor = None;
        self.floor_due = 2;
    }

    /// A turn ended with `context` tokens: take [`Self::floor`] from it
    /// while it is due.
    fn measure_floor(&mut self, project: &str, context: Option<u64>) {
        let (true, Some(tokens)) = (self.floor_due > 0, context) else {
            return;
        };
        self.floor_due -= 1;
        if self.floor.is_none_or(|f| tokens < f) {
            self.floor = Some(tokens);
            tracing::info!(%project, tokens, "the coordinator's context after its compaction");
        }
    }

    /// The compaction under way is given up: nothing starts again for
    /// [`COMPACT_TIMEOUT`].
    fn given_up(&mut self, now: OffsetDateTime) {
        self.phase = CompactionPhase::Idle;
        self.attempt = None;
        self.pending = None;
        self.not_before = Some(now + COMPACT_TIMEOUT);
    }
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
            attempt: None,
            pending: None,
            bare: false,
            not_before: None,
            floor: None,
            floor_due: 0,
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
            unseen_after: UNSEEN_AFTER,
            watch_every: WATCH_EVERY,
            live: Mutex::new(HashMap::new()),
        }
    }

    /// Wait `unseen_after` for a typed `/compact` to show in the session
    /// log, reading the log every `watch_every`.
    pub fn with_watch(
        mut self,
        unseen_after: std::time::Duration,
        watch_every: std::time::Duration,
    ) -> Self {
        self.unseen_after = time::Duration::try_from(unseen_after).unwrap_or(UNSEEN_AFTER);
        self.watch_every = watch_every;
        self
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
    /// `seen` is what the session log holds after the `/compact` typed
    /// last, when one was typed and the log could be read.
    pub fn turn_ended(
        &self,
        project: &str,
        context: Option<u64>,
        at: Option<u64>,
        seen: Option<Seen>,
    ) -> Step {
        self.turn_ended_at(project, context, at, seen, OffsetDateTime::now_utc())
    }

    fn turn_ended_at(
        &self,
        project: &str,
        context: Option<u64>,
        at: Option<u64>,
        seen: Option<Seen>,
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
                l.attempt = None;
                l.pending = Some(now);
                return Step::Compact;
            }
            CompactionPhase::Compacting => {
                let shrank = context.is_some_and(|c| c < l.before);
                let logged = match seen {
                    Some(Seen::Compacted { before }) => Some(before),
                    _ => None,
                };
                if shrank || logged.is_some() {
                    // Compacted, and nothing more until it fills again.
                    l.finished(project, logged.flatten());
                    l.measure_floor(project, context);
                    return Step::Nothing;
                }
                // A turn ran after the command and the log holds no
                // compaction, so none is under way: the command did not
                // compact.
                if let Some(why @ (Seen::Prompt | Seen::Turn)) = seen {
                    if why == Seen::Prompt {
                        l.bare = true;
                    }
                    let tries = l.attempt.as_ref().map_or(0, |a| a.number);
                    let why = match why {
                        Seen::Prompt => "its harness sent the command to the model as a message",
                        _ => "a turn ran instead and its session log records no compaction",
                    };
                    if tries < MAX_TRIES {
                        tracing::warn!(%project, tries, why, "the coordinator was not compacted; typing the command again");
                        l.since = now;
                        l.pending = Some(now);
                        return Step::Compact;
                    }
                    tracing::warn!(%project, tries, why, "the coordinator was not compacted; gave up on this compaction");
                    l.given_up(now);
                    return Step::Nothing;
                }
                if now - l.since < COMPACT_TIMEOUT {
                    return Step::Nothing;
                }
                tracing::warn!(%project, "the coordinator's compaction never showed; gave up on it");
                l.given_up(now);
                return Step::Nothing;
            }
            CompactionPhase::Idle => {}
        }
        l.measure_floor(project, context);
        if l.not_before.is_some_and(|t| now < t) {
            return Step::Nothing;
        }
        match (context, at) {
            (Some(tokens), Some(at))
                if at > 0
                    && tokens >= at
                    && l.floor.is_none_or(|f| f < at || tokens >= f + f / 4) =>
            {
                l.phase = CompactionPhase::WrappingUp;
                l.since = now;
                l.before = tokens;
                l.pending = Some(now);
                l.not_before = None;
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
        l.attempt = None;
        l.not_before = None;
    }

    /// A step could not be taken: nothing is under way.
    fn failed(&self, project: &str) {
        if let Some(l) = self.live.lock().unwrap().get_mut(project) {
            l.phase = CompactionPhase::Idle;
            l.attempt = None;
            l.pending = None;
        }
    }

    /// The step [`Self::turn_ended`] decided is not taken at this turn end
    /// (a message from the user goes in first, or the turn end was not
    /// recorded): the next turn end decides it again.
    pub fn deferred(&self, project: &str) {
        if let Some(l) = self.live.lock().unwrap().get_mut(project) {
            match l.phase {
                CompactionPhase::WrappingUp => l.phase = CompactionPhase::Idle,
                // The first `/compact`: the next turn end types it. One
                // typed before stays as it is, and is read again then.
                CompactionPhase::Compacting if l.attempt.is_none() => {
                    l.phase = CompactionPhase::WrappingUp
                }
                _ => {}
            }
            l.pending = None;
        }
    }

    /// Whether a wake must wait: a wrap up or `/compact` is about to be
    /// typed into `project`'s coordinator, or a `/compact` was typed and has
    /// not shown yet. Typed then, a wake would start a turn the command is
    /// typed into, and Codex refuses `/compact` while a turn runs.
    pub fn holds_wakes(&self, project: &str) -> bool {
        self.holds_wakes_at(project, OffsetDateTime::now_utc())
    }

    fn holds_wakes_at(&self, project: &str, now: OffsetDateTime) -> bool {
        self.live.lock().unwrap().get(project).is_some_and(|l| {
            l.pending.is_some_and(|t| now - t < PENDING_FOR)
                || (l.phase == CompactionPhase::Compacting
                    && l.attempt
                        .as_ref()
                        .is_some_and(|a| now - a.typed_at < HOLD_WAKES_FOR))
        })
    }

    /// The wrap up is being typed: the typing itself holds wakes from here.
    fn typing_wrap_up(&self, project: &str) {
        if let Some(l) = self.live.lock().unwrap().get_mut(project) {
            l.pending = None;
        }
    }

    /// `/compact` is about to be typed, after `from` in the session log.
    /// Returns the attempt, and whether to type it without instructions.
    fn typing(
        &self,
        project: &str,
        from: Option<(PathBuf, u64)>,
        now: OffsetDateTime,
    ) -> (Attempt, bool) {
        let mut live = self.live.lock().unwrap();
        let l = live.entry(project.to_string()).or_default();
        let a = Attempt {
            number: l.attempt.as_ref().map_or(0, |a| a.number) + 1,
            typed_at: now,
            from,
        };
        l.attempt = Some(a.clone());
        l.pending = None;
        (a, l.bare)
    }

    /// Where `project`'s compaction is.
    pub fn phase(&self, project: &str) -> CompactionPhase {
        self.live
            .lock()
            .unwrap()
            .get(project)
            .map_or(CompactionPhase::Idle, |l| l.phase)
    }

    /// The `/compact` typed last for the compaction under way, if any.
    pub fn attempt(&self, project: &str) -> Option<Attempt> {
        let live = self.live.lock().unwrap();
        let l = live.get(project)?;
        (l.phase == CompactionPhase::Compacting)
            .then(|| l.attempt.clone())
            .flatten()
    }

    /// What `a`'s session log holds since it was typed: [`read_seen`].
    pub fn seen_since(&self, root: &Path, a: &Attempt) -> Option<Seen> {
        read_seen(&self.roots, root, a)
    }

    /// What [`watch`] does about attempt `number` of `project`, whose log
    /// holds `seen` at `now`.
    fn watched(&self, project: &str, number: u8, seen: Option<Seen>, now: OffsetDateTime) -> Watch {
        let mut live = self.live.lock().unwrap();
        let Some(l) = live.get_mut(project) else {
            return Watch::Done;
        };
        let Some(a) = l.attempt.clone().filter(|a| a.number == number) else {
            return Watch::Done;
        };
        if l.phase != CompactionPhase::Compacting {
            return Watch::Done;
        }
        let waited = now - a.typed_at;
        match seen {
            Some(Seen::Compacted { before }) => {
                l.finished(project, before);
                Watch::Done
            }
            // No log to read (IBM Bob keeps none): a smaller context at a
            // later turn end is what shows it.
            None => Watch::Done,
            Some(_) if waited < self.unseen_after => Watch::Wait,
            Some(Seen::Nothing) if number < MAX_TRIES => {
                tracing::warn!(
                    %project,
                    attempt = number,
                    waited_secs = waited.whole_seconds(),
                    "the coordinator's session log records no compaction and no turn since `/compact` was typed; typing it again"
                );
                Watch::Again
            }
            // A turn began after the command and its end did not settle
            // this (it may still run), or the command was typed twice.
            Some(_) => {
                tracing::warn!(
                    %project,
                    attempt = number,
                    waited_secs = waited.whole_seconds(),
                    "the coordinator was not compacted: its session log records no compaction; gave up on this compaction"
                );
                l.given_up(now);
                Watch::Done
            }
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
            l.finished(&project.id, None);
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
            compacting_since: (l.phase != CompactionPhase::Idle)
                .then(|| l.since.format(&Rfc3339).ok())
                .flatten(),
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

/// What follows a coordinator turn that ended with `context` tokens. Called
/// before the wake queue hears the turn ended, so the queue holds its wake
/// while the step is typed ([`Compactor::holds_wakes`]). [`take_step`]
/// takes the step, or [`Compactor::deferred`] puts it off.
pub async fn next_step(
    compactor: &Arc<Compactor>,
    store: &Arc<Store>,
    project: &str,
    context: Option<u64>,
) -> Step {
    let (s, c) = (store.clone(), compactor.clone());
    let id = project.to_string();
    let read = tokio::task::spawn_blocking(move || {
        let p = s.get_project(&id)?;
        // What became of the `/compact` typed last, read now that a turn
        // has ended.
        let seen = match (c.attempt(&id), &p.workspace_path) {
            (Some(a), Some(root)) => c.seen_since(Path::new(root), &a),
            _ => None,
        };
        Ok::<_, crate::store::StoreError>((
            s.compaction_settings(&id, c.defaults())?,
            p.agent_config,
            seen,
        ))
    })
    .await;
    let (settings, agent, seen) = match read {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::warn!(%project, error = %e, "could not read compaction settings");
            return Step::Nothing;
        }
        Err(_) => return Step::Nothing,
    };
    if let Some(c) = context {
        // The window follows the size seen, so read it with this turn's.
        compactor.seen(project, c);
    }
    let at = compactor.threshold(project, agent.as_ref(), settings);
    compactor.turn_ended(project, context, at, seen)
}

/// Take the compaction `step` that follows a coordinator's turn, in the
/// background.
pub fn take_step(
    compactor: Arc<Compactor>,
    store: Arc<Store>,
    events: quark_eventlog::SqliteEventLog,
    chat: Arc<dyn CoordinatorInput>,
    project: String,
    step: Step,
) {
    if step == Step::Nothing {
        return;
    }
    tokio::spawn(async move {
        // A message the user sent during the turn is typed in now
        // ([`crate::outbox`]) and starts a turn, and a step typed into that
        // turn would be lost: it waits for that turn's end.
        let (s, id) = (store.clone(), project.clone());
        let queued = tokio::task::spawn_blocking(move || {
            s.coordinator_outbox(&id)
                .map(|o| o.iter().any(|m| m.state == OutboxState::Queued))
        })
        .await;
        if matches!(queued, Ok(Ok(true))) {
            compactor.deferred(&project);
            tracing::info!(%project, ?step, "a message from the user goes in first; the compaction step waits for its turn to end");
            return;
        }
        match step {
            Step::Nothing => {}
            Step::WrapUp { tokens } => {
                compactor.typing_wrap_up(&project);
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
            Step::Compact => compact_and_watch(compactor, store, chat, project).await,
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
    tokio::spawn(compact_and_watch(compactor, store, chat, project));
    Ok(())
}

/// Type `/compact` and [`watch`] the session log for the compaction, typing
/// the command once more when nothing comes of it.
async fn compact_and_watch(
    compactor: Arc<Compactor>,
    store: Arc<Store>,
    chat: Arc<dyn CoordinatorInput>,
    project: String,
) {
    loop {
        let (ws, a, command) = match prepare(&compactor, &store, &project).await {
            Ok(prepared) => prepared,
            Err(e) => {
                compactor.failed(&project);
                tracing::warn!(%project, error = %e, "could not compact the coordinator");
                return;
            }
        };
        let form = if command == "/compact" {
            "/compact"
        } else {
            "/compact with what to keep"
        };
        tracing::info!(%project, attempt = a.number, command = form, "asked the coordinator's harness to compact");
        // Typing waits for the session log to record the text as a message,
        // which it never does for a command that ran. So the log is watched
        // meanwhile: Codex compacts a small conversation before that wait
        // is over.
        let typing = {
            let (compactor, chat, ws) = (compactor.clone(), chat.clone(), ws.clone());
            tokio::spawn(async move {
                if let Err(e) = chat.send(&ws, &command).await {
                    compactor.failed(&ws.project_id);
                    tracing::warn!(project = %ws.project_id, error = %e, "could not compact the coordinator");
                }
            })
        };
        let next = watch(&compactor, &ws, a.number).await;
        let _ = typing.await;
        if next != Watch::Again {
            return;
        }
    }
}

/// Read the coordinator's session log every [`WATCH_EVERY`] until it shows
/// what became of attempt `number`: the compaction, which ends it; nothing
/// in [`UNSEEN_AFTER`], and the command is to be typed once more
/// ([`Watch::Again`]); or a turn's end settles it first
/// ([`Compactor::turn_ended`]).
async fn watch(compactor: &Arc<Compactor>, ws: &WorkspaceRef, number: u8) -> Watch {
    let project = ws.project_id.as_str();
    loop {
        tokio::time::sleep(compactor.watch_every).await;
        let Some(a) = compactor.attempt(project).filter(|a| a.number == number) else {
            return Watch::Done;
        };
        let (c, root) = (compactor.clone(), ws.root.clone());
        let seen = tokio::task::spawn_blocking(move || c.seen_since(&root, &a))
            .await
            .unwrap_or(None);
        match compactor.watched(project, number, seen, OffsetDateTime::now_utc()) {
            Watch::Wait => {}
            next => return next,
        }
    }
}

/// Make ready to type `/compact` into the coordinator's session as a new
/// [`Attempt`]: note where its session log ends, and pick the command.
/// Returns the workspace, the attempt and the command to type.
async fn prepare(
    compactor: &Arc<Compactor>,
    store: &Arc<Store>,
    project: &str,
) -> Result<(WorkspaceRef, Attempt, String), CommandError> {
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
    // Where the log ends now: what it gains from here on says what became
    // of the command.
    let (c, r) = (compactor.clone(), ws.root.clone());
    let from = tokio::task::spawn_blocking(move || {
        let (path, _) = newest_log(&c.roots, &r)?;
        let len = std::fs::metadata(&path).ok()?.len();
        Some((path, len))
    })
    .await
    .unwrap_or(None);
    let (a, bare) = compactor.typing(project, from, OffsetDateTime::now_utc());
    let command = compact_command(p.agent_config.as_ref(), bare);
    Ok((ws, a, command))
}

/// What compacts the coordinator's harness: `/compact` with what to keep,
/// or bare for a harness whose `/compact` takes no instructions (the wrap up
/// before it has saved what matters). Kiro's takes none. Codex's takes none
/// either, and sends a `/compact` that has any to its model as a message,
/// compacting nothing. `bare` is for any other harness seen to do that.
fn compact_command(agent: Option<&AgentConfig>, bare: bool) -> String {
    match agent.map(|a| crate::engine::engine_harness(&a.harness)) {
        Some("kiro" | "codex") => "/compact".to_string(),
        _ if bare => "/compact".to_string(),
        _ => format!("/compact {KEEP}"),
    }
}

/// What the coordinator's newest session log holds since attempt `a`'s
/// `/compact` was typed. `None` when there is no log to read.
fn read_seen(roots: &SessionRoots, root: &Path, a: &Attempt) -> Option<Seen> {
    let (path, format) = newest_log(roots, root)?;
    let (mut offset, since) = match &a.from {
        Some((p, len)) if *p == path => (*len, None),
        // Not the log the command was typed into (a new session's): only
        // what it wrote after the command counts.
        _ => (0, Some(a.typed_at)),
    };
    let mut seen = Seen::Nothing;
    loop {
        let batch = read_from(&path, offset, format).ok()?;
        for (_, e) in &batch.entries {
            if since.is_some_and(|t| !written_since(e, t)) {
                continue;
            }
            match e.role {
                TranscriptRole::Compaction => {
                    return Some(Seen::Compacted {
                        before: e.compaction.as_ref().and_then(|c| c.tokens_before),
                    })
                }
                TranscriptRole::User if e.text.trim_start().starts_with("/compact") => {
                    seen = Seen::Prompt
                }
                TranscriptRole::User if seen == Seen::Nothing => seen = Seen::Turn,
                _ => {}
            }
        }
        if batch.next_offset <= offset {
            break;
        }
        offset = batch.next_offset;
    }
    Some(seen)
}

/// Whether the log wrote `e` at `t` or later, by its own timestamp.
fn written_since(e: &TranscriptEntry, t: OffsetDateTime) -> bool {
    e.ts.as_deref()
        .and_then(|ts| OffsetDateTime::parse(ts, &Rfc3339).ok())
        .is_some_and(|ts| ts >= t - time::Duration::seconds(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Option<u64> = Some(100);

    #[test]
    fn a_full_turn_wraps_up_then_compacts_then_waits_for_it_to_shrink() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        assert_eq!(c.turn_ended_at("p", Some(90), ON, None, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(120), ON, None, t0),
            Step::WrapUp { tokens: 120 }
        );
        // The wrap up's own turn.
        assert_eq!(c.turn_ended_at("p", Some(130), ON, None, t0), Step::Compact);
        // Still full: the compaction has not shown yet.
        assert_eq!(c.turn_ended_at("p", Some(135), ON, None, t0), Step::Nothing);
        // Smaller: compacted, and nothing more until it fills again.
        assert_eq!(c.turn_ended_at("p", Some(20), ON, None, t0), Step::Nothing);
        assert_eq!(c.turn_ended_at("p", Some(60), ON, None, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(101), ON, None, t0),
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
        assert_eq!(ctx.compacting_since, None);

        // Compact now: the header says since when, for the app's busy row.
        c.compact_asked(&project.id);
        let ctx = c.context(&store, &project).unwrap();
        assert_eq!(ctx.compacting, CompactionPhase::Compacting);
        let since = ctx
            .compacting_since
            .expect("a compaction under way says since when");
        assert!(OffsetDateTime::parse(&since, &Rfc3339).is_ok());
    }

    #[test]
    fn kiro_and_codex_compact_with_a_bare_command() {
        let agent = |harness: &str| AgentConfig {
            harness: harness.into(),
            model: None,
            effort: None,
            pool: None,
        };
        assert_eq!(compact_command(Some(&agent("kiro")), false), "/compact");
        // Codex sends `/compact <anything>` to its model as a message.
        assert_eq!(compact_command(Some(&agent("codex")), false), "/compact");
        assert_eq!(
            compact_command(Some(&agent("claude-code")), false),
            format!("/compact {KEEP}")
        );
        assert_eq!(compact_command(None, false), format!("/compact {KEEP}"));
        // A harness seen to take the instructions for a message.
        assert_eq!(compact_command(Some(&agent("pi")), true), "/compact");
    }

    #[test]
    fn a_compaction_never_seen_is_given_up_on_and_not_started_again_at_once() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        c.turn_ended_at("p", Some(120), ON, None, t0);
        c.turn_ended_at("p", Some(120), ON, None, t0);
        assert_eq!(c.attempt("p"), None, "nothing was typed yet");
        let later = t0 + COMPACT_TIMEOUT + time::Duration::seconds(1);
        assert_eq!(
            c.turn_ended_at("p", Some(125), ON, None, later),
            Step::Nothing
        );
        assert_eq!(c.phase("p"), CompactionPhase::Idle);
        assert_eq!(
            c.turn_ended_at("p", Some(126), ON, None, later),
            Step::Nothing
        );
        let much_later = later + COMPACT_TIMEOUT + time::Duration::seconds(1);
        assert_eq!(
            c.turn_ended_at("p", Some(127), ON, None, much_later),
            Step::WrapUp { tokens: 127 }
        );
    }

    /// Wrap up, then `/compact` typed: where the Selah coordinator was each
    /// time, with its "compaction" a message to the model.
    fn compacting(c: &Compactor, t0: OffsetDateTime) -> Attempt {
        assert_eq!(
            c.turn_ended_at("p", Some(120), ON, None, t0),
            Step::WrapUp { tokens: 120 }
        );
        assert_eq!(c.turn_ended_at("p", Some(130), ON, None, t0), Step::Compact);
        c.typing("p", None, t0).0
    }

    #[test]
    fn a_command_the_harness_took_for_a_message_is_typed_again_bare_then_given_up() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        assert_eq!(compacting(&c, t0).number, 1);
        // The "compaction" was a turn: it ends bigger, and the log holds
        // the command as a user message.
        assert_eq!(
            c.turn_ended_at("p", Some(135), ON, Some(Seen::Prompt), t0),
            Step::Compact
        );
        assert_eq!(c.phase("p"), CompactionPhase::Compacting);
        let (again, bare) = c.typing("p", None, t0);
        assert_eq!((again.number, bare), (2, true));
        // Typed twice: given up, and no wrap up starts at this turn end or
        // the next, however full.
        assert_eq!(
            c.turn_ended_at("p", Some(140), ON, Some(Seen::Prompt), t0),
            Step::Nothing
        );
        assert_eq!(c.phase("p"), CompactionPhase::Idle);
        assert_eq!(c.turn_ended_at("p", Some(150), ON, None, t0), Step::Nothing);
        let later = t0 + COMPACT_TIMEOUT + time::Duration::seconds(1);
        assert_eq!(
            c.turn_ended_at("p", Some(150), ON, None, later),
            Step::WrapUp { tokens: 150 }
        );
    }

    #[test]
    fn a_command_typed_into_a_running_turn_is_typed_again_when_a_turn_ends() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        compacting(&c, t0);
        // The turn it was typed into ends: nothing since says either way.
        assert_eq!(
            c.turn_ended_at("p", Some(131), ON, Some(Seen::Nothing), t0),
            Step::Nothing
        );
        // A turn that began after it ends, and no compaction: Codex refused
        // the command.
        assert_eq!(
            c.turn_ended_at("p", Some(133), ON, Some(Seen::Turn), t0),
            Step::Compact
        );
        let (again, bare) = c.typing("p", None, t0);
        assert_eq!((again.number, bare), (2, false));
        // Compacted this time, though the context is not known smaller.
        assert_eq!(
            c.turn_ended_at(
                "p",
                None,
                ON,
                Some(Seen::Compacted { before: Some(133) }),
                t0
            ),
            Step::Nothing
        );
        assert_eq!(c.phase("p"), CompactionPhase::Idle);
        assert_eq!(c.attempt("p"), None);
    }

    #[test]
    fn a_compaction_that_leaves_the_context_full_is_not_repeated_until_it_grows() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        let a = compacting(&c, t0);
        // The watcher saw the compaction; the next turn ends over the
        // threshold still (the threshold is under what a new conversation
        // holds).
        assert_eq!(
            c.watched("p", a.number, Some(Seen::Compacted { before: None }), t0),
            Watch::Done
        );
        assert_eq!(c.turn_ended_at("p", Some(110), ON, None, t0), Step::Nothing);
        assert_eq!(c.turn_ended_at("p", Some(120), ON, None, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(138), ON, None, t0),
            Step::WrapUp { tokens: 138 }
        );
    }

    /// Claude Code's turn-end hook reads the turn before's context, so the
    /// first reading after a compaction is from before it.
    #[test]
    fn a_context_read_from_before_the_compaction_does_not_put_the_next_one_off() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        let a = compacting(&c, t0);
        assert_eq!(
            c.watched(
                "p",
                a.number,
                Some(Seen::Compacted { before: Some(125) }),
                t0
            ),
            Watch::Done
        );
        // The wrap up's turn, read late: over the threshold, and nothing
        // starts on it.
        assert_eq!(c.turn_ended_at("p", Some(125), ON, None, t0), Step::Nothing);
        // What the compaction left.
        assert_eq!(c.turn_ended_at("p", Some(40), ON, None, t0), Step::Nothing);
        assert_eq!(c.turn_ended_at("p", Some(99), ON, None, t0), Step::Nothing);
        assert_eq!(
            c.turn_ended_at("p", Some(101), ON, None, t0),
            Step::WrapUp { tokens: 101 }
        );
    }

    #[test]
    fn the_watcher_waits_then_types_once_more_then_gives_up() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        let a = compacting(&c, t0);
        let soon = t0 + time::Duration::seconds(30);
        let late = t0 + UNSEEN_AFTER + time::Duration::seconds(1);
        assert_eq!(c.watched("p", 1, Some(Seen::Nothing), soon), Watch::Wait);
        // A turn that began after the command is left to its end.
        assert_eq!(c.watched("p", 1, Some(Seen::Turn), soon), Watch::Wait);
        assert_eq!(c.watched("p", 1, Some(Seen::Nothing), late), Watch::Again);
        let (b, _) = c.typing("p", None, late);
        assert_eq!((a.number, b.number), (1, 2));
        // The first attempt's watcher has nothing left to do.
        assert_eq!(c.watched("p", 1, Some(Seen::Nothing), late), Watch::Done);
        assert_eq!(c.phase("p"), CompactionPhase::Compacting);
        let later = late + UNSEEN_AFTER + time::Duration::seconds(1);
        assert_eq!(c.watched("p", 2, Some(Seen::Nothing), later), Watch::Done);
        assert_eq!(c.phase("p"), CompactionPhase::Idle);
        assert_eq!(
            c.turn_ended_at("p", Some(140), ON, None, later),
            Step::Nothing,
            "given up: not started again at once"
        );
    }

    #[test]
    fn wakes_are_held_from_the_decision_until_the_compaction_shows() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        assert!(!c.holds_wakes_at("p", t0));
        c.turn_ended_at("p", Some(120), ON, None, t0);
        assert!(c.holds_wakes_at("p", t0), "the wrap up is about to go in");
        // Its typing holds them from here (`CoordinatorInput::last_typed`).
        c.typing_wrap_up("p");
        assert!(!c.holds_wakes_at("p", t0));
        c.turn_ended_at("p", Some(130), ON, None, t0);
        assert!(c.holds_wakes_at("p", t0), "`/compact` is about to go in");
        // A step never taken stops holding them.
        assert!(!c.holds_wakes_at("p", t0 + PENDING_FOR));
        let a = c.typing("p", None, t0).0;
        assert!(c.holds_wakes_at("p", t0 + time::Duration::seconds(60)));
        assert!(!c.holds_wakes_at("p", t0 + HOLD_WAKES_FOR));
        c.watched("p", a.number, Some(Seen::Compacted { before: None }), t0);
        assert!(!c.holds_wakes_at("p", t0));
    }

    #[test]
    fn a_step_put_off_is_decided_again_at_the_next_turn_end() {
        let c = Compactor::default();
        let t0 = OffsetDateTime::now_utc();
        // A message from the user goes in instead of the wrap up.
        assert_eq!(
            c.turn_ended_at("p", Some(120), ON, None, t0),
            Step::WrapUp { tokens: 120 }
        );
        c.deferred("p");
        assert!(!c.holds_wakes_at("p", t0));
        assert_eq!(
            c.turn_ended_at("p", Some(125), ON, None, t0),
            Step::WrapUp { tokens: 125 }
        );
        // And instead of `/compact`.
        assert_eq!(c.turn_ended_at("p", Some(130), ON, None, t0), Step::Compact);
        c.deferred("p");
        assert_eq!(c.phase("p"), CompactionPhase::WrappingUp);
        assert_eq!(c.turn_ended_at("p", Some(131), ON, None, t0), Step::Compact);
    }

    /// Recorded Codex 0.171 rollout lines (`quark-transcript`'s fixtures),
    /// with the workspace path put in.
    fn recorded(name: &str, ws: &Path) -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../quark-transcript/tests/fixtures")
            .join(name);
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| l.replace("/work/ws", &ws.display().to_string()))
            .collect()
    }

    /// A Codex home with one rollout for the workspace `ws`.
    struct Rollout {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        log: PathBuf,
        roots: SessionRoots,
    }

    impl Rollout {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = std::fs::canonicalize(dir.path()).unwrap();
            let ws = home.join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            let day = home.join(".codex/sessions/2026/12/05");
            std::fs::create_dir_all(&day).unwrap();
            let roots = SessionRoots {
                codex: vec![home.join(".codex")],
                ..Default::default()
            };
            Self {
                _dir: dir,
                ws,
                log: day.join("rollout-2026-12-05T09-07-49-01a2.jsonl"),
                roots,
            }
        }

        fn append(&self, lines: &[String]) {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log)
                .unwrap();
            for l in lines {
                writeln!(f, "{l}").unwrap();
            }
        }

        /// An attempt typed where the log ends now.
        fn attempt(&self) -> Attempt {
            Attempt {
                number: 1,
                typed_at: OffsetDateTime::now_utc(),
                from: Some((
                    self.log.clone(),
                    std::fs::metadata(&self.log).unwrap().len(),
                )),
            }
        }
    }

    #[test]
    fn codex_logs_a_compact_with_instructions_as_a_message_and_no_compaction() {
        let r = Rollout::new();
        let lines = recorded("codex-compact-as-prompt.jsonl", &r.ws);
        // Up to the end of the wrap up's turn, where quarkd typed
        // `/compact Keep the user's standing rules …`.
        r.append(&lines[..9]);
        let a = r.attempt();
        assert_eq!(read_seen(&r.roots, &r.ws, &a), Some(Seen::Nothing));
        // Codex ran a turn on it: the model answered with a summary, and
        // the context grew from 28,420 to 29,409 tokens.
        r.append(&lines[9..]);
        assert_eq!(read_seen(&r.roots, &r.ws, &a), Some(Seen::Prompt));
        let (turns, _) =
            read_turns(&r.log, &UsageCursor::default(), SessionFormat::Codex, true).unwrap();
        let contexts: Vec<_> = turns.iter().map(|t| t.context).collect();
        assert_eq!(contexts, vec![Some(28_420), Some(29_409)]);
    }

    #[test]
    fn codex_logs_a_bare_compact_as_a_compaction_and_the_next_turn_is_smaller() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        r.append(&lines[..5]);
        let a = r.attempt();
        assert_eq!(read_seen(&r.roots, &r.ws, &a), Some(Seen::Nothing));
        // The compaction: a `compacted` line, a token count of zero, no
        // user message and no turn-end notify.
        r.append(&lines[5..12]);
        assert_eq!(
            read_seen(&r.roots, &r.ws, &a),
            Some(Seen::Compacted {
                before: Some(29_511)
            })
        );
        // The next turn's context is read from its own last call, not from
        // Codex's running total (341k by then) or the zero count.
        r.append(&lines[12..]);
        let (turns, _) =
            read_turns(&r.log, &UsageCursor::default(), SessionFormat::Codex, true).unwrap();
        assert_eq!(turns.last().unwrap().context, Some(28_271));
        // A turn after the compaction does not hide it.
        assert_eq!(
            read_seen(&r.roots, &r.ws, &a),
            Some(Seen::Compacted {
                before: Some(29_511)
            })
        );
        // Another log than the one typed into counts only what it wrote
        // after the command: these lines are older.
        let elsewhere = Attempt {
            from: Some((r.ws.join("other.jsonl"), 0)),
            ..a
        };
        assert_eq!(read_seen(&r.roots, &r.ws, &elsewhere), Some(Seen::Nothing));
    }

    /// A Project whose coordinator runs Codex in `r`'s workspace, a
    /// compactor at 10% of Codex's window (27,200 tokens) that reads the
    /// log every 10 ms, and what gets typed.
    fn codex_coordinator(
        r: &Rollout,
        unseen_after: std::time::Duration,
    ) -> (
        Arc<Store>,
        String,
        Arc<Compactor>,
        Arc<crate::chat::RecordingInput>,
        quark_eventlog::SqliteEventLog,
    ) {
        use quark_systems::CreateProject;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let project = store
            .create_project(CreateProject {
                name: "Selah".into(),
                goal: None,
                workspace_path: Some(r.ws.display().to_string()),
                repos: vec![],
                agent_config: Some(AgentConfig {
                    harness: "codex".into(),
                    model: Some("gpt-6.2-sol".into()),
                    effort: Some("low".into()),
                    pool: None,
                }),
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        let compactor = Arc::new(
            Compactor::new(
                CompactionSettings {
                    auto: true,
                    at_percent: 10,
                },
                r.roots.clone(),
            )
            .with_watch(unseen_after, std::time::Duration::from_millis(10)),
        );
        let events = quark_eventlog::SqliteEventLog::open(r.ws.join("../events.db")).unwrap();
        (
            store,
            project.id,
            compactor,
            Arc::new(crate::chat::RecordingInput::new()),
            events,
        )
    }

    /// Wait until `done`, at most five seconds.
    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting until {what}");
    }

    #[tokio::test]
    async fn a_codex_coordinator_wraps_up_then_compacts_with_a_bare_command_and_is_seen_to() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        let (store, p, c, typed, events) =
            codex_coordinator(&r, std::time::Duration::from_secs(60));
        let step = |context| {
            let (c, store, p) = (c.clone(), store.clone(), p.clone());
            async move { next_step(&c, &store, &p, context).await }
        };
        let take = |s| {
            take_step(
                c.clone(),
                store.clone(),
                events.clone(),
                typed.clone(),
                p.clone(),
                s,
            )
        };
        r.append(&lines[..1]);

        // A turn ends over the threshold: the wrap up.
        let s = step(Some(28_212)).await;
        assert_eq!(s, Step::WrapUp { tokens: 28_212 });
        assert!(c.holds_wakes(&p));
        take(s);
        until("the wrap up is typed", || typed.sent().len() == 1).await;
        assert!(typed.sent()[0]
            .1
            .starts_with("Engine note: Your context holds about 28k tokens"));

        // The wrap up's turn ends: `/compact`, with nothing after it.
        r.append(&lines[1..5]);
        let s = step(Some(28_420)).await;
        assert_eq!(s, Step::Compact);
        take(s);
        until("/compact is typed", || typed.sent().len() == 2).await;
        assert_eq!(typed.sent()[1].1, "/compact");
        assert_eq!(c.phase(&p), CompactionPhase::Compacting);
        assert!(c.holds_wakes(&p), "no wake while it compacts");

        // Codex records the compaction; no turn end is reported for it.
        r.append(&lines[5..12]);
        until("the compaction is seen", || {
            c.phase(&p) == CompactionPhase::Idle
        })
        .await;
        assert!(!c.holds_wakes(&p));
        assert_eq!(c.attempt(&p), None);

        // The next turn ends smaller, and nothing more is typed.
        r.append(&lines[12..]);
        assert_eq!(step(Some(28_271)).await, Step::Nothing);
        assert_eq!(typed.sent().len(), 2);
    }

    #[tokio::test]
    async fn a_compact_codex_refused_is_typed_again_when_the_turn_it_hit_ends() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        let (store, p, c, typed, events) =
            codex_coordinator(&r, std::time::Duration::from_secs(60));
        r.append(&lines[..5]);
        c.turn_ended(&p, Some(28_212), Some(27_200), None);
        let s = c.turn_ended(&p, Some(28_420), Some(27_200), None);
        assert_eq!(s, Step::Compact);
        take_step(
            c.clone(),
            store.clone(),
            events.clone(),
            typed.clone(),
            p.clone(),
            s,
        );
        until("/compact is typed", || typed.sent().len() == 1).await;

        // A turn started just before it ("'/compact' is disabled while a
        // task is in progress"): the log gains that turn and no compaction.
        r.append(&lines[12..]);
        let s = next_step(&c, &store, &p, Some(28_271)).await;
        assert_eq!(s, Step::Compact, "typed again at that turn's end");
        take_step(
            c.clone(),
            store.clone(),
            events.clone(),
            typed.clone(),
            p.clone(),
            s,
        );
        until("/compact is typed again", || typed.sent().len() == 2).await;
        assert_eq!(typed.sent()[1].1, "/compact");
        assert_eq!(c.attempt(&p).map(|a| a.number), Some(2));

        // This one compacts.
        r.append(&lines[5..12]);
        until("the compaction is seen", || {
            c.phase(&p) == CompactionPhase::Idle
        })
        .await;
        assert_eq!(typed.sent().len(), 2);
    }

    #[tokio::test]
    async fn a_compact_that_never_shows_is_typed_once_more_then_given_up_with_nothing_started() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        let (store, p, c, typed, events) =
            codex_coordinator(&r, std::time::Duration::from_millis(60));
        r.append(&lines[..5]);
        c.turn_ended(&p, Some(28_212), Some(27_200), None);
        let s = c.turn_ended(&p, Some(28_420), Some(27_200), None);
        take_step(
            c.clone(),
            store.clone(),
            events.clone(),
            typed.clone(),
            p.clone(),
            s,
        );
        // Nothing shows: typed a second time, then given up.
        until("it is given up", || {
            typed.sent().len() == 2 && c.phase(&p) == CompactionPhase::Idle
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(typed.sent().len(), 2, "never a third time");
        // Still full at the next turn end, and no new wrap up yet.
        assert_eq!(next_step(&c, &store, &p, Some(29_000)).await, Step::Nothing);
    }

    #[tokio::test]
    async fn a_compact_that_cannot_be_typed_leaves_nothing_under_way() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        let (store, p, c, typed, events) =
            codex_coordinator(&r, std::time::Duration::from_secs(60));
        r.append(&lines[..5]);
        c.turn_ended(&p, Some(28_212), Some(27_200), None);
        let s = c.turn_ended(&p, Some(28_420), Some(27_200), None);
        // A prompt on its screen, or its terminal gone.
        typed.set_outcome(Err("the coordinator has no live terminal".into()));
        take_step(
            c.clone(),
            store.clone(),
            events.clone(),
            typed.clone(),
            p.clone(),
            s,
        );
        until("the failure is noted", || {
            c.phase(&p) == CompactionPhase::Idle
        })
        .await;
        assert!(!c.holds_wakes(&p));
        assert_eq!(c.attempt(&p), None);
        // The next full turn starts over with a wrap up.
        typed.set_outcome(Ok(crate::chat::Delivery::Unconfirmed));
        assert_eq!(
            next_step(&c, &store, &p, Some(28_500)).await,
            Step::WrapUp { tokens: 28_500 }
        );
    }

    #[tokio::test]
    async fn a_step_waits_for_a_queued_message_from_the_user() {
        let r = Rollout::new();
        let lines = recorded("codex-compacted.jsonl", &r.ws);
        let (store, p, c, typed, events) =
            codex_coordinator(&r, std::time::Duration::from_secs(60));
        r.append(&lines[..5]);
        store
            .new_outbox_message(&p, "and the docs", OutboxState::Queued)
            .unwrap();
        let s = next_step(&c, &store, &p, Some(28_212)).await;
        assert_eq!(s, Step::WrapUp { tokens: 28_212 });
        take_step(
            c.clone(),
            store.clone(),
            events.clone(),
            typed.clone(),
            p.clone(),
            s,
        );
        until("the wrap up is put off", || {
            c.phase(&p) == CompactionPhase::Idle
        })
        .await;
        assert!(
            typed.sent().is_empty(),
            "the outbox types the message, not this"
        );
        assert!(!c.holds_wakes(&p));
    }

    #[test]
    fn off_or_unknown_never_compacts() {
        let c = Compactor::default();
        assert_eq!(
            c.turn_ended("p", Some(1_000_000), None, None),
            Step::Nothing
        );
        assert_eq!(c.turn_ended("p", None, ON, None), Step::Nothing);
        assert_eq!(
            c.turn_ended("p", Some(1_000_000), Some(0), None),
            Step::Nothing
        );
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
