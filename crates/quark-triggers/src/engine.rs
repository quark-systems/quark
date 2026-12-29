//! The slice 7 engine: channels, triggers and the away policy over one
//! event log.
//!
//! [`Engine`] keeps its read models ([`Inboxes`], [`AwayState`],
//! [`RuleSet`]) folded from the log and evaluates each new event once,
//! after the last `trigger.cursor`: it routes occasions through
//! [`Effects`], fires rules (claim, act, outcome) and sends digests and the
//! return brief.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::worker::{WorkerEnvelope, WorkerMessage};
use quark_core::{
    CoreError, Event, EventId, EventLog, HostId, NewEvent, ProjectId, Result, Seq, TaskId,
};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::away::{AwayEvent, AwayPolicy, AwayState, Item, Occasion, Posture, Reach, Route};
use crate::channel::{self, ChannelEvent, Inbound, Inboxes};
use crate::commands::{Commands, Ran};
use crate::trigger::{
    self, event_matches, Action, Condition, Defined, Expect, Rule, RuleId, RuleSet, Status,
    TriggerEvent,
};

/// Who the engine records as the actor of its own changes.
pub const ENGINE: &str = "engine";

/// What the engine does in the world. quarkd implements it.
#[async_trait]
pub trait Effects: Send + Sync {
    /// Wake the coordinator of `project` for judgment: a rule's `wake`
    /// action. Occasions are not woken through here; the coordinator
    /// applies the away policy's `wake` column to them itself.
    async fn wake(&self, project: &ProjectId, task: Option<&TaskId>, note: &str) -> Result<()>;
    /// Tell the user now about `occasion`.
    async fn notify(
        &self,
        project: &ProjectId,
        task: Option<&TaskId>,
        occasion: Occasion,
        note: &str,
    ) -> Result<()>;
    /// Send the user a digest. `returning` marks the brief for a user who
    /// just came back, which also carries what was held.
    async fn digest(&self, project: &ProjectId, items: &[Item], returning: bool) -> Result<()>;
    /// Send a steering message to a task's worker.
    async fn steer(&self, project: &ProjectId, task: &TaskId, text: &str) -> Result<()>;
}

/// Effects that refuse every action, for tests that never act.
pub struct NoEffects;

#[async_trait]
impl Effects for NoEffects {
    async fn wake(&self, _: &ProjectId, _: Option<&TaskId>, _: &str) -> Result<()> {
        Err(CoreError::Unsupported("no effects".into()))
    }
    async fn notify(&self, _: &ProjectId, _: Option<&TaskId>, _: Occasion, _: &str) -> Result<()> {
        Err(CoreError::Unsupported("no effects".into()))
    }
    async fn digest(&self, _: &ProjectId, _: &[Item], _: bool) -> Result<()> {
        Err(CoreError::Unsupported("no effects".into()))
    }
    async fn steer(&self, _: &ProjectId, _: &TaskId, _: &str) -> Result<()> {
        Err(CoreError::Unsupported("no effects".into()))
    }
}

/// What one [`Engine::tick`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Events evaluated.
    pub evaluated: usize,
    /// Rules fired.
    pub fired: usize,
    /// Occasions routed to someone.
    pub routed: usize,
    /// Digests sent.
    pub digests: usize,
}

#[derive(Debug, Default)]
struct Poll {
    next: Option<OffsetDateTime>,
    streak: u32,
    errors: u32,
}

#[derive(Default)]
struct State {
    applied: Seq,
    /// Events up to here have been evaluated.
    evaluated: Seq,
    inboxes: Inboxes,
    away: AwayState,
    rules: RuleSet,
    polls: HashMap<(ProjectId, RuleId), Poll>,
}

impl State {
    fn apply(&mut self, e: &Event) {
        self.inboxes.apply(e);
        self.away.apply(e);
        self.rules.apply(e);
        self.applied = e.seq;
    }
}

/// Channels, triggers and the away policy for every Project in one log.
pub struct Engine {
    log: Arc<dyn EventLog>,
    host: HostId,
    effects: Arc<dyn Effects>,
    commands: Arc<dyn Commands>,
    state: Mutex<State>,
}

