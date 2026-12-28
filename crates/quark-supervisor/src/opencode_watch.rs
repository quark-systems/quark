//! Watching a running OpenCode worker's own server.
//!
//! `opencode mini --standalone` starts a child `opencode serve
//! --stdio`. If that child dies, the `mini` process stays alive with a
//! frozen screen and Quark's session still looks live, so the death
//! would never be noticed. A worker is taken as crashed only after
//! its server was seen present once (or the generation is proven to
//! have run, from a `busy` signal on a steer) and then seen gone on
//! [`GONE_POLLS`] consecutive checks, the checks at least
//! [`CHECK_EVERY`] apart. `Unknown` — no pid, an unreachable host, an
//! old relay, an unreadable process table — never counts as gone.
//!
//! Whether the session is live in another server is decided by
//! [`quark_harness::opencode::claimed`]: only a claim newer than
//! the first moment this server was known gone is sure evidence.
//! That first-Gone time is kept in the claim's own clock (the
//! host's, from the relay's answer, on a worker host).

use std::time::{Duration, Instant};

use quark_harness::opencode::ServerState;

/// How often one worker's server is checked, by time, not by pass.
pub const CHECK_EVERY: Duration = Duration::from_secs(15);

/// Consecutive gone checks before a worker is treated as crashed.
pub const GONE_POLLS: u32 = 2;

/// How long "cannot tell" holds recovery before it is released:
/// the database may be locked for a moment, but a hold that never
/// ends is a stuck task.
pub const UNKNOWN_HOLD: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub struct ServerWatch {
    /// A `serve --stdio` descendant was seen for this generation.
    pub seen_present: bool,
    /// The generation is proven to have run (a steer was read).
    pub proven: bool,
    /// First moment the server was known gone, in the claim's
    /// clock: this machine's, or a worker host's from its relay.
    pub gone_since_ms: Option<i64>,
    gone_streak: u32,
    pub last_check: Option<Instant>,
    /// When a "cannot tell" first held recovery for this generation.
    pub unknown_since: Option<Instant>,
    /// The claim seen when that hold started: if it moves, another
    /// server is running the session.
    pub unknown_claim: Option<i64>,
    /// The last answer from a worker host's relay; the pass reads
    /// this, never the relay itself.
    pub last_answer: Option<crate::hosts::ServerAnswer>,
    /// When `last_answer` landed.
    pub last_answer_at: Option<Instant>,
    /// The last mark-only answer from a worker host's relay: whether
    /// the suspended mark is still set, for a session held as live.
    pub last_mark_claimed: Option<quark_harness::opencode::Claimed>,
    /// A background ask found the host's relay too old, or out of
    /// reach, to answer: the session is not held on that alone.
    pub host_answer_none: bool,
    /// A held-session background ask is in flight.
    pub held_ask_in_flight: bool,
    /// A relay question is in flight for this worker.
    pub host_pending: bool,
    /// A background host answer confirmed the server gone; the
    /// next pass ends the screen.
    pub gone_confirmed: bool,
    /// When recovery last asked a host relay afresh for the
    /// claimed decision, so it asks at most once per interval.
    pub host_decision_at: Option<Instant>,
    /// The host's time when its server was last seen Present:
    /// the lower anchor for a takeover in the gap to the first
    /// Gone, in the host's own clock.
    pub last_present_ms: Option<i64>,
}

impl ServerWatch {
    /// Record a host's answer: answers always count once, however
    /// soon after the question they land. Throttling lives only
    /// in [`ServerWatch::start_host_ask`].
    pub fn record_answer(&mut self, answer: crate::hosts::ServerAnswer, now: Instant) {
        if answer.state == ServerState::Present {
            self.last_present_ms = answer.now_ms;
        }
        self.gone_confirmed = self.observe_forced(answer.state, now, answer.now_ms);
        self.last_answer = Some(answer);
        self.last_answer_at = Some(now);
    }
    /// Whether a worker-host question should start now: due by
    /// time, with none in flight. Starting stamps the check and
    /// sets the pending flag; the caller clears it when the
    /// background answer lands.
    pub fn start_host_ask(&mut self, now: Instant, every: Duration) -> bool {
        if self.host_pending
            || self
                .last_check
                .is_some_and(|last| now.duration_since(last) < every)
        {
            return false;
        }
        self.host_pending = true;
        self.last_check = Some(now);
        true
    }

    /// Record one check; `true` when the server is confirmed gone.
    /// Checks closer than `every` are ignored, and `now_ms` (the
    /// claim's clock) stamps the first Gone.
    pub fn observe(
        &mut self,
        state: ServerState,
        now: Instant,
        now_ms: i64,
        every: Duration,
    ) -> bool {
        if self
            .last_check
            .is_some_and(|last| now.duration_since(last) < every)
        {
            return false;
        }
        self.observe_forced(state, now, Some(now_ms))
    }

