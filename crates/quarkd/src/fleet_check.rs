//! The fleet check: a timed sweep for workers that are stuck.
//!
//! Firstmate's watcher had a heartbeat that looked over the whole fleet
//! every ten minutes, whatever else happened. In the native engine the
//! supervisor relaunches workers whose sessions end and [`crate::nudge`]
//! carries on after passing API errors, but a worker that just sits (at its
//! prompt after a turn it thought was final, on a question it put in prose
//! instead of asking, on a menu) was only reported stale, which the away
//! policy keeps quiet. Nobody looked.
//!
//! Every [`INTERVAL`], each running worker that has been quiet (no screen
//! change, no worker message) for the supervisor's `stale_after`:
//!
//! 1. is nudged: told it has been quiet and asked to report what it waits
//!    on or carry on. Once in [`NUDGE_EVERY`], and never while its
//!    screen shows a dialog or menu, where typed text could pick an option;
//! 2. when it is quiet that long again after its nudge, or it shows a
//!    dialog, the coordinator is woken with what its screen shows, to
//!    steer, answer, relaunch or cancel it, or ask the user. One wake
//!    per standstill: woken is silence until a sign of life, a newly
//!    delivered message, a changed screen or a new generation. The
//!    wake needs no screen change since the nudge: a frozen screen
//!    is exactly the standstill this is for.
//!
//! `QUARK_FLEET_CHECK_SECS` changes the interval; 0 turns the check off.
//! What it remembers is seeded from the event log at start: only the
//! newest `coordinator.requested` by the fleet check naming the
//! current generation, and only when no sign of life came after it,
//! so a restart does not wake the coordinator again about the same
//! standstill. Quiet time for acting still counts from the restart:
//! a worker's screen must stand still for one `stale_after` after
//! the restart before it is nudged.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use quark_coordinator::Coordinator;
use quark_core::{ProjectId, TaskId};
use quark_supervisor::{Nudge, Quiet, Supervisor, FLEET_CHECK_NUDGE_PREFIX};

/// How often the fleet is checked.
pub const INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Most one nudge per worker in this long.
pub const NUDGE_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Who the coordinator is told asks.
pub const BY: &str = "the fleet check";
/// Screen lines a wake quotes.
const SCREEN_LINES: usize = 15;

/// [`INTERVAL`], or `QUARK_FLEET_CHECK_SECS` when set; `None` (off) when
/// that is 0.
pub fn interval_from_env() -> Option<Duration> {
    let secs = std::env::var("QUARK_FLEET_CHECK_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    match secs {
        Some(0) => None,
        Some(s) => Some(Duration::from_secs(s)),
        None => Some(INTERVAL),
    }
}

/// What the fleet check does about one quiet worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Nudge(Quiet),
    /// Wake the coordinator; `nudged` is how long ago the worker was.
    Wake {
        quiet: Quiet,
        nudged: Option<Duration>,
    },
}

#[derive(Debug, Clone, Default)]
struct Seen {
    generation: String,
    nudged: Option<Instant>,
    woken: Option<Instant>,
    /// The standstill's anchor: the newest of the worker's last
    /// sign of life, the newest message delivered to it and the
    /// last screen change. When it advances, a sign of life, a
    /// new message or a screen change ends the woken standstill.
    /// Seeded from the wake's own time, so anything newer than
    /// the wake ends it.
    anchor: Option<SystemTime>,
    /// Screen fingerprint at the wake. A different fingerprint
    /// is a new standstill.
    woken_screen: Option<u64>,
}

impl Seen {
    /// Whether `q` is still in the standstill already woken
    /// about. A sign of life, a newly delivered message (the
    /// anchor advanced) or a changed screen ends it, and the
    /// entry is re-armed for the next quiet stretch. The one
    /// predicate for `decide`, `is_woken` and `dialog`.
    fn still_woken(&mut self, q: &Quiet) -> bool {
        if self.woken.is_none() || (!self.generation.is_empty() && self.generation != q.generation)
        {
            return false;
        }
        if let Some(a) = anchor_of(q) {
            if self.anchor.is_none_or(|old| a > old) {
                self.woken = None;
                self.woken_screen = None;
                self.anchor = Some(a);
                return false;
            }
        }
        if let (Some(hash), Some(woken_hash)) = (q.screen_hash, self.woken_screen) {
            if hash != woken_hash {
                self.woken = None;
                self.woken_screen = None;
                return false;
            }
        }
        true
    }
}

/// The standstill anchor for `q`: the newest of its last sign
/// of life, the newest message delivered to it and the last
/// screen change. The screen change matters when the screen
/// went away and came back between sweeps, leaving the same
/// fingerprint; the fingerprint still covers changes made
/// while quarkd was down, which no watch saw.
fn anchor_of(q: &Quiet) -> Option<SystemTime> {
    q.last_sign_of_life
        .into_iter()
        .chain(q.unanswered.iter().filter_map(|m| m.delivered_at))
        .chain(q.last_screen_change)
        .max()
}

/// Which quiet workers to nudge and which to wake the coordinator about.
#[derive(Default)]
pub struct Plan {
    seen: Mutex<HashMap<(ProjectId, TaskId), Seen>>,
}

impl Plan {
    /// Seed `woken` from a wake already in the log (see
    /// [`Supervisor::fleet_check_wakes`], which keeps only the
    /// newest wake of the current generation with no sign of
    /// life after it).
    // One call per seeded wake at start-up: the wake's fields
    // travel together, so they are not bundled into a struct.
    #[allow(clippy::too_many_arguments)]
    pub fn seed_woken(
        &self,
        project: &ProjectId,
        task: &TaskId,
        generation: &str,
        screen: Option<&str>,
        nudged_age: Option<Duration>,
        now: Instant,
        at: SystemTime,
    ) {
        let mut seen = self.seen.lock().unwrap();
        let entry = seen.entry((project.clone(), task.clone())).or_default();
        entry.generation = generation.to_string();
        entry.woken = Some(now);
        // The real nudge from the log, if one was delivered to
        // this generation; without one, `nudged` stays `None`
        // and a re-armed standstill is nudged first.
        entry.nudged = nudged_age.and_then(|age| now.checked_sub(age));
        entry.woken_screen = screen.and_then(|s| s.parse().ok());
        // The wake's own time is the baseline: fleet_check_wakes
        // keeps only wakes with nothing newer, so anything
        // newer than this ends the standstill, even before the
        // first sweep.
        entry.anchor = Some(at);
    }