const BATCH: usize = 512;

impl Engine {
    /// Replay the log and recover: a fire claimed with no outcome (a crash
    /// mid-action) is closed as ambiguous, never re-run. On a log that has
    /// never been evaluated, evaluation starts at its head, so history does
    /// not fire rules.
    pub async fn open(
        log: Arc<dyn EventLog>,
        host: HostId,
        effects: Arc<dyn Effects>,
        commands: Arc<dyn Commands>,
    ) -> Result<Self> {
        let engine = Self {
            log,
            host,
            effects,
            commands,
            state: Mutex::new(State::default()),
        };
        let mut st = engine.state.lock().await;
        engine.refresh_locked(&mut st).await?;
        st.evaluated = if st.rules.cursor() == Seq::ZERO {
            st.applied
        } else {
            st.rules.cursor()
        };
        let open: Vec<_> = st.rules.open().cloned().collect();
        for (project, id, fire) in open {
            let ev = TriggerEvent::Outcome {
                id: id.clone(),
                fire: fire.clone(),
                status: Status::Ambiguous,
                detail: "the engine stopped while the action ran; it is not run again".into(),
            };
            engine
                .append_stable(
                    &project,
                    None,
                    &ev,
                    &["outcome", project.as_str(), id.as_str(), &fire],
                )
                .await?;
        }
        engine.refresh_locked(&mut st).await?;
        drop(st);
        Ok(engine)
    }

    // ----------------------------------------------------------- writes

    /// The one inbound API: record a message from any channel. Receiving
    /// the same (channel, id) again is a no-op.
    pub async fn receive(&self, project: &ProjectId, message: Inbound) -> Result<Seq> {
        if message.body.trim().is_empty() {
            return Err(CoreError::Invalid("an empty message".into()));
        }
        let task = message.task.clone();
        let ev = ChannelEvent::Received { message };
        let id = ev.event_id(project);
        let seq = self.append(project, task, &ev, ev.kind(), Some(id)).await?;
        self.refresh().await?;
        Ok(seq)
    }

    /// Mark a pending message handled.
    pub async fn ack(&self, project: &ProjectId, channel: &str, id: &str, by: &str) -> Result<()> {
        self.refresh().await?;
        {
            let st = self.state.lock().await;
            if !st.inboxes.is_pending(project, channel, id) {
                if st.inboxes.was_acked(project, channel, id) {
                    return Ok(());
                }
                return Err(CoreError::NotFound(format!("{channel} message {id}")));
            }
        }
        let ev = ChannelEvent::Acked {
            channel: channel.into(),
            id: id.into(),
            by: by.into(),
        };
        let eid = ev.event_id(project);
        self.append(project, None, &ev, ev.kind(), Some(eid))
            .await?;
        self.refresh().await?;
        Ok(())
    }

    /// Set the user's posture for `project` (the engine project: everywhere
    /// without its own).
    pub async fn set_posture(
        &self,
        project: &ProjectId,
        posture: Posture,
        words: Option<String>,
        expected_return: Option<OffsetDateTime>,
        by: &str,
    ) -> Result<()> {
        let ev = AwayEvent::Posture {
            posture,
            words,
            expected_return,
            by: by.into(),
        };
        self.append(project, None, &ev, ev.kind(), None).await?;
        self.refresh().await
    }

    pub async fn set_policy(
        &self,
        project: &ProjectId,
        policy: AwayPolicy,
        by: &str,
    ) -> Result<()> {
        policy.validate()?;
        let ev = AwayEvent::Policy {
            policy,
            by: by.into(),
        };
        self.append(project, None, &ev, ev.kind(), None).await?;
        self.refresh().await
    }

    /// Add or replace a rule.
    pub async fn define(&self, project: &ProjectId, rule: Rule, by: &str) -> Result<()> {
        rule.validate()?;
        let ev = TriggerEvent::Defined {
            rule,
            by: by.into(),
        };
        self.append(project, None, &ev, ev.kind(), None).await?;
        self.refresh().await
    }

