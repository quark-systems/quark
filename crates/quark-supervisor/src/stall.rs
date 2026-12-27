//! Workers that stalled: their turn died on an error that passes by itself,
//! or the host slept or restarted under them, and they now sit at their
//! prompt until someone types.
//!
//! Two signs, both read off the worker's screen each supervision pass:
//!
//! - **An error line.** A harness that loses its connection mid-turn prints
//!   a line such as Kiro's `Your connection was interrupted. Please try
//!   again in a moment.` and waits. The manifest's
//!   `turn_signals.stall_patterns` name these lines; one within the last
//!   [`TAIL`] non-blank lines of a screen that stays still is a stall.
//! - **A gap.** The supervisor's wall clock jumped past its monotonic one
//!   (the host slept), or quarkd starts with its last heartbeat long ago
//!   (the host or quarkd was down). A worker whose screen has not changed
//!   since and shows its harness's idle prompt was cut off mid-turn.
//!
//! A stalled worker is steered to carry on once its screen has stayed still
//! for the settle time, doubling each further attempt (1, 2, 4, 8 minutes
//! by default). One that keeps stalling past its allowance is escalated:
//! marked unhealthy and its task blocked, which wakes the coordinator. A
//! worker that then gets going again (its screen moves on with no error at
//! the bottom) is marked healthy and its task resumes. Nothing is typed
//! while a dialog, menu or permission prompt is on screen, where text could
//! pick an option.

use std::time::{Duration, Instant};

/// Non-blank lines at the bottom of the screen an error line must be in:
/// the harness's own chrome (status, composer, hints) sits below it.
pub(crate) const TAIL: usize = 12;
/// Attempts count afresh once a worker has gone this long without a nudge.
pub(crate) const RESET: Duration = Duration::from_secs(15 * 60);
/// A clock jump or heartbeat gap this long counts as the host having slept
/// or quarkd having been down.
pub const WAKE_GAP: Duration = Duration::from_secs(60);
/// Reason prefix of the ill health an escalated stall records, so only
/// those are cleared when the worker gets going again.
pub(crate) const REASON: &str = "the worker keeps stalling";

/// Why a worker stalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The error line on its screen.
    Error(String),
    /// The host slept or restarted, and the worker sat at its prompt since.
    Woke,
}

impl Cause {
    pub(crate) fn describe(&self) -> String {
        match self {
            Cause::Error(line) => format!("its turn stopped on a connection error ({line})"),
            Cause::Woke => "the machine slept or restarted and it sat at its prompt since".into(),
        }
    }

    /// What the worker is told.
    pub(crate) fn message(&self) -> String {
        match self {
            Cause::Error(line) => format!(
                "Quark: your last turn stopped on a connection error (`{line}`), not on \
                 anything you did. Carry on from where you stopped."
            ),
            Cause::Woke => "Quark: this machine slept or restarted while you were working, \
                            which may have cut your last turn off. If you were in the middle \
                            of something, carry on from where you stopped; if you are \
                            waiting on something, report it."
                .into(),
        }
    }
}

/// What one pass saw on the worker's screen.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    /// Hash of the raw screen, to tell a still screen.
    pub screen: u64,
    /// The stall error line near the bottom, if any.
    pub error: Option<String>,
    /// The harness's idle prompt is on screen.
    pub idle: bool,
    /// A dialog, menu or prompt is on screen: type nothing.
    pub dialog: bool,
    /// The task is blocked (only a recovery is looked for then).
    pub blocked: bool,
    /// When the supervisor last noticed a sleep or restart.
    pub woke: Option<Instant>,
}

/// What to do about the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    Nothing,
    /// Steer it to carry on; `attempt` counts from 1.
    Nudge {
        cause: Cause,
        attempt: u32,
    },
    /// It kept stalling after `attempts` nudges.
    Escalate {
        cause: Cause,
        attempts: u32,
    },
    /// It got going again after being escalated.
    Recovered,
}

/// Tunables, from the supervisor's config.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// How long a stalled screen stays still before the first nudge; each
    /// further one waits twice as long as the one before.
    pub settle: Duration,
    /// Nudges before escalating.
    pub retries: u32,
}

impl Limits {
    fn wait(&self, attempts: u32) -> Duration {
        self.settle.saturating_mul(1 << attempts.min(6))
    }
}