    /// Like [`ServerWatch::observe`], but always counts: a host
    /// answer that was asked for is never thrown away by the
    /// interval. With no `now_ms` there is no anchor, so a Gone
    /// does not stamp `gone_since_ms`.
    pub fn observe_forced(
        &mut self,
        state: ServerState,
        now: Instant,
        now_ms: Option<i64>,
    ) -> bool {
        self.last_check = Some(now);
        match state {
            ServerState::Present => {
                self.seen_present = true;
                self.gone_streak = 0;
                self.gone_since_ms = None;
                false
            }
            ServerState::Gone => {
                if !self.seen_present && !self.proven {
                    return false;
                }
                if self.gone_since_ms.is_none() {
                    self.gone_since_ms = now_ms;
                }
                self.gone_streak += 1;
                self.gone_streak >= GONE_POLLS
            }
            ServerState::Unknown => {
                self.gone_streak = 0;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    #[test]
    fn gone_before_any_present_is_the_start_not_a_crash() {
        let mut w = ServerWatch::default();
        let t = Instant::now();
        assert!(!w.observe(ServerState::Gone, t, 100, CHECK_EVERY));
        assert!(!w.observe(ServerState::Gone, at(20), 120, CHECK_EVERY));
        assert_eq!(w.gone_since_ms, None);
    }

    #[test]
    fn proven_generation_counts_gone_without_a_present_poll() {
        let mut w = ServerWatch {
            proven: true,
            ..ServerWatch::default()
        };
        let t = Instant::now();
        assert!(!w.observe(ServerState::Gone, t, 100, CHECK_EVERY));
        assert_eq!(w.gone_since_ms, Some(100));
        assert!(w.observe(ServerState::Gone, at(20), 120, CHECK_EVERY));
    }

    #[test]
    fn checks_closer_than_every_are_ignored() {
        let mut w = ServerWatch::default();
        let t = Instant::now();
        assert!(!w.observe(ServerState::Present, t, 100, CHECK_EVERY));
        assert!(!w.observe(ServerState::Gone, at(1), 101, CHECK_EVERY));
        assert!(!w.observe(ServerState::Gone, at(16), 116, CHECK_EVERY));
        assert!(w.observe(ServerState::Gone, at(32), 132, CHECK_EVERY));
    }

    #[test]
    fn a_host_is_asked_at_most_once_per_interval_and_never_twice_in_flight() {
        let mut w = ServerWatch::default();
        let t = Instant::now();
        assert!(w.start_host_ask(t, CHECK_EVERY));
        // In flight: a silent host does not get a second question.
        assert!(!w.start_host_ask(at(1), CHECK_EVERY));
        w.host_pending = false;
        // Too early: not due, so nothing is asked.
        assert!(!w.start_host_ask(at(1), CHECK_EVERY));
        assert!(w.start_host_ask(at(16), CHECK_EVERY));
    }

    #[test]
    fn a_host_answer_always_counts_once_even_right_after_the_question() {
        let mut w = ServerWatch::default();
        let t = Instant::now();
        assert!(w.start_host_ask(t, CHECK_EVERY));
        let answer = |state| crate::hosts::ServerAnswer {
            state,
            claimed: quark_harness::opencode::Claimed::NotLive,
            claim_ms: None,
            now_ms: Some(100),
        };
        // The answer lands immediately, inside the interval: it
        // still counts, unlike a fresh check would.
        w.record_answer(answer(ServerState::Present), at(1));
        w.record_answer(answer(ServerState::Gone), at(1));
        assert!(!w.gone_confirmed);
        w.record_answer(answer(ServerState::Gone), at(2));
        assert!(w.gone_confirmed);
        assert_eq!(w.gone_since_ms, Some(100));
        // No `now_ms`: no anchor is stamped.
        let mut w = ServerWatch::default();
        assert!(w.start_host_ask(t, CHECK_EVERY));
        w.record_answer(
            crate::hosts::ServerAnswer {
                state: ServerState::Gone,
                claimed: quark_harness::opencode::Claimed::NotLive,
                claim_ms: None,
                now_ms: None,
            },
            at(1),
        );
        assert_eq!(w.gone_since_ms, None);
    }

    #[test]
    fn unknown_never_counts_as_gone_and_breaks_the_streak() {
        let mut w = ServerWatch::default();
        let t = Instant::now();
        assert!(!w.observe(ServerState::Present, t, 100, CHECK_EVERY));
        assert!(!w.observe(ServerState::Unknown, at(16), 116, CHECK_EVERY));
        assert!(!w.observe(ServerState::Gone, at(32), 132, CHECK_EVERY));
        assert!(!w.observe(ServerState::Unknown, at(48), 148, CHECK_EVERY));
        assert!(!w.observe(ServerState::Gone, at(64), 164, CHECK_EVERY));
    }
}