    pub async fn remove(&self, project: &ProjectId, id: &RuleId, by: &str) -> Result<()> {
        self.refresh().await?;
        if self.state.lock().await.rules.rule(project, id).is_none() {
            return Err(CoreError::NotFound(format!("rule {id}")));
        }
        let ev = TriggerEvent::Removed {
            id: id.clone(),
            by: by.into(),
        };
        self.append(project, None, &ev, ev.kind(), None).await?;
        self.refresh().await
    }

    // ------------------------------------------------------------ reads

    /// Whether a message from (channel, id) was ever received, pending or
    /// handled.
    pub async fn knows(&self, project: &ProjectId, channel: &str, id: &str) -> bool {
        let st = self.state.lock().await;
        st.inboxes.is_pending(project, channel, id) || st.inboxes.was_acked(project, channel, id)
    }

    /// When the last inbox note under each heading (a first line that ends
    /// with `:`) arrived in `project`, handled or not.
    pub async fn headed(
        &self,
        project: &ProjectId,
    ) -> std::collections::BTreeMap<String, OffsetDateTime> {
        self.state.lock().await.inboxes.headed(project)
    }

    pub async fn inbox(&self, project: &ProjectId) -> Vec<Inbound> {
        self.state.lock().await.inboxes.pending(project)
    }

    pub async fn rules(&self, project: &ProjectId) -> Vec<Defined> {
        self.state
            .lock()
            .await
            .rules
            .rules(project)
            .into_iter()
            .cloned()
            .collect()
    }

    /// How many times rule `id` has fired, or would have in shadow mode.
    pub async fn fires(&self, project: &ProjectId, id: &RuleId) -> usize {
        self.state.lock().await.rules.fire_count(project, id)
    }

    pub async fn posture(&self, project: &ProjectId) -> Posture {
        self.state.lock().await.away.posture(project)
    }

    pub async fn policy(&self, project: &ProjectId) -> AwayPolicy {
        self.state.lock().await.away.policy(project)
    }

    pub async fn route(&self, project: &ProjectId, occasion: Occasion) -> Route {
        self.state.lock().await.away.route(project, occasion)
    }

    pub async fn digest(&self, project: &ProjectId) -> Vec<Item> {
        self.state.lock().await.away.digest(project).to_vec()
    }

    pub async fn held(&self, project: &ProjectId) -> Vec<Item> {
        self.state.lock().await.away.held(project).to_vec()
    }

    /// Earliest scheduled trigger time across all live rules, if any.
    pub async fn next_due(&self, now: OffsetDateTime) -> Option<OffsetDateTime> {
        let st = self.state.lock().await;
        let mut earliest: Option<OffsetDateTime> = None;
        for (project, d) in st.rules.live() {
            if !d.rule.enabled {
                continue;
            }
            let due = match &d.rule.when {
                Condition::Every { secs } if *secs > 0 => {
                    // TODO: consider ignoring Every rules shorter than 1 hour once sleep/wake policy is finalized so frequent rules cannot prevent sleep.
                    i64::try_from(*secs).ok().and_then(|period| {
                        let next_ts =
                            (now.unix_timestamp().div_euclid(period) + 1).checked_mul(period)?;
                        OffsetDateTime::from_unix_timestamp(next_ts).ok()
                    })
                }
                Condition::Every { .. } => None,
                Condition::At { at } => {
                    if !st.rules.has_fired(&project, &d.rule.id, &d.fire_id("at")) {
                        Some(*at)
                    } else {
                        None
                    }
                }
                // Event and Command rules react to log events or poll externally; they have no scheduled due time.
                Condition::Event { .. } | Condition::Command { .. } => None,
            };
            if let Some(due) = due {
                earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
            }
        }
        earliest
    }

    // ------------------------------------------------------- the passes

    /// Fold new events into the read models without evaluating them.
    pub async fn refresh(&self) -> Result<()> {
        let mut st = self.state.lock().await;
        self.refresh_locked(&mut st).await
    }