/// One worker's stall state, kept with its watch (in memory: a restarted
/// daemon starts over, which costs at most one more nudge).
#[derive(Debug, Default)]
pub(crate) struct Stall {
    /// The still stretch being timed: its screen and when it began.
    still: Option<(u64, Instant)>,
    attempts: u32,
    last_nudge: Option<Instant>,
    escalated: bool,
    /// The wake last taken into account, and the screen then while the
    /// worker has not moved since.
    wake: Option<Instant>,
    wake_screen: Option<u64>,
}

impl Stall {
    pub(crate) fn observe(&mut self, seen: &Seen, limits: Limits, now: Instant) -> Act {
        if seen.woke != self.wake {
            self.wake = seen.woke;
            self.wake_screen = seen.woke.map(|_| seen.screen);
        }
        if self.wake_screen.is_some_and(|s| s != seen.screen) {
            self.wake_screen = None;
        }
        if seen.dialog {
            self.still = None;
            return Act::Nothing;
        }
        let cause = match &seen.error {
            Some(line) => Some(Cause::Error(line.clone())),
            None if seen.idle && self.wake_screen.is_some() => Some(Cause::Woke),
            None => None,
        };
        let Some(cause) = cause else {
            self.still = None;
            if self.escalated {
                self.escalated = false;
                self.attempts = 0;
                return Act::Recovered;
            }
            return Act::Nothing;
        };
        if seen.blocked && !self.escalated {
            // Blocked for another reason: its own business.
            self.still = None;
            return Act::Nothing;
        }
        let since = match self.still {
            Some((screen, since)) if screen == seen.screen => since,
            _ => {
                if self
                    .last_nudge
                    .is_some_and(|t| now.saturating_duration_since(t) >= RESET)
                {
                    self.attempts = 0;
                }
                self.still = Some((seen.screen, now));
                now
            }
        };
        if now.saturating_duration_since(since) < limits.wait(self.attempts) {
            return Act::Nothing;
        }
        if self.attempts >= limits.retries {
            if self.escalated {
                return Act::Nothing;
            }
            self.escalated = true;
            return Act::Escalate {
                cause,
                attempts: self.attempts,
            };
        }
        self.attempts += 1;
        self.last_nudge = Some(now);
        // Time the next attempt from this one, in case the nudge waits.
        self.still = Some((seen.screen, now));
        if cause == Cause::Woke {
            self.wake_screen = None;
        }
        Act::Nudge {
            cause,
            attempt: self.attempts,
        }
    }
}

/// The stall error line within the last [`TAIL`] non-blank lines of
/// `screen`, trimmed of the harness's bullet.
pub(crate) fn error_line(screen: &str, patterns: &[String]) -> Option<String> {
    if patterns.is_empty() {
        return None;
    }
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(TAIL)..]
        .iter()
        .rev()
        .find(|l| patterns.iter().any(|p| l.contains(p.as_str())))
        .map(|l| {
            l.trim()
                .trim_start_matches(['●', '•', '✕', '✗', '■', '⎿', '!', '*'])
                .trim()
                .to_string()
        })
}