    /// Record a wake that went through: silence until a sign of
    /// life, a newly delivered message, a changed screen or a
    /// new generation. There is no time limit on the silence.
    /// The nudge time is kept, so a re-armed standstill wakes
    /// again without a second nudge while the nudge is still
    /// within [`NUDGE_EVERY`].
    pub fn mark_woken(&self, q: &Quiet, now: Instant) {
        let mut seen = self.seen.lock().unwrap();
        let s = seen.entry((q.project.clone(), q.task.clone())).or_default();
        s.generation = q.generation.clone();
        s.woken = Some(now);
        s.woken_screen = q.screen_hash;
        if let Some(a) = anchor_of(q) {
            s.anchor = Some(a);
        }
    }

    /// Whether `q` is in a woken standstill: told about once,
    /// and not told again until something moves on.
    pub fn is_woken(&self, q: &Quiet) -> bool {
        self.seen
            .lock()
            .unwrap()
            .get_mut(&(q.project.clone(), q.task.clone()))
            .is_some_and(|s| s.still_woken(q))
    }

    /// Decide for every worker in `quiet` (every live worker of
    /// `quiet_workers`, however idle) and remember `waiting`
    /// (every live worker of `background_waiting`): a task in
    /// neither list is forgotten, a task in either is kept, so
    /// a worker that falls under `after`, runs a command below
    /// the limit, or waits past the limit is never forgotten
    /// between sweeps. Only workers in `quiet` are acted on;
    /// waiting workers past the limit and provably running
    /// commands are woken by the caller, not here.
    pub fn decide(
        &self,
        quiet: &[Quiet],
        waiting: &[Quiet],
        after: Duration,
        now: Instant,
    ) -> Vec<Act> {
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|k, _| {
            quiet.iter().any(|q| (&q.project, &q.task) == (&k.0, &k.1))
                || waiting
                    .iter()
                    .any(|q| (&q.project, &q.task) == (&k.0, &k.1))
        });
        let mut acts = Vec::new();
        for q in quiet {
            let s = seen.entry((q.project.clone(), q.task.clone())).or_default();
            if !s.generation.is_empty() && s.generation != q.generation {
                // A new worker for the task starts with a clean slate.
                *s = Seen {
                    generation: q.generation.clone(),
                    ..Seen::default()
                };
            } else if s.generation.is_empty() {
                s.generation = q.generation.clone();
            }
            // The woken gate is checked before the idle gate: a
            // sign of life, a newly delivered message or a changed
            // screen ends the standstill even while the worker is
            // still quiet for less than `after`.
            if s.still_woken(q) {
                continue;
            }
            if q.idle < after {
                continue;
            }
            // A provably running command holds the worker until
            // the background limit; the caller wakes it there.
            if matches!(
                q.background,
                Some(quark_supervisor::BackgroundState::Running)
            ) {
                continue;
            }
            if q.read_round && !q.stopped_mid && q.read_round_nudged && s.nudged.is_none() {
                // The nudge is in the log, so a restart does not
                // nudge about this message twice: go straight to
                // the wake stage.
                s.nudged = Some(now - after - Duration::from_secs(1));
            }
            match s.nudged {
                // Nudged less than `after` ago: wait. Nudged at
                // least `after` ago and still within
                // `NUDGE_EVERY`: wake, whatever the screen did
                // since the nudge. Nudged `NUDGE_EVERY` or more
                // ago: nudge again first.
                Some(ago_at) => {
                    let age = now.saturating_duration_since(ago_at);
                    if age >= after && age < NUDGE_EVERY {
                        s.woken = Some(now);
                        s.woken_screen = q.screen_hash;
                        if let Some(a) = anchor_of(q) {
                            s.anchor = Some(a);
                        }
                        acts.push(Act::Wake {
                            quiet: q.clone(),
                            nudged: Some(age),
                        });
                    } else if age >= NUDGE_EVERY {
                        s.nudged = Some(now);
                        acts.push(Act::Nudge(q.clone()));
                    }
                }
                None => {
                    s.nudged = Some(now);
                    acts.push(Act::Nudge(q.clone()));
                }
            }
        }
        acts
    }

    /// A wake for `q` did not go through: forget that it was woken,
    /// so the next sweep tries again.
    pub fn wake_failed(&self, q: &Quiet) {
        if let Some(s) = self
            .seen
            .lock()
            .unwrap()
            .get_mut(&(q.project.clone(), q.task.clone()))
        {
            s.woken = None;
            s.woken_screen = None;
        }
    }

    /// The nudge for `q` found a dialog: wake the coordinator instead,
    /// unless it was already woken for this standstill.
    pub fn dialog(&self, q: &Quiet, now: Instant) -> bool {
        let mut seen = self.seen.lock().unwrap();
        let Some(s) = seen.get_mut(&(q.project.clone(), q.task.clone())) else {
            return false;
        };
        if s.still_woken(q) {
            return false;
        }
        s.generation = q.generation.clone();
        // Nothing was typed: the dialog stopped the nudge, so
        // there is no nudge to measure a wake from. A failed
        // wake then retries through the nudge at the next sweep.
        s.nudged = None;
        s.woken = Some(now);
        s.woken_screen = q.screen_hash;
        if let Some(a) = anchor_of(q) {
            s.anchor = Some(a);
        }
        true
    }
}

/// What a worker is told when it is nudged.
pub fn nudge_message(idle: Duration) -> String {
    format!(
        "{FLEET_CHECK_NUDGE_PREFIX} nothing has happened in your session for {} minutes. If you \
         are waiting on something, report it (blocked, or ask your question). If your work \
         is finished, report done. Otherwise carry on.",
        idle.as_secs() / 60
    )
}

/// What a stopped-mid worker is told when nudged: it reported
/// `working` after a `done`, then its turn ended without a report.
pub fn stopped_mid_nudge_message(idle: Duration) -> String {
    format!(
        "{FLEET_CHECK_NUDGE_PREFIX} you reported working after your last done, but your turn \
         ended and nothing has happened for {} minutes. Carry on, or report what you wait \
         on (blocked, or ask your question). If your work is finished, report done.",
        idle.as_secs() / 60
    )
}