    async fn refresh_locked(&self, st: &mut State) -> Result<()> {
        loop {
            let events = self.log.read(st.applied, BATCH).await?;
            if events.is_empty() {
                return Ok(());
            }
            for e in &events {
                st.apply(e);
            }
        }
    }

    /// Evaluate every new event once, then clocks and polled commands,
    /// then digests. Call it on a timer.
    pub async fn tick(&self, now: OffsetDateTime) -> Result<TickReport> {
        let mut st = self.state.lock().await;
        self.refresh_locked(&mut st).await?;
        let mut report = TickReport::default();
        let mut bookkeeping_only = true;
        let mut through = st.evaluated;
        while through < st.applied {
            let events = self.log.read(through, BATCH).await?;
            if events.is_empty() {
                break;
            }
            for e in &events {
                if e.seq > st.applied {
                    break;
                }
                through = e.seq;
                if is_bookkeeping(e) {
                    continue;
                }
                bookkeeping_only = false;
                report.evaluated += 1;
                self.evaluate(&mut st, e, &mut report).await?;
            }
        }
        self.clocks(&mut st, now, &mut report).await?;
        self.digests(&mut st, now, &mut report).await?;
        if !bookkeeping_only {
            let ev = TriggerEvent::Cursor { through };
            self.append(&ProjectId::engine(), None, &ev, ev.kind(), None)
                .await?;
        }
        st.evaluated = through;
        self.refresh_locked(&mut st).await?;
        Ok(report)
    }

    async fn evaluate(&self, st: &mut State, e: &Event, report: &mut TickReport) -> Result<()> {
        // Event rules, as defined when the event was appended.
        let matching: Vec<(ProjectId, Defined)> = st
            .rules
            .live()
            .into_iter()
            .filter(|(p, d)| *p == e.project && d.since < e.seq && event_matches(&d.rule.when, e))
            .collect();
        for (project, d) in matching {
            let fire = d.fire_id(&format!("e{}", e.seq.0));
            if st.rules.has_fired(&project, &d.rule.id, &fire) {
                continue;
            }
            self.fire(st, &project, &d, fire, Some(e.seq), None, report)
                .await?;
        }

        let Some((occasion, summary)) = occasion(e) else {
            return Ok(());
        };
        let route = st.away.route(&e.project, occasion);
        self.dispatch(e, occasion, route, &summary, report).await?;
        Ok(())
    }

    async fn dispatch(
        &self,
        e: &Event,
        occasion: Occasion,
        route: Route,
        summary: &str,
        report: &mut TickReport,
    ) -> Result<()> {
        // `route.wake` is not acted on here: the coordinator (slice 6) reads
        // the same policy from the same log and wakes itself for this
        // event, so waking it here too would wake it twice.
        if route.user == Reach::Notify {
            if let Err(err) = self
                .effects
                .notify(&e.project, e.task.as_ref(), occasion, summary)
                .await
            {
                tracing::warn!(project = %e.project, error = %err, "could not notify the user");
            }
        }
        if route.wake || route.user != Reach::Silent {
            report.routed += 1;
        }
        if matches!(route.user, Reach::Digest | Reach::Hold | Reach::Notify) {
            let ev = AwayEvent::Routed {
                source: e.seq,
                occasion,
                route,
                summary: summary.to_string(),
            };
            self.append(
                &e.project,
                e.task.clone(),
                &ev,
                ev.kind(),
                Some(crate::stable_id(&["routed", &e.id.to_string()])),
            )
            .await?;
        }
        Ok(())
    }