/// Whether the host slept between two passes: the wall clock moved on
/// [`WAKE_GAP`] further than the monotonic one, which stops while asleep.
pub(crate) fn slept(mono: Duration, wall: Duration) -> bool {
    wall.saturating_sub(mono) >= WAKE_GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        settle: Duration::from_secs(60),
        retries: 3,
    };

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn err(screen: u64) -> Seen {
        Seen {
            screen,
            error: Some("Your connection was interrupted.".into()),
            idle: true,
            dialog: false,
            blocked: false,
            woke: None,
        }
    }

    fn working(screen: u64) -> Seen {
        Seen {
            error: None,
            idle: false,
            ..err(screen)
        }
    }

    #[test]
    fn finds_the_error_line_near_the_bottom_only() {
        let pats = vec!["Your connection was interrupted".to_string()];
        let kiro = "  Actually I\n\n● Your connection was interrupted. Please try again in a moment.\n\n▸ Credits: turn 35.57 • session 35.57 | Time: 13m 16s\n\nTrust All Tools active, confirmations are off · /quit to exit\n\nDefault · claude-opus-5.5 · medium · 20%\n~/wt (quark/x)\n\n› ask a question or describe a task\n";
        assert_eq!(
            error_line(kiro, &pats).as_deref(),
            Some("Your connection was interrupted. Please try again in a moment.")
        );
        let scrolled = format!("{kiro}{}", "output\n".repeat(TAIL));
        assert_eq!(error_line(&scrolled, &pats), None);
        assert_eq!(error_line(kiro, &[]), None);
    }

    #[test]
    fn nudges_with_backoff_then_escalates_then_recovers() {
        let mut s = Stall::default();
        let t0 = Instant::now();
        assert_eq!(s.observe(&err(1), LIMITS, t0), Act::Nothing);
        assert_eq!(s.observe(&err(1), LIMITS, t0 + secs(30)), Act::Nothing);
        assert!(matches!(
            s.observe(&err(1), LIMITS, t0 + secs(60)),
            Act::Nudge {
                attempt: 1,
                cause: Cause::Error(_)
            }
        ));
        // The nudge was typed and the agent failed again: a new still
        // stretch, which now waits twice as long.
        let t1 = t0 + secs(90);
        assert_eq!(s.observe(&err(2), LIMITS, t1), Act::Nothing);
        assert_eq!(s.observe(&err(2), LIMITS, t1 + secs(119)), Act::Nothing);
        assert!(matches!(
            s.observe(&err(2), LIMITS, t1 + secs(120)),
            Act::Nudge { attempt: 2, .. }
        ));
        // A nudge that did not move the screen is tried again later.
        assert!(matches!(
            s.observe(&err(2), LIMITS, t1 + secs(360)),
            Act::Nudge { attempt: 3, .. }
        ));
        let t2 = t1 + secs(400);
        assert_eq!(s.observe(&err(3), LIMITS, t2), Act::Nothing);
        assert!(matches!(
            s.observe(&err(3), LIMITS, t2 + secs(480)),
            Act::Escalate { attempts: 3, .. }
        ));
        // Escalated once only.
        assert_eq!(s.observe(&err(3), LIMITS, t2 + secs(5000)), Act::Nothing);
        // Blocked, then someone steers it and it works again.
        let blocked = Seen {
            blocked: true,
            ..working(4)
        };
        assert_eq!(s.observe(&blocked, LIMITS, t2 + secs(6000)), Act::Recovered);
        assert_eq!(
            s.observe(&working(5), LIMITS, t2 + secs(6001)),
            Act::Nothing
        );
    }

    #[test]
    fn a_worker_that_moves_on_is_left_alone() {
        let mut s = Stall::default();
        let t0 = Instant::now();
        s.observe(&err(1), LIMITS, t0);
        assert_eq!(s.observe(&working(2), LIMITS, t0 + secs(30)), Act::Nothing);
        // The error is back: its own still stretch.
        assert_eq!(s.observe(&err(3), LIMITS, t0 + secs(70)), Act::Nothing);
        // Changing screens (a spinner) are never a stall.
        for i in 0..10 {
            assert_eq!(
                s.observe(&err(10 + i), LIMITS, t0 + secs(100 + 60 * i)),
                Act::Nothing
            );
        }
    }

    #[test]
    fn attempts_reset_after_a_quiet_while() {
        let mut s = Stall::default();
        let mut t = Instant::now();
        for screen in 0..3 {
            s.observe(&err(screen), LIMITS, t);
            t += LIMITS.wait(screen as u32);
            assert!(matches!(
                s.observe(&err(screen), LIMITS, t),
                Act::Nudge { .. }
            ));
        }
        t += RESET;
        s.observe(&err(9), LIMITS, t);
        assert!(matches!(
            s.observe(&err(9), LIMITS, t + LIMITS.settle),
            Act::Nudge { attempt: 1, .. }
        ));
    }

    #[test]
    fn nothing_is_typed_into_a_dialog_or_a_task_blocked_otherwise() {
        let mut s = Stall::default();
        let t0 = Instant::now();
        let dialog = Seen {
            dialog: true,
            ..err(1)
        };
        s.observe(&dialog, LIMITS, t0);
        assert_eq!(s.observe(&dialog, LIMITS, t0 + secs(600)), Act::Nothing);
        let blocked = Seen {
            blocked: true,
            ..err(1)
        };
        assert_eq!(s.observe(&blocked, LIMITS, t0 + secs(700)), Act::Nothing);
        assert_eq!(s.observe(&blocked, LIMITS, t0 + secs(1400)), Act::Nothing);
    }

    #[test]
    fn after_a_wake_an_idle_worker_that_did_not_move_is_nudged_once() {
        let mut s = Stall::default();
        let t0 = Instant::now();
        let idle = |screen, woke| Seen {
            error: None,
            idle: true,
            woke,
            ..err(screen)
        };
        // Idle at its prompt with no wake: the fleet check's business.
        assert_eq!(s.observe(&idle(1, None), LIMITS, t0), Act::Nothing);
        assert_eq!(
            s.observe(&idle(1, None), LIMITS, t0 + secs(600)),
            Act::Nothing
        );
        let woke = Some(t0 + secs(600));
        assert_eq!(
            s.observe(&idle(1, woke), LIMITS, t0 + secs(601)),
            Act::Nothing
        );
        assert_eq!(
            s.observe(&idle(1, woke), LIMITS, t0 + secs(661)),
            Act::Nudge {
                cause: Cause::Woke,
                attempt: 1
            }
        );
        assert_eq!(
            s.observe(&idle(1, woke), LIMITS, t0 + secs(2000)),
            Act::Nothing
        );

        // A worker busy at the wake that moved on afterwards is left alone.
        let mut s = Stall::default();
        s.observe(&working(1), LIMITS, t0);
        s.observe(&working(1), LIMITS, t0 + secs(1));
        s.observe(&idle(2, woke), LIMITS, t0 + secs(601));
        assert_eq!(
            s.observe(&idle(3, woke), LIMITS, t0 + secs(700)),
            Act::Nothing
        );
        assert_eq!(
            s.observe(&idle(3, woke), LIMITS, t0 + secs(900)),
            Act::Nothing
        );
    }

    #[test]
    fn opencode_refuses_a_variant_it_has_none_of() {
        let pats = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "opencode")
            .expect("opencode manifest")
            .turn_signals
            .fatal_patterns
            .clone();
        assert_eq!(
            error_line(
                "glimmer [low]\nVariant unavailable for genesis/glimmer: low\n\n› ",
                &pats
            )
            .as_deref(),
            Some("Variant unavailable for genesis/glimmer: low")
        );
        assert_eq!(error_line("glimmer [xhigh]\n\n› ", &pats), None);
    }

    fn kiro_patterns() -> Vec<String> {
        quark_harness::builtin()
            .iter()
            .find(|m| m.id == "kiro")
            .expect("kiro manifest")
            .turn_signals
            .stall_patterns
            .clone()
    }

    /// A real Kiro 3.8.1 screen after a turn died on a transient error:
    /// the error, then about eight lines of chrome below it.
    fn kiro_screen(error: &str) -> String {
        format!(
            "  Reading crates/foo/src/lib.rs\n\n● {error}\n\n▸ Credits: turn 12.04 • session 80.11 | Time: 4m 2s\n\nTrust All Tools active, confirmations are off · /quit to exit\n\nDefault · claude-opus-5.5 · medium · 31%\n~/src/tempo (tempo/hdfk)\n\n› ask a question or describe a task\n"
        )
    }

    #[test]
    fn finds_kiro_transient_errors_on_a_real_screen() {
        let pats = kiro_patterns();
        for line in [
            "Kiro cannot reach the network. Check your connection and try again.",
            "A network error occurred. Please try again.",
            "The model service returned a temporary error. Please try again.",
        ] {
            assert_eq!(
                error_line(&kiro_screen(line), &pats).as_deref(),
                Some(line),
                "{line}"
            );
        }
        // Errors that do not pass by themselves are not stalls.
        for line in [
            "You are not signed in. Run kiro-cli login.",
            "You have reached your usage limit for this month.",
            "Proxy authentication required (407).",
            "TLS handshake failed: certificate verify failed.",
        ] {
            assert_eq!(error_line(&kiro_screen(line), &pats), None, "{line}");
        }
    }

    #[test]
    fn a_turn_that_dies_on_a_network_error_after_a_wake_is_nudged() {
        // Tempo, after the lid opened: the wake pass saw Kiro busy, then
        // its turn died 15s later with Kiro's network error.
        let pats = kiro_patterns();
        let screen =
            kiro_screen("Kiro cannot reach the network. Check your connection and try again.");
        let mut s = Stall::default();
        let t0 = Instant::now();
        let woke = Some(t0);
        let busy = Seen { woke, ..working(1) };
        assert_eq!(s.observe(&busy, LIMITS, t0), Act::Nothing);
        let died = Seen {
            screen: 2,
            error: error_line(&screen, &pats),
            idle: true,
            dialog: false,
            blocked: false,
            woke,
        };
        assert_eq!(s.observe(&died, LIMITS, t0 + secs(15)), Act::Nothing);
        assert_eq!(
            s.observe(&died, LIMITS, t0 + secs(15) + LIMITS.settle),
            Act::Nudge {
                cause: Cause::Error(
                    "Kiro cannot reach the network. Check your connection and try again.".into()
                ),
                attempt: 1
            }
        );
    }

    #[test]
    fn a_clock_jump_is_a_sleep() {
        assert!(!slept(secs(2), secs(3)));
        assert!(slept(secs(2), secs(2) + WAKE_GAP));
    }
}