/// What a worker that read a message and ended its turn without a
/// report is told when nudged: what closes the round.
pub fn read_unanswered_nudge_message(idle: Duration) -> String {
    format!(
        "{FLEET_CHECK_NUDGE_PREFIX} you read a message, but your turn ended and nothing \
         has happened for {} minutes, and you did not report. Report `done` again, or ask \
         your question, to close the round.",
        idle.as_secs() / 60
    )
}

/// The one wake note, for every kind of standstill: what the
/// worker last reported and signalled, what it has not answered,
/// whether a command is provably running, uncommitted work when
/// known, and the end of its screen. Message and report text is
/// cut to one short line and redacted, like the screen.
pub fn wake_note(
    q: &Quiet,
    nudged: Option<Duration>,
    screen: Option<&str>,
    uncommitted: Option<bool>,
    why_not_nudged: Option<&str>,
) -> String {
    let mins = |d: Duration| d.as_secs() / 60;
    let mut note = format!("this worker has been quiet for {} minutes", mins(q.idle));
    if let Some(since) = q
        .last_sign_of_life
        .into_iter()
        .chain(q.last_screen_change)
        .max()
    {
        note.push_str(&format!(
            "; its last sign of life was {} minutes ago",
            SystemTime::now()
                .duration_since(since)
                .map(mins)
                .unwrap_or_default()
        ));
    }
    if let Some(r) = &q.last_report {
        note.push_str(&format!(
            "; its last report, {} minutes ago, was `{}`: {}",
            SystemTime::now()
                .duration_since(r.at)
                .map(mins)
                .unwrap_or_default(),
            r.state,
            short_line(&r.note)
        ));
    }
    if let Some(sig) = &q.last_signal {
        note.push_str(&format!(
            "; its last signal was `{}` {} minutes ago",
            sig.name,
            SystemTime::now()
                .duration_since(sig.at)
                .map(mins)
                .unwrap_or_default()
        ));
    }
    if !q.unanswered.is_empty() {
        let oldest = &q.unanswered[0];
        note.push_str(&format!(
            "; {} message{} unanswered, the oldest since {}: {}",
            q.unanswered.len(),
            if q.unanswered.len() == 1 { "" } else { "s" },
            oldest
                .delivered_at
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .map(|d| format!("{} minutes ago", mins(d)))
                .unwrap_or_else(|| "unknown time".into()),
            short_line(&oldest.first_line)
        ));
    }
    note.push_str(match q.background {
        Some(quark_supervisor::BackgroundState::Running) => "; a command is provably running",
        Some(quark_supervisor::BackgroundState::None) => "; no command is running",
        _ => "; whether a command is running cannot be told",
    });
    match nudged {
        Some(ago) => note.push_str(&format!(". It was nudged {} minutes ago.", mins(ago))),
        None => match why_not_nudged {
            Some(why) => note.push_str(&format!(". It was not nudged: {why}.")),
            None => note.push_str(". It was not nudged."),
        },
    }
    match uncommitted {
        Some(true) => note.push_str(" Its worktree has uncommitted changes."),
        Some(false) => note.push_str(" Its worktree has no uncommitted changes."),
        None => {}
    }
    note.push_str(
        " Look at it and unblock it: steer it, answer what it waits on, relaunch or cancel \
         it, or ask the user.",
    );
    if let Some(screen) = screen {
        let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = &lines[lines.len().saturating_sub(SCREEN_LINES)..];
        if !tail.is_empty() {
            note.push_str("\nIts screen ends:\n```\n");
            note.push_str(&tail.join("\n"));
            note.push_str("\n```");
        }
    }
    note
}

/// One short, redacted line of text from a message or report.
/// Redact first, then cut: a value cut before redaction may no
/// longer be recognised.
fn short_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let redacted = quark_redact::redact(line).into_owned();
    redacted.chars().take(120).collect()
}

/// Send `note` to the coordinator. Whether it went through: `true`
/// only when the request was accepted, or when no coordinator runs
/// at all. With no coordinator there is nobody to tell and no later
/// sweep will find one, so callers record the wake gate anyway and
/// let parking proceed after `park_after` instead of leaving the
/// worker running for ever (logged, so the absence is not silent).
/// A request error returns `false`: the gate and any throttle stay
/// unset and the next sweep tries again.
async fn deliver(
    coordinator: &Option<Arc<Coordinator>>,
    q: &Quiet,
    note: &str,
    what: &str,
    screen: Option<String>,
) -> bool {
    let Some(c) = coordinator else {
        tracing::warn!(project = %q.project, task = %q.task, "no coordinator runs to tell about {what}; the wake gate is recorded so the worker is not left running for ever");
        return true;
    };
    match c
        .request_meta(
            &q.project,
            Some(q.task.clone()),
            note,
            BY,
            Some(&q.generation),
            screen.as_deref(),
        )
        .await
    {
        Ok(_) => {
            tracing::info!(project = %q.project, task = %q.task, "woke the coordinator about {what}");
            true
        }
        Err(e) => {
            tracing::warn!(project = %q.project, task = %q.task, error = %e, "could not wake the coordinator about {what}");
            false
        }
    }
}

pub struct FleetCheck {
    supervisor: Arc<Supervisor>,
    coordinator: Option<Arc<Coordinator>>,
    plan: Plan,
    /// Tasks whose no-sign-of-life time this check last set.
    nsol_keys: Mutex<std::collections::HashSet<(ProjectId, TaskId)>>,
}

impl FleetCheck {
    pub fn new(supervisor: Arc<Supervisor>, coordinator: Option<Arc<Coordinator>>) -> Self {
        Self {
            supervisor,
            coordinator,
            plan: Plan::default(),
            nsol_keys: Mutex::default(),
        }
    }

    /// Seed the once-per-standstill memory from the event log,
    /// keeping only wakes that still cover the current
    /// generation. See [`Supervisor::fleet_check_wakes`].
    pub async fn seed(&self) {
        let now = Instant::now();
        let now_sys = SystemTime::now();
        for wake in self.supervisor.fleet_check_wakes().await {
            let nudged_age = wake
                .nudged_at
                .and_then(|at| now_sys.duration_since(at).ok());
            self.plan.seed_woken(
                &wake.project,
                &wake.task,
                &wake.generation,
                wake.screen.as_deref(),
                nudged_age,
                now,
                wake.at,
            );
        }
    }