    /// Claim, act, record.
    #[allow(clippy::too_many_arguments)]
    async fn fire(
        &self,
        st: &mut State,
        project: &ProjectId,
        d: &Defined,
        fire: String,
        cause: Option<Seq>,
        failure: Option<(Status, String)>,
        report: &mut TickReport,
    ) -> Result<()> {
        let id = d.rule.id.clone();
        let key_id = id.0.clone();
        let key = ["fire", project.as_str(), key_id.as_str(), &fire];
        report.fired += 1;
        let claim = TriggerEvent::Fired {
            id: id.clone(),
            fire: fire.clone(),
            cause,
        };
        self.append_stable(project, None, &claim, &key).await?;
        self.refresh_locked(st).await?;
        let (status, detail) = match failure {
            Some(f) => f,
            None => self.act(project, &d.rule, &fire).await,
        };
        let outcome = TriggerEvent::Outcome {
            id: id.clone(),
            fire: fire.clone(),
            status,
            detail,
        };
        self.append_stable(
            project,
            None,
            &outcome,
            &["outcome", project.as_str(), id.as_str(), &fire],
        )
        .await?;
        self.refresh_locked(st).await
    }

    async fn act(&self, project: &ProjectId, rule: &Rule, fire: &str) -> (Status, String) {
        let done = |r: Result<()>, ok: &str| match r {
            Ok(()) => (Status::Ok, ok.to_string()),
            Err(e) => (Status::ActionFailed, e.to_string()),
        };
        match &rule.then {
            Action::Wake { note } => done(
                self.effects.wake(project, None, note).await,
                "woke the coordinator",
            ),
            Action::Steer { task, text } => done(
                self.effects.steer(project, task, text).await,
                "sent the message",
            ),
            Action::Inbox { body } => {
                let message = Inbound {
                    id: format!("trigger-{}-{fire}", rule.id),
                    channel: channel::INBOX.into(),
                    from: format!("trigger:{}", rule.id),
                    body: body.clone(),
                    at: OffsetDateTime::now_utc(),
                    task: None,
                };
                let ev = ChannelEvent::Received { message };
                let eid = ev.event_id(project);
                done(
                    self.append(project, None, &ev, ev.kind(), Some(eid))
                        .await
                        .map(|_| ()),
                    "left a note in the inbox",
                )
            }
            Action::Command { argv, timeout_secs } => {
                let ran = self
                    .commands
                    .run(argv, Duration::from_secs(*timeout_secs))
                    .await;
                let detail = describe(&ran);
                if ran.code == Some(0) {
                    (Status::Ok, detail)
                } else {
                    (Status::ActionFailed, detail)
                }
            }
        }
    }

