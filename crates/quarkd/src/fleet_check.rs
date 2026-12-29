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
//!    on or carry on. At most once in [`NUDGE_EVERY`], and never while its
//!    screen shows a dialog or menu, where typed text could pick an option;
//! 2. when it is quiet that long again after its nudge, or it shows a
//!    dialog, the coordinator is woken with what its screen shows, to
//!    steer, answer, relaunch or cancel it, or ask the user. At most once in
//!    [`WAKE_EVERY`] per worker, so one the coordinator chose to leave
//!    waiting does not wake it every pass.
//!
//! `QUARK_FLEET_CHECK_SECS` changes the interval; 0 turns the check off.
//! What it remembers is in memory: after a daemon restart quiet time counts
//! again from zero, so the worst case is one more nudge.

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
/// Most one coordinator wake per worker in this long.
pub const WAKE_EVERY: Duration = Duration::from_secs(2 * 60 * 60);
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
}

/// Which quiet workers to nudge and which to wake the coordinator about.
#[derive(Default)]
pub struct Plan {
    seen: Mutex<HashMap<(ProjectId, TaskId), Seen>>,
}

impl Plan {
    /// Decide for every running worker in `quiet`; workers no longer
    /// listed are forgotten. A worker is stuck once quiet for `after`.
    pub fn decide(&self, quiet: &[Quiet], after: Duration, now: Instant) -> Vec<Act> {
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|k, _| quiet.iter().any(|q| (&q.project, &q.task) == (&k.0, &k.1)));
        let mut acts = Vec::new();
        for q in quiet {
            let s = seen.entry((q.project.clone(), q.task.clone())).or_default();
            if s.generation != q.generation {
                // A new worker for the task starts with a clean slate.
                *s = Seen {
                    generation: q.generation.clone(),
                    ..Seen::default()
                };
            }
            if q.idle < after {
                continue;
            }
            if q.read_round && !q.stopped_mid && q.read_round_nudged && s.nudged.is_none() {
                // The nudge is in the log, so a restart does not
                // nudge about this message twice: go straight to
                // the wake stage.
                s.nudged = Some(now - after - Duration::from_secs(1));
            }
            let since = |t: Option<Instant>| t.map(|t| now.saturating_duration_since(t));
            match since(s.nudged) {
                Some(ago) if ago < NUDGE_EVERY => {
                    // Quiet a whole stretch again after its nudge.
                    if ago < after || since(s.woken).is_some_and(|w| w < WAKE_EVERY) {
                        continue;
                    }
                    s.woken = Some(now);
                    acts.push(Act::Wake {
                        quiet: q.clone(),
                        nudged: Some(ago),
                    });
                }
                _ => {
                    s.nudged = Some(now);
                    acts.push(Act::Nudge(q.clone()));
                }
            }
        }
        acts
    }

    /// A wake for `q` did not go through: forget that it was woken,
    /// so the next sweep tries again instead of waiting out
    /// [`WAKE_EVERY`] for a wake nobody received.
    pub fn wake_failed(&self, q: &Quiet) {
        if let Some(s) = self
            .seen
            .lock()
            .unwrap()
            .get_mut(&(q.project.clone(), q.task.clone()))
        {
            s.woken = None;
        }
    }

    /// The nudge for `q` found a dialog: wake the coordinator instead,
    /// unless it was woken for this worker recently. Returns whether to.
    pub fn dialog(&self, q: &Quiet, now: Instant) -> bool {
        let mut seen = self.seen.lock().unwrap();
        let Some(s) = seen.get_mut(&(q.project.clone(), q.task.clone())) else {
            return false;
        };
        if s.woken
            .is_some_and(|w| now.saturating_duration_since(w) < WAKE_EVERY)
        {
            return false;
        }
        s.woken = Some(now);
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

/// What the coordinator is told about a worker that stopped in the
/// middle of a new round after its nudge: what it last reported, how
/// long ago, and whether its worktree has uncommitted changes.
pub fn stopped_mid_wake_note(
    q: &Quiet,
    nudged: Option<Duration>,
    screen: Option<&str>,
    uncommitted: Option<bool>,
) -> String {
    let mins = |d: Duration| d.as_secs() / 60;
    let mut note = format!(
        "this worker stopped in the middle of a new round: it reported `working` after its \
         last done, then its turn ended, and it has been quiet for {} minutes",
        mins(q.idle)
    );
    if let Some(r) = &q.last_report {
        note.push_str(&format!(
            " (its last report, {} minutes ago, said: {})",
            SystemTime::now()
                .duration_since(r.at)
                .map(mins)
                .unwrap_or_default(),
            first_line(&r.note)
        ));
    }
    wake_note_tail(
        &mut note,
        nudged,
        screen,
        uncommitted,
        ". It stopped before reporting done, so it is not waiting. Look at it and \
         unblock it: steer it, relaunch or cancel it, or ask the user.",
    );
    note
}

/// The shared tail of a stopped-mid and a read-round wake note:
/// how the nudge went, uncommitted work, the closing sentence,
/// and the end of the screen.
fn wake_note_tail(
    note: &mut String,
    nudged: Option<Duration>,
    screen: Option<&str>,
    uncommitted: Option<bool>,
    closing: &str,
) {
    let mins = |d: Duration| d.as_secs() / 60;
    match nudged {
        Some(ago) => note.push_str(&format!(" after it was nudged {} minutes ago", mins(ago))),
        None => note.push_str(" on a dialog or menu, so it was not nudged"),
    }
    match uncommitted {
        Some(true) => note.push_str(". Its worktree has uncommitted changes"),
        Some(false) => note.push_str(". Its worktree has no uncommitted changes"),
        None => {}
    }
    note.push_str(closing);
    if let Some(screen) = screen {
        let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = &lines[lines.len().saturating_sub(SCREEN_LINES)..];
        if !tail.is_empty() {
            note.push_str("\nIts screen ends:\n```\n");
            note.push_str(&tail.join("\n"));
            note.push_str("\n```");
        }
    }
}

fn first_line(text: &str) -> String {
    let line: String = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(120)
        .collect();
    line
}

/// What the coordinator is told about a stuck worker.
pub fn wake_note(q: &Quiet, nudged: Option<Duration>, screen: Option<&str>) -> String {
    let mins = |d: Duration| d.as_secs() / 60;
    let mut note = match nudged {
        Some(ago) => format!(
            "this worker has been stuck: quiet again for {} minutes after it was nudged {} \
             minutes ago.",
            mins(q.idle),
            mins(ago)
        ),
        None => format!(
            "this worker has been quiet for {} minutes on a dialog or menu, so it was not \
             nudged.",
            mins(q.idle)
        ),
    };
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
) -> bool {
    let Some(c) = coordinator else {
        tracing::warn!(project = %q.project, task = %q.task, "no coordinator runs to tell about {what}; the wake gate is recorded so the worker is not left running for ever");
        return true;
    };
    match c.request(&q.project, Some(q.task.clone()), note, BY).await {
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
    /// When a stopped-mid worker was woken about a background command
    /// past the limit, so it is not woken every sweep.
    background_woken: Mutex<HashMap<(ProjectId, TaskId), Instant>>,
}

impl FleetCheck {
    pub fn new(supervisor: Arc<Supervisor>, coordinator: Option<Arc<Coordinator>>) -> Self {
        Self {
            supervisor,
            coordinator,
            plan: Plan::default(),
            background_woken: Mutex::default(),
        }
    }

    /// One sweep. Returns what it did.
    pub async fn check(&self) -> Vec<Act> {
        let after = self.supervisor.config().stale_after;
        let now = Instant::now();
        let limit = self.supervisor.config().background_limit;
        let mut eligible = Vec::new();
        let mut over_limit = Vec::new();
        for q in self.supervisor.quiet_workers() {
            // In a turn with `working` after a `done` (`round_open`):
            // a background command may still be running, so the same
            // background gate as a stopped-mid worker applies.
            if !q.stopped_mid && !q.round_open {
                eligible.push(q);
                continue;
            }
            match self.supervisor.background_state(&q.project, &q.task).await {
                // No command, or cannot tell (every agent but
                // OpenCode, an older relay, a host out of reach): a
                // nudge does no harm to a worker waiting on a
                // command, so nudge and wake at the usual times;
                // parking alone waits until the limit.
                quark_supervisor::BackgroundState::None
                | quark_supervisor::BackgroundState::Unknown => eligible.push(q),
                // A command is provably running: stay quiet until
                // the limit, then tell the coordinator.
                quark_supervisor::BackgroundState::Running => {
                    if q.idle >= limit {
                        over_limit.push(q);
                    }
                }
            }
        }
        let mut done = Vec::new();
        // Waiting workers (no open round) idle past the limit with
        // a command provably running: tell the coordinator first,
        // as for an open round, so parking is never silent.
        for q in self
            .supervisor
            .background_waiting()
            .into_iter()
            .filter(|q| q.idle >= limit)
        {
            if matches!(
                self.supervisor.background_state(&q.project, &q.task).await,
                quark_supervisor::BackgroundState::Running
            ) && !self.background_woken_recently(&q, now)
                && self.wake_background(&q).await
            {
                self.background_woken
                    .lock()
                    .unwrap()
                    .insert((q.project.clone(), q.task.clone()), now);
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
        for q in over_limit {
            if self.background_woken_recently(&q, now) {
                continue;
            }
            // Record only after the wake went through: an error
            // leaves the gate and the throttle unset, so a later
            // sweep tries again instead of parking silently.
            if self.wake_background(&q).await {
                self.background_woken
                    .lock()
                    .unwrap()
                    .insert((q.project.clone(), q.task.clone()), now);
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
        let acts = self.plan.decide(&eligible, after, now);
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
                                if self.wake(&q, None, Some(&screen)).await {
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
                    let woken = if quiet.stopped_mid || quiet.stopped_read {
                        let screen = self.supervisor.screen(&quiet.project, &quiet.task).await;
                        let uncommitted = self
                            .supervisor
                            .worktree_uncommitted(&quiet.project, &quiet.task)
                            .await;
                        self.wake_stopped_mid(&quiet, nudged, screen.ok().as_deref(), uncommitted)
                            .await
                    } else {
                        let screen = self.supervisor.screen(&quiet.project, &quiet.task).await;
                        self.wake(&quiet, nudged, screen.ok().as_deref()).await
                    };
                    if woken {
                        stalled(&quiet, "coordinator_woken");
                        if quiet.stopped_mid || quiet.round_open {
                            // Parking waits for this: record the wake
                            // only now that it went through, so the
                            // supervisor parks only after it.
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

    fn background_woken_recently(&self, q: &Quiet, now: Instant) -> bool {
        self.background_woken
            .lock()
            .unwrap()
            .get(&(q.project.clone(), q.task.clone()))
            .is_some_and(|at| now.saturating_duration_since(*at) < WAKE_EVERY)
    }

    /// Whether a wake about a provably running background command
    /// past the limit went through. Only reached when a command is
    /// provably running; "cannot tell" is nudged and woken at the
    /// usual times instead.
    async fn wake_background(&self, q: &Quiet) -> bool {
        let mins = q.idle.as_secs() / 60;
        let note = if q.stopped_mid {
            format!(
                "this worker reported `working` after its last done, then its turn ended, \
                 and it has been quiet for {mins} minutes with a background command still \
                 running. Look at it and unblock it: steer it, relaunch or cancel it, or \
                 ask the user."
            )
        } else if q.stopped_read {
            let mut note = format!(
                "this worker read a message and ended its turn without reporting, and \
                 has been quiet for {mins} minutes with a background command still running",
            );
            if let Some(message) = &q.read_message {
                note.push_str(&format!(" (the message: {message})"));
            }
            note.push_str(
                ". Look at it and unblock it: steer it, relaunch or cancel it, or ask \
                 the user.",
            );
            note
        } else if q.round_open {
            // Still in a turn (a `working` report after `done`):
            // the command runs, the turn has not ended.
            format!(
                "this worker is still in a turn with a background command still running, \
                 and has been quiet for {mins} minutes. Look at it and unblock it: steer \
                 it, relaunch or cancel it, or ask the user."
            )
        } else {
            // From `background_waiting`: no open round, waiting
            // after `done` (or on a decision), command still running.
            format!(
                "this worker is waiting with a background command still running, and \
                 has been quiet for {mins} minutes. Look at it and unblock it: steer \
                 it, relaunch or cancel it, or ask the user."
            )
        };
        deliver(
            &self.coordinator,
            q,
            &note,
            "a background command past the limit",
        )
        .await
    }

    async fn wake_stopped_mid(
        &self,
        q: &Quiet,
        nudged: Option<Duration>,
        screen: Option<&str>,
        uncommitted: Option<bool>,
    ) -> bool {
        let note = if q.stopped_read {
            let mut note = format!(
                "this worker read a message and ended its turn without reporting, and \
                 has been quiet for {} minutes",
                q.idle.as_secs() / 60
            );
            if let Some(message) = &q.read_message {
                note.push_str(&format!(" (the message: {message})"));
            }
            wake_note_tail(
                &mut note,
                nudged,
                screen,
                uncommitted,
                ". The round is still open: it has not reported done or asked. Look at it \
                 and unblock it: steer it, relaunch or cancel it, or ask the user.",
            );
            note
        } else {
            stopped_mid_wake_note(q, nudged, screen, uncommitted)
        };
        deliver(
            &self.coordinator,
            q,
            &note,
            "a worker that stopped before reporting done",
        )
        .await
    }

    async fn wake(&self, q: &Quiet, nudged: Option<Duration>, screen: Option<&str>) -> bool {
        let note = wake_note(q, nudged, screen);
        deliver(&self.coordinator, q, &note, "a stuck worker").await
    }

    /// Check every `every` until the task is aborted.
    pub async fn run(self, every: Duration) {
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
        assert!(plan.decide(&[quiet("t", "g", 10)], AFTER, t0).is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 16)], AFTER, t0 + mins(5))),
            ["nudge"]
        );
        // The nudge was typed, so the screen moved; not quiet long enough.
        assert!(plan
            .decide(&[quiet("t", "g", 5)], AFTER, t0 + mins(10))
            .is_empty());
        // A screen the nudge did not move is not taken as a new stretch.
        assert!(plan
            .decide(&[quiet("t", "g", 26)], AFTER, t0 + mins(15))
            .is_empty());
        let acts = plan.decide(&[quiet("t", "g", 16)], AFTER, t0 + mins(25));
        assert_eq!(kinds(&acts), ["wake"]);
        assert!(matches!(&acts[0], Act::Wake { nudged: Some(d), .. } if *d == mins(20)));
        // Woken once; still stuck later does not wake it every pass.
        assert!(plan
            .decide(&[quiet("t", "g", 40)], AFTER, t0 + mins(50))
            .is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 150)], AFTER, t0 + mins(150))),
            ["wake"]
        );
    }

    #[test]
    fn a_stopped_mid_worker_is_nudged_then_the_coordinator_is_woken() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.stopped_mid = true;
        assert_eq!(kinds(&plan.decide(&[q.clone()], AFTER, t0)), ["nudge"]);
        assert!(plan.decide(&[q.clone()], AFTER, t0 + mins(5)).is_empty());
        assert_eq!(kinds(&plan.decide(&[q], AFTER, t0 + mins(20))), ["wake"]);
    }

    #[test]
    fn a_read_round_already_nudged_in_the_log_wakes_not_nudges_again() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let mut q = quiet("t", "g", 16);
        q.read_round = true;
        q.read_round_nudged = true;
        q.round_open = true;
        assert_eq!(kinds(&plan.decide(&[q.clone()], AFTER, t0)), ["wake"]);
        assert!(plan.decide(&[q], AFTER, t0 + mins(5)).is_empty());
    }

    #[test]
    fn a_worker_that_carries_on_is_left_alone() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], AFTER, t0)),
            ["nudge"]
        );
        for i in 1..10 {
            assert!(plan
                .decide(&[quiet("t", "g", 2)], AFTER, t0 + mins(5 * i))
                .is_empty());
        }
    }

    #[test]
    fn a_new_worker_or_a_finished_task_starts_over() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g1", 15)], AFTER, t0)),
            ["nudge"]
        );
        // Relaunched: the new generation gets its own nudge.
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g2", 15)], AFTER, t0 + mins(20))),
            ["nudge"]
        );
        // Gone from the running list, then back: forgotten in between.
        assert!(plan.decide(&[], AFTER, t0 + mins(25)).is_empty());
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g2", 15)], AFTER, t0 + mins(40))),
            ["nudge"]
        );
    }

    #[test]
    fn nudges_are_rationed() {
        let plan = Plan::default();
        let t0 = Instant::now();
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], AFTER, t0)),
            ["nudge"]
        );
        // It answered, then went quiet again: the coordinator hears of it.
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], AFTER, t0 + mins(60))),
            ["wake"]
        );
        // Past the nudge window it is nudged again first.
        assert_eq!(
            kinds(&plan.decide(&[quiet("t", "g", 15)], AFTER, t0 + NUDGE_EVERY)),
            ["nudge"]
        );
    }

    #[test]
    fn a_dialog_wakes_the_coordinator_once_in_a_while() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let q = quiet("t", "g", 15);
        plan.decide(std::slice::from_ref(&q), AFTER, t0);
        assert!(plan.dialog(&q, t0));
        assert!(!plan.dialog(&q, t0 + mins(30)));
        assert!(plan.dialog(&q, t0 + WAKE_EVERY));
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
        let note = stopped_mid_wake_note(&q, Some(mins(10)), None, Some(true));
        assert!(note.contains("stopped in the middle of a new round"));
        assert!(note.contains("last report, 18 minutes ago"));
        assert!(note.contains("fixing the review comment"));
        assert!(note.contains("uncommitted changes"));
        assert!(note.contains("not waiting"));
        assert!(
            !stopped_mid_wake_note(&q, Some(mins(10)), None, Some(false))
                .contains("has uncommitted changes.")
        );
    }

    #[test]
    fn a_failed_wake_is_tried_again_on_the_next_sweep() {
        let plan = Plan::default();
        let t0 = Instant::now();
        let q = quiet("t", "g", 16);
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), AFTER, t0)),
            ["nudge"]
        );
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), AFTER, t0 + mins(20))),
            ["wake"]
        );
        // The request failed: forget the wake, so it is not held
        // back for WAKE_EVERY by a wake nobody received.
        plan.wake_failed(&q);
        assert_eq!(
            kinds(&plan.decide(std::slice::from_ref(&q), AFTER, t0 + mins(25))),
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
        assert!(deliver(&None, &q, "note", "a stuck worker").await);
        // A coordinator whose log is down: not delivered.
        let log = FailingEventLog {
            fail: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let failing = coordinator(Arc::new(log.clone())).await;
        log.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!deliver(&Some(failing), &q, "note", "a stuck worker").await);
        // A coordinator that accepts: delivered.
        let good = coordinator(Arc::new(quark_core::fake::MemoryEventLog::new())).await;
        assert!(deliver(&Some(good), &q, "note", "a stuck worker").await);
    }

    #[test]
    fn the_wake_note_quotes_the_end_of_the_screen() {
        let screen = (1..=30)
            .map(|i| format!("line {i}\n\n"))
            .collect::<String>();
        let note = wake_note(&quiet("t", "g", 16), Some(mins(20)), Some(&screen));
        assert!(note.starts_with("this worker has been stuck: quiet again for 16 minutes"));
        assert!(note.contains("```\nline 16\n"));
        assert!(!note.contains("line 15\n"));
        assert!(note.ends_with("line 30\n```"));
        let note = wake_note(&quiet("t", "g", 16), None, None);
        assert!(note.contains("on a dialog or menu"));
        assert!(!note.contains("```"));
    }
}