    /// One sweep. Returns what it did.
    pub async fn check(&self) -> Vec<Act> {
        self.check_at(Instant::now()).await
    }

    /// One sweep at `now`, so tests can play a clock instead of
    /// waiting. Returns what it did.
    pub async fn check_at(&self, now: Instant) -> Vec<Act> {
        let after = self.supervisor.config().stale_after;
        let limit = self.supervisor.config().background_limit;
        let mut live = Vec::new();
        let mut over_limit = Vec::new();
        let mut nsol_now: Vec<(ProjectId, TaskId)> = Vec::new();
        for mut q in self.supervisor.quiet_workers() {
            // `decide` gets every live worker, however idle: a
            // worker under `after` must not be forgotten between
            // sweeps. Only a worker quiet for `after` is asked
            // about a command.
            if q.idle < after {
                live.push(q);
                continue;
            }
            // Ask about a command only for a worker quiet for
            // stale_after; a provably running command holds it
            // in every state until the longer limit, then one
            // wake. "Cannot tell" behaves as before.
            let bg = self.supervisor.background_state(&q.project, &q.task).await;
            q.background = Some(bg);
            let running_below_limit =
                matches!(bg, quark_supervisor::BackgroundState::Running) && q.idle < limit;
            if running_below_limit {
                self.supervisor
                    .set_no_sign_of_life(&q.project, &q.task, &q.generation, None);
            } else {
                // The latest of the log's last sign of life and
                // the last screen change this quarkd saw; the
                // restart itself is no sign of life.
                let since = q
                    .last_sign_of_life
                    .into_iter()
                    .chain(q.last_screen_change)
                    .max();
                if since.is_some() {
                    nsol_now.push((q.project.clone(), q.task.clone()));
                    self.supervisor
                        .set_no_sign_of_life(&q.project, &q.task, &q.generation, since);
                }
            }
            if matches!(bg, quark_supervisor::BackgroundState::Running) && !running_below_limit {
                over_limit.push(q.clone());
            }
            live.push(q);
        }
        // Workers no longer quiet lose their no-sign-of-life time.
        {
            let mut keys = self.nsol_keys.lock().unwrap();
            let stale: Vec<_> = keys
                .iter()
                .filter(|k| !nsol_now.contains(k))
                .cloned()
                .collect();
            for (project, task) in stale {
                self.supervisor
                    .set_no_sign_of_life(&project, &task, "", None);
                keys.remove(&(project, task));
            }
            for k in nsol_now {
                keys.insert(k);
            }
        }
        let mut done = Vec::new();
        // Waiting workers (no open round) idle past the limit with
        // a command provably running: tell the coordinator first,
        // as for an open round, so parking is never silent.
        // Every live waiting worker, however idle: `decide`
        // keeps them remembered. Only one past the limit is
        // asked about a command.
        let waiting: Vec<Quiet> = self.supervisor.background_waiting();
        for mut q in waiting.clone() {
            if q.idle < limit {
                continue;
            }
            let bg = self.supervisor.background_state(&q.project, &q.task).await;
            q.background = Some(bg);
            if matches!(bg, quark_supervisor::BackgroundState::Running)
                && !self.plan.is_woken(&q)
                && self
                    .wake(
                        now,
                        &q,
                        None,
                        None,
                        Some("a command has been running past the limit"),
                    )
                    .await
            {
                self.supervisor
                    .record_mid_round_woken(&q.project, &q.task, &q.generation)
                    .await
                    .ok();
                stalled(&q, "background_limit");
                done.push(Act::Wake {
                    quiet: q,
                    nudged: None,
                });
            }
        }
        for q in &over_limit {
            if self.plan.is_woken(q) {
                continue;
            }
            // Record only after the wake went through: an error
            // leaves the gate unset, so a later sweep tries again.
            if self
                .wake(
                    now,
                    q,
                    None,
                    None,
                    Some("a command has been running past the limit"),
                )
                .await
            {
                self.supervisor
                    .record_mid_round_woken(&q.project, &q.task, &q.generation)
                    .await
                    .ok();
                stalled(q, "background_limit");
                done.push(Act::Wake {
                    quiet: q.clone(),
                    nudged: None,
                });
            }
        }
        let acts = self.plan.decide(&live, &waiting, after, now);
        for act in acts {
            match act {
                Act::Nudge(q) => {
                    let message = if q.stopped_read {
                        read_unanswered_nudge_message(q.idle)
                    } else if q.stopped_mid {
                        stopped_mid_nudge_message(q.idle)
                    } else {
                        nudge_message(q.idle)
                    };
                    match self.supervisor.nudge(&q.project, &q.task, &message).await {
                        Ok(Nudge::Sent(_)) => {
                            tracing::info!(project = %q.project, task = %q.task, idle_secs = q.idle.as_secs(), "nudged a quiet worker");
                            stalled(&q, "nudged");
                            done.push(Act::Nudge(q));
                        }
                        Ok(Nudge::Dialog(screen)) => {
                            if self.plan.dialog(&q, now) {
                                if self
                                    .wake(
                                        now,
                                        &q,
                                        None,
                                        Some(&screen),
                                        Some("a dialog or menu is on its screen"),
                                    )
                                    .await
                                {
                                    stalled(&q, "dialog");
                                    done.push(Act::Wake {
                                        quiet: q,
                                        nudged: None,
                                    });
                                } else {
                                    self.plan.wake_failed(&q);
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(project = %q.project, task = %q.task, error = %e, "could not nudge a quiet worker")
                        }
                    }
                }
                Act::Wake { quiet, nudged } => {
                    if self.wake(now, &quiet, nudged, None, None).await {
                        stalled(&quiet, "coordinator_woken");
                        if quiet.stopped_mid || quiet.round_open {
                            // Parking waits for this: record the
                            // wake only now that it went through.
                            self.supervisor
                                .record_mid_round_woken(
                                    &quiet.project,
                                    &quiet.task,
                                    &quiet.generation,
                                )
                                .await
                                .ok();
                        }
                        done.push(Act::Wake { quiet, nudged });
                    } else {
                        self.plan.wake_failed(&quiet);
                    }
                }
            }
        }
        done
    }

    async fn wake(
        &self,
        now: Instant,
        q: &Quiet,
        nudged: Option<Duration>,
        screen: Option<&str>,
        why_not_nudged: Option<&str>,
    ) -> bool {
        let screen = match screen {
            Some(s) => Some(s.to_string()),
            None => self.supervisor.screen(&q.project, &q.task).await.ok(),
        };
        let uncommitted = self
            .supervisor
            .worktree_uncommitted(&q.project, &q.task)
            .await;
        let note = wake_note(q, nudged, screen.as_deref(), uncommitted, why_not_nudged);
        let woken = deliver(
            &self.coordinator,
            q,
            &note,
            "a quiet worker",
            q.screen_hash.map(|h| h.to_string()),
        )
        .await;
        if woken {
            self.plan.mark_woken(q, now);
        }
        woken
    }

    /// Check every `every` until the task is aborted.
    pub async fn run(self, every: Duration) {
        self.seed().await;
        let mut timer = tokio::time::interval(every);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is immediate; the supervisor has watched nothing yet.
        timer.tick().await;
        loop {
            timer.tick().await;
            self.check().await;
        }
    }
}

/// `worker_stalled` for a quiet worker Quark acted on.
fn stalled(q: &Quiet, action: &str) {
    quark_telemetry::capture(quark_telemetry::events::worker_stalled(
        q.task.as_str(),
        q.project.as_str(),
        action,
        Some(q.idle.as_secs_f64()),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER: Duration = Duration::from_secs(15 * 60);

    fn quiet(task: &str, generation: &str, mins: u64) -> Quiet {
        Quiet {
            project: ProjectId::from("p"),
            task: TaskId::from(task),
            generation: generation.into(),
            idle: Duration::from_secs(mins * 60),
            stopped_mid: false,
            round_open: false,
            read_round: false,
            read_round_nudged: false,
            stopped_read: false,
            read_message: None,
            last_report: None,
            last_signal: None,
            unanswered: Vec::new(),
            last_sign_of_life: None,
            background: None,
            screen_hash: None,
            last_screen_change: None,
        }
    }

    fn mins(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    fn kinds(acts: &[Act]) -> Vec<&'static str> {
        acts.iter()
            .map(|a| match a {
                Act::Nudge(_) => "nudge",
                Act::Wake { .. } => "wake",
            })
            .collect()
    }

    #[test]
    fn a_quiet_worker_is_nudged_then_the_coordinator_is_woken() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert!(plan
            .decide(&[quiet("t", "g", 10)], &[], AFTER, t0)
            .is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 16)], &[], AFTER, t0 + mins(5))),
            ["nudge"]
        );
        // The nudge was typed, so the screen moved; not quiet long enough.
        assert!(plan
            .decide(&[quiet("t", "g", 5)], &[], AFTER, t0 + mins(10))
            .is_empty());
        // A screen the nudge did not move is not taken as a new stretch.
        assert!(plan
            .decide(&[quiet("t", "g", 26)], &[], AFTER, t0 + mins(15))
            .is_empty());
        let acts = plan.decide(&[quiet("t", "g", 16)], &[], AFTER, t0 + mins(25));
        assert_eq!(kinds(&acts), ["wake"]);
        assert!(matches!(&acts[0], Act::Wake { nudged: Some(d), .. } if *d == mins(20)));
        // Woken once: silence until a sign of life, however
        // long it stays quiet.
        assert!(plan
            .decide(&[quiet("t", "g", 40)], &[], AFTER, t0 + mins(50))
            .is_empty());
        assert!(plan
            .decide(&[quiet("t", "g", 150)], &[], AFTER, t0 + mins(150))
            .is_empty());
        let mut alive = quiet("t", "g", 16);
        alive.last_sign_of_life = Some(SystemTime::now());
        assert_eq!(
            kinds(&plan.decide(&[alive], &[], AFTER, t0 + mins(160))),
            ["wake"]
        );
    }

    #[test]
    fn a_stopped_mid_worker_is_nudged_then_the_coordinator_is_woken() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.stopped_mid = true;
        assert_eq!(kinds(&plan.decide(&[q.clone()], &[], AFTER, t0)), ["nudge"]);
        assert!(plan
            .decide(&[q.clone()], &[], AFTER, t0 + mins(5))
            .is_empty());
        assert_eq!(
            kinds(&plan.decide(&[q], &[], AFTER, t0 + mins(20))),
            ["wake"]
        );
    }

    #[test]
    fn a_read_round_already_nudged_in_the_log_wakes_not_nudges_again() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.read_round = true;
        q.read_round_nudged = true;
        q.round_open = true;
        assert_eq!(kinds(&plan.decide(&[q.clone()], &[], AFTER, t0)), ["wake"]);
        assert!(plan.decide(&[q], &[], AFTER, t0 + mins(5)).is_empty());
    }

    #[test]
    fn a_worker_that_carries_on_is_left_alone() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], &[], AFTER, t0)),
            ["nudge"]
        );
        for i in 1..10 {
            assert!(plan
                .decide(&[quiet("t", "g", 2)], &[], AFTER, t0 + mins(5 * i))
                .is_empty());
        }
    }

    #[test]
    fn a_new_worker_or_a_finished_task_starts_over() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g1", 15)], &[], AFTER, t0)),
            ["nudge"]
        );
        // Relaunched: the new generation gets its own nudge.
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g2", 15)], &[], AFTER, t0 + mins(20))),
            ["nudge"]
        );
        // Gone from the running list, then back: forgotten in between.
        assert!(plan.decide(&[], &[], AFTER, t0 + mins(25)).is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g2", 15)], &[], AFTER, t0 + mins(40))),
            ["nudge"]
        );
    }

    #[test]
    fn nudges_are_rationed() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], &[], AFTER, t0)),
            ["nudge"]
        );
        // It answered, then went quiet again: the coordinator hears of it.
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], &[], AFTER, t0 + mins(60))),
            ["wake"]
        );
        // Woken: silence for the same standstill, however long.
        assert!(plan
            .decide(&[quiet("t", "g", 15)], &[], AFTER, t0 + NUDGE_EVERY)
            .is_empty());
        // A sign of life ends the standstill, but the nudge is
        // `NUDGE_EVERY` old, so the worker is nudged first again.
        let mut alive = quiet("t", "g", 15);
        alive.last_sign_of_life = Some(SystemTime::now());
        assert_eq!(
            kinds(&plan.decide(&[alive], &[], AFTER, t0 + NUDGE_EVERY)),
            ["nudge"]
        );
    }

    #[test]
    fn a_dialog_wakes_the_coordinator_once_in_a_while() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let q = quiet("t", "g", 15);
        plan.decide(std::slice::from_ref(&q), &[], AFTER, t0);
        assert!(plan.dialog(&q, t0));
        assert!(!plan.dialog(&q, t0 + mins(30)));
        assert!(!plan.dialog(&q, t0 + Duration::from_secs(3 * 60 * 60)));
        // A sign of life re-arms it; nothing was ever typed, so
        // the worker is nudged first, and the dialog wakes again.
        let mut moved = q.clone();
        moved.last_sign_of_life = Some(SystemTime::now());
        assert_eq!(
            kinds(&plan.decide(
                std::slice::from_ref(&moved),
                &[],
                AFTER,
                t0 + Duration::from_secs(3 * 60 * 60),
            )),
            ["nudge"]
        );
        assert!(plan.dialog(&moved, t0 + Duration::from_secs(3 * 60 * 60)));
    }

    #[test]
    fn a_stopped_mid_wake_names_the_last_report_and_uncommitted_work() {
        let mut q = quiet("t", "g", 20);
        q.stopped_mid = true;
        q.last_report = Some(quark_supervisor::LastReport {
            generation: "g".into(),
            state: "working".into(),
            note: "fixing the review comment".into(),
            at: SystemTime::now() - Duration::from_secs(18 * 60),
            done_before: true,
        });
        let note = wake_note(&q, Some(mins(10)), None, Some(true), None);
        assert!(note.contains("last report, 18 minutes ago"));
        assert!(note.contains("`working`"));
        assert!(note.contains("fixing the review comment"));
        assert!(note.contains("uncommitted changes"));
        assert!(!wake_note(&q, Some(mins(10)), None, Some(false), None)
            .contains("has uncommitted changes"));
    }

    #[test]
    fn the_wake_note_names_signal_unanswered_and_command_state() {
        let mut q = quiet("t", "g", 20);
        q.last_signal = Some(quark_supervisor::LastSignal {
            name: "busy".into(),
            at: SystemTime::now() - Duration::from_secs(19 * 60),
        });
        q.unanswered = vec![quark_supervisor::UnansweredMsg {
            delivered_at: Some(SystemTime::now() - Duration::from_secs(12 * 60)),
            first_line: "please rebase on main".into(),
        }];
        q.background = Some(quark_supervisor::BackgroundState::Running);
        let note = wake_note(
            &q,
            None,
            None,
            None,
            Some("a dialog or menu is on its screen"),
        );
        assert!(note.contains("last signal was `busy` 19 minutes ago"));
        assert!(note.contains("1 message unanswered"));
        assert!(note.contains("please rebase on main"));
        assert!(note.contains("a command is provably running"));
        assert!(note.contains("was not nudged"));
        let mut q2 = q.clone();
        q2.background = Some(quark_supervisor::BackgroundState::Unknown);
        assert!(wake_note(&q2, None, None, None, None).contains("cannot be told"));
    }

    #[test]
    fn a_seeded_wake_suppresses_the_same_screen_but_not_a_new_one() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.screen_hash = Some(42);
        plan.seed_woken(
            &q.project,
            &q.task,
            "g",
            Some("42"),
            Some(mins(60)),
            t0,
            SystemTime::now() - mins(60),
        );
        assert!(plan
            .decide(&[q.clone()], &[], AFTER, t0 + mins(1))
            .is_empty());
        // A changed screen ends the seeded standstill; the
        // seeded nudge is an hour old, so it wakes straight away.
        q.screen_hash = Some(43);
        assert_eq!(
            kinds(&plan.decide(&[q], &[], AFTER, t0 + mins(1))),
            ["wake"]
        );
    }

    fn anchored(task: &str, idle_mins: u64, anchor: SystemTime, screen: Option<u64>) -> Quiet {
        let mut q = quiet(task, "g", idle_mins);
        q.last_sign_of_life = Some(anchor);
        q.screen_hash = screen;
        q
    }

    /// One sweep at `at` for `q`; returns the kinds acted on.
    fn pass(plan: &Plan, q: &Quiet, at: Instant) -> Vec<&'static str> {
        kinds(&plan.decide(std::slice::from_ref(q), &[], AFTER, at))
    }

    #[test]
    fn an_idle_under_after_worker_is_not_forgotten_between_sweeps() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], &[], AFTER, t0)),
            ["nudge"]
        );
        // Under `after` (a nudge echo, a command below the limit,
        // a waiting worker): still remembered, not forgotten.
        assert!(plan
            .decide(&[quiet("t", "g", 2)], &[], AFTER, t0 + mins(5))
            .is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 20)], &[], AFTER, t0 + mins(20))),
            ["wake"]
        );
    }

    #[test]
    fn echoing_worker_nudged_at_15_woken_once() {
        // (a) The nudge echoes on the screen, idle restarts.
        let plan = Plan::default();
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let mut wakes = 0;
        for (at, idle, screen) in [
            (5, 5, Some(1)),
            (10, 10, Some(1)),
            (15, 15, Some(1)),
            (20, 5, Some(2)),
            (25, 10, Some(2)),
            (30, 14, Some(2)),
            (35, 19, Some(2)),
            (45, 29, Some(2)),
        ] {
            let got = pass(&plan, &anchored("t", idle, anchor, screen), t0 + mins(at));
            wakes += got.iter().filter(|k| **k == "wake").count();
            match at {
                15 => assert_eq!(got, ["nudge"], "at {at}"),
                35 => assert_eq!(got, ["wake"], "at {at}"),
                _ => assert!(got.is_empty(), "at {at}: {got:?}"),
            }
        }
        assert_eq!(wakes, 1);
        assert!(pass(
            &plan,
            &anchored("t", 60, anchor, Some(2)),
            t0 + mins(35) + Duration::from_secs(10 * 60 * 60)
        )
        .is_empty());
    }

    #[test]
    fn frozen_worker_woken_once_without_a_screen_change() {
        // (b) The terminal does not even echo the nudge.
        let plan = Plan::default();
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        for (at, idle) in [
            (5, 5),
            (10, 10),
            (15, 15),
            (20, 20),
            (25, 25),
            (30, 30),
            (40, 40),
        ] {
            let got = pass(&plan, &anchored("t", idle, anchor, Some(1)), t0 + mins(at));
            match at {
                15 => assert_eq!(got, ["nudge"], "at {at}"),
                30 => assert_eq!(got, ["wake"], "at {at}"),
                _ => assert!(got.is_empty(), "at {at}: {got:?}"),
            }
        }
        assert!(pass(
            &plan,
            &anchored("t", 60, anchor, Some(1)),
            t0 + mins(30) + Duration::from_secs(10 * 60 * 60)
        )
        .is_empty());
    }

    #[test]
    fn woken_then_restarted_is_not_told_again() {
        // (c) A fresh Plan seeded from the log, sweeps at 5, 10,
        // 15, 20 minutes and 3 hours: nothing.
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let first = Plan::default();
        assert_eq!(
            pass(&first, &anchored("t", 15, anchor, Some(1)), t0),
            ["nudge"]
        );
        assert_eq!(
            pass(&first, &anchored("t", 16, anchor, Some(1)), t0 + mins(20)),
            ["wake"]
        );
        let restarted = Plan::default();
        let q = anchored("t", 16, anchor, Some(1));
        restarted.seed_woken(
            &q.project,
            &q.task,
            "g",
            Some("1"),
            Some(mins(60)),
            t0 + mins(20),
            anchor,
        );
        for at in [25, 30, 35, 40, 200] {
            assert!(
                pass(
                    &restarted,
                    &anchored("t", 16, anchor, Some(1)),
                    t0 + mins(at)
                )
                .is_empty(),
                "at {at}"
            );
        }
    }

    #[test]
    fn woken_restarted_then_a_report_tells_again() {
        // (d) A report after the restart ends the seeded standstill.
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let restarted = Plan::default();
        let q = anchored("t", 16, anchor, Some(1));
        restarted.seed_woken(
            &q.project,
            &q.task,
            "g",
            Some("1"),
            Some(mins(60)),
            t0,
            anchor,
        );
        assert!(pass(&restarted, &q, t0 + mins(5)).is_empty());
        let reported = anchored("t", 16, anchor + mins(30), Some(1));
        assert_eq!(pass(&restarted, &reported, t0 + mins(10)), ["wake"]);
    }

    #[test]
    fn seeded_without_a_nudge_and_re_armed_is_nudged_first() {
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let restarted = Plan::default();
        let q = anchored("t", 16, anchor, Some(1));
        restarted.seed_woken(&q.project, &q.task, "g", Some("1"), None, t0, anchor);
        assert!(pass(&restarted, &q, t0 + mins(5)).is_empty());
        // A report ends the standstill; with no nudge in the log,
        // the worker is nudged first, not woken about.
        assert_eq!(
            pass(
                &restarted,
                &anchored("t", 16, anchor + mins(30), Some(1)),
                t0 + mins(10)
            ),
            ["nudge"]
        );
    }

    #[test]
    fn seeded_with_a_nudge_wakes_and_names_it() {
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let restarted = Plan::default();
        let q = anchored("t", 16, anchor, Some(1));
        restarted.seed_woken(
            &q.project,
            &q.task,
            "g",
            Some("1"),
            Some(mins(40)),
            t0,
            anchor,
        );
        assert!(pass(&restarted, &q, t0 + mins(5)).is_empty());
        let acts = restarted.decide(
            &[anchored("t", 16, anchor + mins(30), Some(1))],
            &[],
            AFTER,
            t0 + mins(5),
        );
        assert_eq!(kinds(&acts), ["wake"]);
        // The real nudge, 40 minutes before the seed, plus the
        // 5 minutes to this sweep (sub-second slack).
        assert!(matches!(&acts[0], Act::Wake { nudged: Some(d), .. }
            if *d >= mins(44) && *d < mins(46)));
    }

    #[test]
    fn a_dialog_whose_wake_failed_is_tried_again_next_sweep() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let q = quiet("t", "g", 16);
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), &[], AFTER, t0)),
            ["nudge"]
        );
        // The nudge found a dialog: wake instead. Nothing was
        // typed, so no nudge is recorded.
        assert!(plan.dialog(&q, t0));
        plan.wake_failed(&q);
        // Next sweep tries again through the nudge, which hits
        // the dialog and wakes.
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), &[], AFTER, t0 + mins(5))),
            ["nudge"]
        );
        assert!(plan.dialog(&q, t0 + mins(5)));
    }

    #[test]
    fn seeded_then_a_report_before_the_first_sweep_is_told_again() {
        // The anchor is seeded from the wake's time, so a sign
        // of life between the seed and the first sweep ends the
        // standstill instead of becoming the baseline.
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let restarted = Plan::default();
        let q = anchored("t", 16, anchor, Some(1));
        restarted.seed_woken(
            &q.project,
            &q.task,
            "g",
            Some("1"),
            Some(mins(60)),
            t0,
            anchor,
        );
        // Reported (anchor moved on) before any sweep saw the
        // worker: quiet again, told again.
        assert_eq!(
            pass(
                &restarted,
                &anchored("t", 16, anchor + mins(10), Some(1)),
                t0 + mins(5)
            ),
            ["wake"]
        );
    }

    #[test]
    fn woken_screen_away_and_back_between_sweeps_is_told_again() {
        // The screen returns to the same picture, so the
        // fingerprint matches the wake's; `last_screen_change`
        // moved on, which ends the standstill.
        let plan = Plan::default();
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        assert_eq!(
            pass(&plan, &anchored("t", 15, anchor, Some(1)), t0),
            ["nudge"]
        );
        assert_eq!(
            pass(&plan, &anchored("t", 16, anchor, Some(1)), t0 + mins(20)),
            ["wake"]
        );
        let mut back = anchored("t", 16, anchor, Some(1));
        back.last_screen_change = Some(anchor + mins(30));
        assert_eq!(pass(&plan, &back, t0 + mins(30)), ["wake"]);
    }

    #[test]
    fn a_command_running_for_two_hours_wakes_once() {
        // (e) Provably running: nothing at any sweep below the
        // limit, one wake at the limit, then nothing.
        let plan = Plan::default();
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        let running = |idle: u64| {
            let mut q = anchored("t", idle, anchor, Some(1));
            q.background = Some(quark_supervisor::BackgroundState::Running);
            q
        };
        for (at, idle) in [(15, 15), (60, 60), (115, 115), (119, 119)] {
            assert!(
                pass(&plan, &running(idle), t0 + mins(at)).is_empty(),
                "at {at}"
            );
        }
        assert!(pass(&plan, &running(120), t0 + mins(120)).is_empty());
        // The caller wakes past the limit; decide stays silent.
        plan.mark_woken(&running(120), t0 + mins(120));
        assert!(plan.is_woken(&running(120)));
        assert!(pass(&plan, &running(125), t0 + mins(125)).is_empty());
        assert!(pass(&plan, &running(240), t0 + mins(240)).is_empty());
    }

    #[test]
    fn sign_of_life_within_six_hours_wakes_without_a_second_nudge() {
        // (f) First half: nudged, woken, sign of life, quiet again.
        let plan = Plan::default();
        let t0 = Instant::now();
        let anchor = SystemTime::now() - mins(20);
        assert_eq!(pass(&plan, &anchored("t", 15, anchor, None), t0), ["nudge"]);
        assert_eq!(
            pass(&plan, &anchored("t", 16, anchor, None), t0 + mins(20)),
            ["wake"]
        );
        assert_eq!(
            pass(
                &plan,
                &anchored("t", 16, anchor + mins(30), None),
                t0 + mins(30)
            ),
            ["wake"]
        );
        // Second half: nudged, then more than `NUDGE_EVERY` ago:
        // nudged first, not woken.
        let plan = Plan::default();
        assert_eq!(pass(&plan, &anchored("t", 15, anchor, None), t0), ["nudge"]);
        assert_eq!(
            pass(
                &plan,
                &anchored("t", 15, anchor, None),
                t0 + NUDGE_EVERY + mins(5)
            ),
            ["nudge"]
        );
    }

    #[test]
    fn a_new_sign_of_life_ends_the_standstill() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.last_sign_of_life = Some(SystemTime::now() - mins(20));
        assert_eq!(kinds(&plan.decide(&[q.clone()], &[], AFTER, t0)), ["nudge"]);
        assert_eq!(
            kinds(&plan.decide(&[q.clone()], &[], AFTER, t0 + mins(20))),
            ["wake"]
        );
        q.last_sign_of_life = Some(SystemTime::now());
        // The wake gate re-arms; the nudge already sent stands.
        assert_eq!(
            kinds(&plan.decide(&[q], &[], AFTER, t0 + mins(25))),
            ["wake"]
        );
    }

    #[test]
    fn a_failed_wake_is_tried_again_on_the_next_sweep() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let q = quiet("t", "g", 16);
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), &[], AFTER, t0)),
            ["nudge"]
        );
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), &[], AFTER, t0 + mins(20))),
            ["wake"]
        );
        // The request failed: forget the wake, so the next
        // sweep tries again instead of staying silent.
        plan.wake_failed(&q);
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), &[], AFTER, t0 + mins(25))),
            ["wake"]
        );
    }

    /// An event log whose appends always fail, so a coordinator's
    /// `request` errors.
    #[derive(Clone)]
    struct FailingEventLog {
        /// Appends succeed until this is set, so `Coordinator::open`
        /// (which appends) can run first.
        fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    #[async_trait::async_trait]
    impl quark_core::EventLog for FailingEventLog {
        async fn append(&self, event: quark_core::NewEvent) -> quark_core::Result<quark_core::Seq> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(quark_core::CoreError::Backend("test log is down".into()));
            }
            // Delegate to an in-memory log kept beside the flag.
            static MEM: std::sync::OnceLock<quark_core::fake::MemoryEventLog> =
                std::sync::OnceLock::new();
            MEM.get_or_init(quark_core::fake::MemoryEventLog::new)
                .append(event)
                .await
        }
        async fn read(
            &self,
            _after: quark_core::Seq,
            _limit: usize,
        ) -> quark_core::Result<Vec<quark_core::Event>> {
            Ok(Vec::new())
        }
        async fn head(&self) -> quark_core::Result<quark_core::Seq> {
            Ok(quark_core::Seq::ZERO)
        }
        async fn subscribe(
            &self,
            _after: quark_core::Seq,
        ) -> quark_core::Result<Box<dyn quark_core::Subscription>> {
            Ok(Box::new(ClosedSubscription))
        }
    }

    struct ClosedSubscription;
    #[async_trait::async_trait]
    impl quark_core::Subscription for ClosedSubscription {
        async fn next(&mut self) -> Option<quark_core::Result<quark_core::Event>> {
            None
        }
    }

    async fn coordinator(log: Arc<dyn quark_core::EventLog>) -> Arc<Coordinator> {
        Arc::new(
            Coordinator::open(
                log,
                quark_core::HostId::from("h"),
                quark_coordinator::Config::default(),
                Arc::new(quark_coordinator::NoBrain),
                Arc::new(quark_coordinator::NoHands),
            )
            .await
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn deliver_reports_whether_the_request_went_through() {
        let q = quiet("t", "g", 16);
        // No coordinator: nobody can ever be told, so this counts
        // as delivered for the gate (parking may proceed).
        assert!(deliver(&None, &q, "note", "a stuck worker", None).await);
        // A coordinator whose log is down: not delivered.
        let log = FailingEventLog {
            fail: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let failing = coordinator(Arc::new(log.clone())).await;
        log.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!deliver(&Some(failing), &q, "note", "a stuck worker", None).await);
        // A coordinator that accepts: delivered.
        let good = coordinator(Arc::new(quark_core::fake::MemoryEventLog::new())).await;
        assert!(deliver(&Some(good), &q, "note", "a stuck worker", None).await);
    }

    #[test]
    fn the_wake_note_quotes_the_end_of_the_screen() {
        let screen = (1..=30)
            .map(|i| format!("line {i}\n\n"))
            .collect::<String>();
        let note = wake_note(
            &quiet("t", "g", 16),
            Some(mins(20)),
            Some(&screen),
            None,
            None,
        );
        assert!(note.starts_with("this worker has been quiet for 16 minutes"));
        assert!(note.contains("```\nline 16\n"));
        assert!(!note.contains("line 15\n"));
        assert!(note.ends_with("line 30\n```"));
        let note = wake_note(
            &quiet("t", "g", 16),
            None,
            None,
            None,
            Some("a dialog or menu is on its screen"),
        );
        assert!(note.contains("was not nudged: a dialog or menu is on its screen"));
        assert!(!note.contains("```"));
    }
}