    /// Clock and polled-command conditions.
    async fn clocks(
        &self,
        st: &mut State,
        now: OffsetDateTime,
        report: &mut TickReport,
    ) -> Result<()> {
        let live = st.rules.live();
        st.polls
            .retain(|k, _| live.iter().any(|(p, d)| (p, &d.rule.id) == (&k.0, &k.1)));
        for (project, d) in live {
            match &d.rule.when {
                Condition::Event { .. } => {}
                Condition::Every { secs } => {
                    let slot = now.unix_timestamp().div_euclid(*secs as i64);
                    let defined_slot = d.at.unix_timestamp().div_euclid(*secs as i64);
                    if slot <= defined_slot {
                        continue;
                    }
                    let fire = d.fire_id(&format!("t{slot}"));
                    if !st.rules.has_fired(&project, &d.rule.id, &fire) {
                        self.fire(st, &project, &d, fire, None, None, report)
                            .await?;
                    }
                }
                Condition::At { at } => {
                    let fire = d.fire_id("at");
                    if now >= *at && !st.rules.has_fired(&project, &d.rule.id, &fire) {
                        self.fire(st, &project, &d, fire, None, None, report)
                            .await?;
                    }
                }
                Condition::Command {
                    argv,
                    interval_secs,
                    stable,
                    timeout_secs,
                    expect,
                    error_budget,
                    until,
                } => {
                    let key = (project.clone(), d.rule.id.clone());
                    if until.is_some_and(|u| now >= u) {
                        let why = format!(
                            "the condition never held for {stable} polls in a row before {}",
                            until
                                .and_then(|u| u
                                    .format(&time::format_description::well_known::Rfc3339)
                                    .ok())
                                .unwrap_or_default()
                        );
                        st.polls.remove(&key);
                        let fire = d.fire_id("deadline");
                        self.fire(
                            st,
                            &project,
                            &d,
                            fire,
                            None,
                            Some((Status::NeverTrue, why)),
                            report,
                        )
                        .await?;
                        continue;
                    }
                    let poll = st.polls.entry(key.clone()).or_default();
                    if poll.next.is_some_and(|n| now < n) {
                        continue;
                    }
                    poll.next = Some(now + time::Duration::seconds(*interval_secs as i64));
                    let ran = self
                        .commands
                        .run(argv, Duration::from_secs(*timeout_secs))
                        .await;
                    let poll = st.polls.get_mut(&key).expect("just inserted");
                    match (ran.code, ran.timed_out) {
                        (Some(0), false) if expect_holds(expect.as_ref(), &ran.stdout) => {
                            poll.streak += 1;
                            poll.errors = 0;
                        }
                        (Some(0) | Some(1), false) => {
                            poll.streak = 0;
                            poll.errors = 0;
                        }
                        _ => {
                            poll.streak = 0;
                            poll.errors += 1;
                        }
                    }
                    if poll.errors >= *error_budget {
                        let why = format!(
                            "the condition failed {} times in a row: {}",
                            poll.errors,
                            describe(&ran)
                        );
                        st.polls.remove(&key);
                        let fire = d.fire_id("error");
                        self.fire(
                            st,
                            &project,
                            &d,
                            fire,
                            None,
                            Some((Status::ConditionError, why)),
                            report,
                        )
                        .await?;
                    } else if poll.streak >= *stable {
                        st.polls.remove(&key);
                        let fire = d.fire_id("held");
                        self.fire(st, &project, &d, fire, None, None, report)
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Send what is due: the return brief for a user who came back, and
    /// digests on their cadence.
    async fn digests(
        &self,
        st: &mut State,
        now: OffsetDateTime,
        report: &mut TickReport,
    ) -> Result<()> {
        let projects: Vec<ProjectId> = st.away.projects().cloned().collect();
        for project in projects {
            let returning =
                st.away.posture(&project) == Posture::Present && !st.away.held(&project).is_empty();
            if !returning && !st.away.digest_due(&project, now) {
                continue;
            }
            let mut items: Vec<Item> = st.away.digest(&project).to_vec();
            if returning {
                items.extend(st.away.held(&project).iter().cloned());
            }
            items.sort_by_key(|i| i.seq);
            let Some(last) = items.last().map(|i| i.seq) else {
                continue;
            };
            self.effects.digest(&project, &items, returning).await?;
            let ev = AwayEvent::DigestSent {
                through: last,
                items: items.len(),
                returning,
            };
            self.append(&project, None, &ev, ev.kind(), None).await?;
            report.digests += 1;
        }
        self.refresh_locked(st).await
    }

    // ---------------------------------------------------------- helpers

    async fn append<T: Serialize>(
        &self,
        project: &ProjectId,
        task: Option<TaskId>,
        value: &T,
        kind: quark_core::EventKind,
        id: Option<EventId>,
    ) -> Result<Seq> {
        let mut ev = NewEvent::typed(self.host.clone(), project.clone(), task, kind, value)?;
        if let Some(id) = id {
            ev.id = id;
        }
        self.log.append(ev).await
    }

    async fn append_stable(
        &self,
        project: &ProjectId,
        task: Option<TaskId>,
        ev: &TriggerEvent,
        key: &[&str],
    ) -> Result<Seq> {
        self.append(project, task, ev, ev.kind(), Some(crate::stable_id(key)))
            .await
    }
}

/// The engine's own position records, which never trigger anything.
fn is_bookkeeping(e: &Event) -> bool {
    matches!(e.kind.as_str(), "trigger.cursor" | "away.shadowed")
}

fn expect_holds(expect: Option<&Expect>, stdout: &str) -> bool {
    match expect {
        None => true,
        Some(Expect::Equals(v)) => stdout.trim() == v,
        Some(Expect::Differs(v)) => stdout.trim() != v,
    }
}

fn describe(ran: &Ran) -> String {
    let code = match (ran.code, ran.timed_out) {
        (_, true) => "timed out".to_string(),
        (Some(c), _) => format!("exit {c}"),
        (None, _) => "did not run".to_string(),
    };
    let tail = if ran.stderr.trim().is_empty() {
        ran.stdout.trim()
    } else {
        ran.stderr.trim()
    };
    let tail: String = tail
        .chars()
        .rev()
        .take(300)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        code
    } else {
        format!("{code}: {tail}")
    }
}

/// The occasion an event stands for, with a one-line summary.
pub fn occasion(e: &Event) -> Option<(Occasion, String)> {
    // The review loop reads a review task's result; nobody else waits on it.
    if e.task.as_ref().is_some_and(|t| t.is_review()) {
        return None;
    }
    let task = e
        .task
        .as_ref()
        .map(|t| format!("{t}: "))
        .unwrap_or_default();
    match e.kind.as_str() {
        kinds::WORKER => {
            let env = e.decode::<WorkerEnvelope>().ok()?;
            match env.message {
                WorkerMessage::Report { state, note, .. } => {
                    let occ = match state.as_str() {
                        "blocked" => Occasion::Blocked,
                        "failed" => Occasion::Failed,
                        "paused" => Occasion::Paused,
                        _ => Occasion::Progress,
                    };
                    Some((occ, format!("{task}{state} {note}")))
                }
                WorkerMessage::Ask { question, .. } => {
                    Some((Occasion::Decision, format!("{task}asks: {question}")))
                }
                ref m @ WorkerMessage::Done { ref summary, .. } => Some((
                    Occasion::Done,
                    match m.pull_requests() {
                        prs if prs.is_empty() => format!("{task}done: {summary}"),
                        prs => format!("{task}done: {summary} ({})", prs.join(", ")),
                    },
                )),
                WorkerMessage::Learned { .. }
                | WorkerMessage::PullRequest { .. }
                | WorkerMessage::Artifact { .. }
                | WorkerMessage::Review { .. }
                | WorkerMessage::Signal { .. }
                | WorkerMessage::PermissionAsked { .. }
                | WorkerMessage::PermissionReplied { .. }
                | WorkerMessage::FormAsked { .. }
                | WorkerMessage::FormReplied { .. }
                | WorkerMessage::FormCancelled { .. }
                | WorkerMessage::FormReplyFailed { .. } => None,
            }
        }
        "supervisor.stale" => Some((Occasion::Stale, format!("{task}no activity for a while"))),
        k if k == format!("{}.received", channel::PREFIX) => {
            let ChannelEvent::Received { message } = e.decode::<ChannelEvent>().ok()? else {
                return None;
            };
            Some((
                Occasion::Inbound,
                format!(
                    "{} from {}: {}",
                    message.channel,
                    message.from,
                    message.summary(120)
                ),
            ))
        }
        k if k == format!("{}.outcome", trigger::PREFIX) => {
            let TriggerEvent::Outcome {
                id, status, detail, ..
            } = e.decode::<TriggerEvent>().ok()?
            else {
                return None;
            };
            let occ = if status == Status::Ok {
                Occasion::TriggerFired
            } else {
                Occasion::TriggerFailed
            };
            Some((occ, format!("rule {id}: {detail}")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    struct NoCommands;

    #[async_trait]
    impl Commands for NoCommands {
        async fn run(&self, _: &[String], _: Duration) -> Ran {
            Ran::default()
        }
    }

    fn ts(secs: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(secs).unwrap()
    }

    fn rule_event(seq: u64, project: &ProjectId, at: OffsetDateTime, ev: TriggerEvent) -> Event {
        let mut e = NewEvent::typed(HostId::from("h"), project.clone(), None, ev.kind(), &ev)
            .unwrap()
            .with_seq(Seq(seq));
        e.ts = at;
        e
    }

    #[tokio::test]
    async fn next_due_computes_earliest_scheduled_trigger() {
        let dir = tempfile::tempdir().unwrap();
        let log =
            Arc::new(quark_eventlog::SqliteEventLog::open(dir.path().join("events.db")).unwrap());
        let engine = Engine::open(
            log,
            HostId::from("h"),
            Arc::new(NoEffects),
            Arc::new(NoCommands),
        )
        .await
        .unwrap();

        let now = ts(1_000);
        assert_eq!(engine.next_due(now).await, None);

        let p1 = ProjectId::from("p1");
        let p2 = ProjectId::from("p2");

        // Event and Command rules have no scheduled due time.
        {
            let mut st = engine.state.lock().await;
            st.apply(&rule_event(
                1,
                &p1,
                ts(100),
                TriggerEvent::Defined {
                    rule: Rule::new(
                        "ev",
                        Condition::Event {
                            kind: "worker.*".into(),
                            task: None,
                            fields: BTreeMap::new(),
                        },
                        Action::Wake { note: "hi".into() },
                    ),
                    by: "u".into(),
                },
            ));
            st.apply(&rule_event(
                2,
                &p1,
                ts(100),
                TriggerEvent::Defined {
                    rule: Rule::new(
                        "cmd",
                        Condition::Command {
                            argv: vec!["true".into()],
                            interval_secs: 60,
                            stable: 1,
                            timeout_secs: 10,
                            expect: None,
                            error_budget: 3,
                            until: Some(ts(1_050)),
                        },
                        Action::Wake { note: "hi".into() },
                    ),
                    by: "u".into(),
                },
            ));
        }
        assert_eq!(engine.next_due(now).await, None);

        // Disabled Every rule is skipped.
        {
            let mut disabled = Rule::new(
                "every-disabled",
                Condition::Every { secs: 60 },
                Action::Wake { note: "no".into() },
            );
            disabled.enabled = false;
            let mut st = engine.state.lock().await;
            st.apply(&rule_event(
                3,
                &p1,
                ts(100),
                TriggerEvent::Defined {
                    rule: disabled,
                    by: "u".into(),
                },
            ));
        }
        assert_eq!(engine.next_due(now).await, None);

        // Every { secs: 300 } at now=1000 -> slot = 1000 / 300 = 3 -> next = 4 * 300 = 1200.
        {
            let mut st = engine.state.lock().await;
            st.apply(&rule_event(
                4,
                &p1,
                ts(100),
                TriggerEvent::Defined {
                    rule: Rule::new(
                        "every-300",
                        Condition::Every { secs: 300 },
                        Action::Wake {
                            note: "tick".into(),
                        },
                    ),
                    by: "u".into(),
                },
            ));
        }
        assert_eq!(engine.next_due(now).await, Some(ts(1_200)));

        // Unfired At rule earlier than 1200 wins.
        {
            let mut st = engine.state.lock().await;
            st.apply(&rule_event(
                5,
                &p2,
                ts(100),
                TriggerEvent::Defined {
                    rule: Rule::new(
                        "at-soon",
                        Condition::At { at: ts(1_100) },
                        Action::Wake {
                            note: "soon".into(),
                        },
                    ),
                    by: "u".into(),
                },
            ));
            // Also a later At rule that should not beat 1100.
            st.apply(&rule_event(
                6,
                &p2,
                ts(100),
                TriggerEvent::Defined {
                    rule: Rule::new(
                        "at-later",
                        Condition::At { at: ts(1_500) },
                        Action::Wake {
                            note: "later".into(),
                        },
                    ),
                    by: "u".into(),
                },
            ));
        }
        assert_eq!(engine.next_due(now).await, Some(ts(1_100)));

        // Once "at-soon" fires, it is excluded and "every-300" (1200) becomes earliest.
        {
            let mut st = engine.state.lock().await;
            let fire = st
                .rules
                .rule(&p2, &RuleId::new("at-soon"))
                .unwrap()
                .fire_id("at");
            st.apply(&rule_event(
                7,
                &p2,
                ts(1_100),
                TriggerEvent::Fired {
                    id: RuleId::new("at-soon"),
                    fire,
                    cause: None,
                },
            ));
        }
        assert_eq!(engine.next_due(now).await, Some(ts(1_200)));
    }
}
