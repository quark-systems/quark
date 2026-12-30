//! [`NativeGuard`]: the native [`MergeGuard`], with its red-main episodes kept
//! in the event log.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::verify::{Change, MainHealth, MergeGuard, Permit, Verdict};
use quark_core::{CoreError, EventLog, HostId, NewEvent, ProjectId, Result, Seq, TaskId};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::forge::{CommitDetail, Forge};
use crate::health::{
    checks_are_cacheable, classify, green_checks, ran_checks, skipped_checks, CheckOutcome,
    CheckRun, CommitStatus,
};
use crate::kinds;
use crate::rules::{
    dispatch_decision, merge_decision, observe, CheckFailure, Decision, DispatchFacts, Episode,
    Freshness, MainStatus, MergeFacts, Observation, Reason,
};

/// Which repository and branch a Project merges into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// `owner/repo` on GitHub.
    pub repo: String,
    /// The default branch, usually `main`.
    pub branch: String,
}

/// Payload of a [`kinds::RED_MAIN`] event: an episode's state after a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeChange {
    pub repo: String,
    pub branch: String,
    /// `None` once the episode closed.
    pub episode: Option<Episode>,
    /// `opened`, `updated`, `closed`, `decision`, `fix_main`.
    pub change: String,
}

/// Payload of a [`kinds::OVERRIDE`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    pub decision: String,
    /// The failures the answer covered, pinned to their commits. Absent
    /// in overrides recorded before the field existed: those are read as
    /// covering whatever the episode held when they were answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failures: Option<Vec<CheckFailure>>,
}

/// Payload of a [`kinds::DECISION`] event: one native guard answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardDecision {
    /// `merge` or `dispatch`.
    pub op: String,
    pub repo: String,
    pub branch: String,
    pub head: Option<String>,
    pub pull_request: Option<String>,
    pub main: MainStatus,
    pub decision: Decision,
}

/// The native merge and dispatch guard.
///
/// Episodes are appended to the event log as [`kinds::RED_MAIN`] events
/// before a decision that depends on them returns, and [`NativeGuard::restore`]
/// rebuilds them by replay, so a daemon restart keeps an open episode, its
/// decision and its fix-main task.
///
/// Filing the episode's decision for a person is the caller's job: watch for
/// an `opened` change, file it, and report the id with
/// [`NativeGuard::decision_filed`]; the answer comes back through
/// [`NativeGuard::answer`].
/// What an answered decision covered: the `(check, commit)` failures
/// it was asked about, pinned to their commits.
type Coverage = BTreeSet<(String, String)>;
/// Finished check runs per `(repo, sha)`, for history walks.
type ChecksCache =
    HashMap<(String, String), (Vec<CheckRun>, Vec<CommitStatus>, std::time::Instant)>;

pub struct NativeGuard {
    forge: Arc<dyn Forge>,
    log: Arc<dyn EventLog>,
    host: HostId,
    targets: Mutex<HashMap<ProjectId, Target>>,
    episodes: Mutex<HashMap<(String, String), Episode>>,
    /// Answered decision ids and the `(check, commit)` failures each
    /// answer covered.
    answered: Mutex<HashMap<String, Coverage>>,
    fix_main: Mutex<HashSet<TaskId>>,
    live: Mutex<HashSet<TaskId>>,
    /// Serializes read-advance-record so two callers never open one episode
    /// twice.
    turn: tokio::sync::Mutex<()>,
    /// The pause before a merge reads the forge again after a failed read.
    read_pause: Duration,
    /// Finished runs per `(repo, sha)`: a commit's checks never change
    /// once every run has finished, so history walks reuse them.
    checks_cache: Mutex<ChecksCache>,
    /// First parent, subject and date per `(repo, sha)`, read together.
    details: Mutex<HashMap<(String, String), CommitDetail>>,
    /// When each branch was last read afresh for an open question, so
    /// polling the question does not hammer the forge.
    last_refresh: Mutex<HashMap<(String, String), std::time::Instant>>,
    refresh_interval: Duration,
    cache_age: Duration,
}

/// How many times a merge reads main and its head's freshness from the forge
/// before it refuses for want of an answer. The gates have already run by
/// then, so one dropped request must not cost the merge.
const READ_ATTEMPTS: u32 = 3;
/// A forge that dropped a request usually answers a moment later.
const READ_PAUSE: Duration = Duration::from_secs(2);

/// How far back a repair walk goes along first parents from the tip.
/// A path-filtered check (the browser suite, main only, on `app/**`) may
/// skip many commits before it runs again, but a repair that old is
/// indistinguishable from the failure never having been seen again; 50
/// first-parent steps covers weeks of main on a busy repo while bounding
/// a walk to at most 50 cached-or-fresh check reads plus 50 parent reads.
pub const HISTORY_LIMIT: usize = 50;
/// How often an open red-main question re-reads main, at most.
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// Bound on the finished-checks cache; past it the cache clears, so a
/// long-lived daemon cannot grow it without limit.
const CHECKS_CACHE_MAX: usize = 256;
/// How long a question's background refresh may wait on the forge.
const REFRESH_READ_LIMIT: Duration = Duration::from_secs(3);
/// How long a cached list with no decisive run of the walked check
/// may be trusted: the check may be created later on that commit.
const CACHE_AGE: Duration = Duration::from_secs(5 * 60);

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

enum Walk {
    Repaired,
    StillFailing(String),
    Unknown,
}

/// `check`'s outcome on one commit, by the one judgment
/// [`crate::health::classify`] uses.
fn outcome_for(runs: &[CheckRun], statuses: &[CommitStatus], check: &str) -> Option<CheckOutcome> {
    crate::health::outcome_for_name(runs, statuses, check)
}

impl NativeGuard {
    pub fn new(forge: Arc<dyn Forge>, log: Arc<dyn EventLog>, host: HostId) -> Self {
        Self {
            forge,
            log,
            host,
            targets: Mutex::default(),
            episodes: Mutex::default(),
            answered: Mutex::default(),
            fix_main: Mutex::default(),
            live: Mutex::default(),
            turn: tokio::sync::Mutex::new(()),
            read_pause: READ_PAUSE,
            checks_cache: Mutex::default(),
            details: Mutex::default(),
            last_refresh: Mutex::default(),
            refresh_interval: REFRESH_INTERVAL,
            cache_age: CACHE_AGE,
        }
    }

    /// How long a cached check list with no decisive run of the
    /// walked check may be used before it is read again.
    pub fn cache_within(mut self, age: Duration) -> Self {
        self.cache_age = age;
        self
    }

    /// Re-read main at most every `interval` while a question is open.
    pub fn refresh_within(mut self, interval: Duration) -> Self {
        self.refresh_interval = interval;
        self
    }

    /// Pause `pause` before a merge reads the forge again after a failed
    /// read.
    pub fn read_pause(mut self, pause: Duration) -> Self {
        self.read_pause = pause;
        self
    }

    /// Rebuild episodes and answered decisions from the log.
    pub async fn restore(&self) -> Result<()> {
        let mut after = Seq::ZERO;
        loop {
            let batch = self.log.read(after, 500).await?;
            let Some(last) = batch.last() else { break };
            after = last.seq;
            for e in &batch {
                match e.kind.as_str() {
                    kinds::RED_MAIN => {
                        let c: EpisodeChange = e.decode()?;
                        // The Project's target, so its open episode is found
                        // again before its next merge.
                        self.targets
                            .lock()
                            .unwrap()
                            .entry(e.project.clone())
                            .or_insert_with(|| Target {
                                repo: c.repo.clone(),
                                branch: c.branch.clone(),
                            });
                        let mut eps = self.episodes.lock().unwrap();
                        match c.episode {
                            Some(mut ep) => {
                                ep.sync();
                                eps.insert((c.repo, c.branch), ep);
                            }
                            None => {
                                // The episode (and any override for it) is
                                // over: an override never outlives its
                                // failure, even across a restart.
                                let key = (c.repo.clone(), c.branch.clone());
                                if let Some(prev) = eps.remove(&key) {
                                    if let Some(d) = prev.decision {
                                        self.answered.lock().unwrap().remove(&d);
                                    }
                                }
                            }
                        }
                    }
                    kinds::OVERRIDE => {
                        let o: Override = e.decode()?;
                        let coverage = match o.failures {
                            Some(fs) => fs.iter().map(CheckFailure::key).collect(),
                            // An old override carries no failures: pin
                            // it to the episode that held this decision
                            // at this place in the log, synthesised
                            // from its checks and commit. No such
                            // episode covers nothing.
                            None => self
                                .episodes
                                .lock()
                                .unwrap()
                                .values()
                                .find(|e| e.decision.as_deref() == Some(o.decision.as_str()))
                                .map(|e| e.failure_keys())
                                .unwrap_or_default(),
                        };
                        self.answered.lock().unwrap().insert(o.decision, coverage);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub fn set_target(&self, project: ProjectId, target: Target) {
        self.targets.lock().unwrap().insert(project, target);
    }

    fn target(&self, project: &ProjectId) -> Result<Target> {
        self.targets
            .lock()
            .unwrap()
            .get(project)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("merge target for project {project}")))
    }

    /// The repo and branch `project`'s last merge went to, which its
    /// episode is about.
    pub fn current_target(&self, project: &ProjectId) -> Option<Target> {
        self.target(project).ok()
    }

    /// The open episode for `project`, if any.
    pub fn episode(&self, project: &ProjectId) -> Option<Episode> {
        let t = self.target(project).ok()?;
        self.episodes
            .lock()
            .unwrap()
            .get(&(t.repo, t.branch))
            .cloned()
    }

    /// The decision id filed for `ep`: `red-main-<first 12 of the
    /// commit>-<short hash of the sorted failure pairs>`. Check names
    /// never enter the id, and its length does not grow with the
    /// number of failures. Old ids keep working: answering looks the
    /// episode up by the id as filed.
    pub fn decision_id(ep: &Episode) -> String {
        let mut pairs: Vec<String> = ep
            .failures()
            .iter()
            .map(|f| format!("{}\0{}", f.check, f.commit))
            .collect();
        pairs.sort();
        // FNV-1a: stable across runs, enough to tell failure sets apart.
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in pairs.join("\n").bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!(
            "red-main-{}-{:08x}",
            &ep.commit[..ep.commit.len().min(12)],
            hash
        )
    }

    /// The open episode for `project`, re-reading main only when an
    /// unanswered question is open and the last read was at least
    /// `refresh_interval` ago. With no episode, or one whose decision
    /// was answered, nothing is read at all. The refresh never waits
    /// for a merge holding `turn`, and never waits for the forge past
    /// `REFRESH_READ_LIMIT`: either way the last state answers, and
    /// the attempt is throttled even when it fails or times out.
    pub async fn refresh_episode(&self, project: &ProjectId) -> Result<Option<Episode>> {
        let t = self.target(project)?;
        let key = (t.repo.clone(), t.branch.clone());
        let Some(ep) = self
            .episodes
            .lock()
            .unwrap()
            .get(&key)
            .filter(|e| e.decision.as_ref().is_some_and(|d| !self.is_answered(d)))
            .cloned()
        else {
            return Ok(self.episode(project));
        };
        if let Some(at) = self.last_refresh.lock().unwrap().get(&key) {
            if at.elapsed() < self.refresh_interval {
                return Ok(Some(ep));
            }
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Ok(Some(ep));
        };
        self.last_refresh
            .lock()
            .unwrap()
            .insert(key.clone(), std::time::Instant::now());
        match tokio::time::timeout(REFRESH_READ_LIMIT, self.observe_locked(project, &t)).await {
            Ok(Ok((o, _tip))) => Ok(o.episode),
            _ => Ok(Some(ep)),
        }
    }

    /// How the base branch `repo`/`branch` stands, from one read of its
    /// tip and checks: clear, red, red with a person overriding the
    /// episode, or unreadable. Advances the episode exactly as a merge
    /// decision does, but reads nothing about any head, so asking costs
    /// two forge reads and no fetch, gates or push. An unreadable base
    /// answers [`MainStatus::Unknown`], not clear.
    pub async fn base_standing(
        &self,
        project: &ProjectId,
        repo: &str,
        branch: &str,
    ) -> Result<MainStatus> {
        // The target is built locally, never recorded: asking about one
        // branch must not move the Project's merge target, which a
        // concurrent merge into another base branch (between its own
        // `set_target` and `decide`) and `episode`/`red_main_question`
        // rely on. `observe_locked` advances only the asked branch's
        // episode, under the guard's read turn.
        let t = Target {
            repo: repo.to_string(),
            branch: branch.to_string(),
        };
        let _turn = self.turn.lock().await;
        Ok(self.observe_locked(project, &t).await?.0.status)
    }

    /// Whether a person has answered `decision`.
    pub fn is_answered(&self, decision: &str) -> bool {
        self.answered.lock().unwrap().contains_key(decision)
    }

    /// Record the decision filed for the open episode.
    pub async fn decision_filed(&self, project: &ProjectId, decision: &str) -> Result<()> {
        let _turn = self.turn.lock().await;
        let t = self.target(project)?;
        let Some(mut ep) = self.episode(project) else {
            return Err(CoreError::Invalid(format!(
                "{} has no red-main episode",
                t.repo
            )));
        };
        ep.decision = Some(decision.to_string());
        self.save(project, &t, Some(ep), "decision").await
    }

    /// A person answered `decision`: the override covers exactly the
    /// failures the episode held for that decision, pinned to their
    /// commits. It ends when those failures are repaired, and a new
    /// failure asks again.
    pub async fn answer(&self, decision: &str) -> Result<()> {
        let Some(failures) = self
            .episodes
            .lock()
            .unwrap()
            .values()
            .find(|e| e.decision.as_deref() == Some(decision))
            .map(|e| e.failures())
        else {
            return Err(CoreError::Invalid("this question is closed".into()));
        };
        let coverage: Coverage = failures.iter().map(CheckFailure::key).collect();
        let event = NewEvent::typed(
            self.host.clone(),
            ProjectId::engine(),
            None,
            kinds::OVERRIDE,
            &Override {
                decision: decision.to_string(),
                failures: Some(failures),
            },
        )?;
        self.log.append(event).await?;
        self.answered
            .lock()
            .unwrap()
            .insert(decision.to_string(), coverage);
        Ok(())
    }

    /// Whether `decision`'s override covers every failure in `keys`.
    /// Coverage is always a real set: restore pins an old override
    /// without recorded failures to the episode that held its
    /// decision, so an unanswered decision covers nothing.
    fn covers(&self, decision: &str, keys: &BTreeSet<(String, String)>) -> bool {
        self.answered
            .lock()
            .unwrap()
            .get(decision)
            .is_some_and(|covered| keys.is_subset(covered))
    }

    /// Mark `task` as dispatched with the fix-main flag.
    pub fn declare_fix_main(&self, task: TaskId) {
        self.fix_main.lock().unwrap().insert(task);
    }

    /// `task` finished; a fix-main slot it held is free again.
    pub fn task_ended(&self, task: &TaskId) {
        self.live.lock().unwrap().remove(task);
        self.fix_main.lock().unwrap().remove(task);
    }

    async fn save(
        &self,
        project: &ProjectId,
        t: &Target,
        episode: Option<Episode>,
        change: &str,
    ) -> Result<()> {
        let payload = EpisodeChange {
            repo: t.repo.clone(),
            branch: t.branch.clone(),
            episode: episode.clone(),
            change: change.into(),
        };
        let event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            None,
            kinds::RED_MAIN,
            &payload,
        )?;
        self.log.append(event).await?;
        let key = (t.repo.clone(), t.branch.clone());
        let mut eps = self.episodes.lock().unwrap();
        match episode {
            Some(e) => {
                eps.insert(key, e);
            }
            None => {
                eps.remove(&key);
            }
        }
        Ok(())
    }

    /// Read main and advance its episode: the observation, and main's tip
    /// or why the forge read failed. Call with `turn` held.
    ///
    /// A readable tip is reconciled per failing check against the tip's
    /// first-parent history ([`Self::reconcile`]): a check counts as
    /// repaired only when the newest decisive run of it, walking back
    /// from the tip to where it failed, passed. An unreadable tip keeps
    /// the episode as it stood.
    async fn observe_locked(
        &self,
        project: &ProjectId,
        t: &Target,
    ) -> Result<(Observation, std::result::Result<String, CoreError>)> {
        let read = async {
            let tip = self.forge.branch_tip(&t.repo, &t.branch).await?;
            let checks = self.forge.checks(&t.repo, &tip).await?;
            Ok::<_, CoreError>((tip, checks))
        }
        .await;
        let prev = self
            .episodes
            .lock()
            .unwrap()
            .get(&(t.repo.clone(), t.branch.clone()))
            .cloned();
        let o = match &read {
            Ok((tip, (runs, statuses))) => {
                let health = classify(tip, runs, statuses);
                self.reconcile(prev.clone(), &health, runs, statuses, t)
                    .await
            }
            Err(_) => {
                let answered = self.answered.lock().unwrap().clone();
                observe(prev.clone(), None, &now(), |d| answered.contains_key(d))
            }
        };
        if o.closed {
            if let Some(prev) = &prev {
                if let Some(d) = &prev.decision {
                    self.answered.lock().unwrap().remove(d);
                }
            }
        }
        if o.episode != prev {
            let change = if o.opened {
                "opened"
            } else if o.closed {
                "closed"
            } else {
                "updated"
            };
            self.save(project, t, o.episode.clone(), change).await?;
        }
        Ok((o, read.map(|(tip, _)| tip)))
    }

    /// Advance `prev` by a readable `health` read of `tip`, walking
    /// first-parent history for each recorded failure.
    async fn reconcile(
        &self,
        prev: Option<Episode>,
        health: &crate::health::HealthRead,
        runs: &[CheckRun],
        statuses: &[CommitStatus],
        t: &Target,
    ) -> Observation {
        use crate::health::HealthState;
        let Some(prev) = prev else {
            if health.state == HealthState::Red {
                let mut failures = Vec::new();
                for check in &health.red {
                    failures.push(self.failure_at(&t.repo, check, &health.tip, None).await);
                }
                let mut ep = Episode {
                    since: now(),
                    commit: health.tip.clone(),
                    checks: health.red.clone(),
                    failures,
                    tip: Some(health.tip.clone()),
                    unverified: Vec::new(),
                    decision: None,
                    fix_task: None,
                };
                ep.sync();
                return Observation {
                    status: MainStatus::Red,
                    episode: Some(ep),
                    opened: true,
                    closed: false,
                };
            }
            return Observation {
                status: MainStatus::Clear,
                episode: None,
                opened: false,
                closed: false,
            };
        };
        let mut prev = prev;
        prev.sync();
        let prev_failures = prev.failures();
        let mut kept: Vec<CheckFailure> = Vec::new();
        let mut unverified: Vec<String> = Vec::new();
        // Every recorded failure walks from the tip, including one
        // failing on the tip itself: the walk tells a failure that
        // never passed from one that failed again after a pass.
        for f in &prev_failures {
            match self.walk(&t.repo, &health.tip, runs, statuses, f).await {
                Walk::Repaired => {}
                Walk::StillFailing(c) => {
                    kept.push(self.failure_at(&t.repo, &f.check, &c, Some(f)).await);
                }
                Walk::Unknown => {
                    unverified.push(f.check.clone());
                    kept.push(f.clone());
                }
            }
        }
        if health.state == HealthState::Red {
            // A check red on the tip just read is never dropped by
            // the walk: add it by comparing with the failures kept,
            // not with the previous ones.
            for check in &health.red {
                if !kept.iter().any(|f| &f.check == check) {
                    kept.push(self.failure_at(&t.repo, check, &health.tip, None).await);
                }
            }
        }
        if kept.is_empty() {
            return Observation {
                status: MainStatus::Clear,
                episode: None,
                opened: false,
                closed: true,
            };
        }
        kept.sort_by(|a, b| a.check.cmp(&b.check));
        let mut ep = prev.clone();
        ep.failures = kept;
        ep.tip = Some(health.tip.clone());
        ep.unverified = unverified;
        ep.sync();
        // Keep a decision while every current failure is one it
        // covers (answered) or one it was filed for (unanswered, so a
        // set that only got smaller keeps its question). A failure
        // outside that set asks again.
        if let Some(d) = &ep.decision {
            let keep = if self.is_answered(d) {
                self.covers(d, &ep.failure_keys())
            } else {
                ep.failure_keys().is_subset(&prev.failure_keys())
            };
            if !keep {
                // File the new set's decision in this same event, so a
                // base-only read (no merge attempt) still asks. The
                // new id cannot be answered: decision ids hash the
                // sorted failure pairs, so an id is answered only for
                // exactly the set it was filed for, and restore
                // replays the same deterministic ids.
                ep.decision = Some(Self::decision_id(&ep));
            }
        }
        let status = match &ep.decision {
            Some(d) if self.covers(d, &ep.failure_keys()) => MainStatus::Overridden,
            _ => MainStatus::Red,
        };
        Observation {
            status,
            episode: Some(ep),
            opened: false,
            closed: false,
        }
    }

    /// A failure of `check` at `commit`, with title and date when the
    /// forge answers; `reuse` supplies them when the commit is unchanged.
    async fn failure_at(
        &self,
        repo: &str,
        check: &str,
        commit: &str,
        reuse: Option<&CheckFailure>,
    ) -> CheckFailure {
        if let Some(r) = reuse.filter(|r| r.commit == commit) {
            return r.clone();
        }
        let mut f = CheckFailure::new(check.to_string(), commit.to_string());
        if let Ok(d) = self.commit_detail(repo, commit).await {
            if !d.subject.is_empty() {
                f.title = Some(d.subject);
            }
            f.at = d.date;
        }
        f
    }

    /// One commit's parent, subject and date, read together and cached.
    async fn commit_detail(&self, repo: &str, sha: &str) -> Result<CommitDetail> {
        let key = (repo.to_string(), sha.to_string());
        if let Some(d) = self.details.lock().unwrap().get(&key).cloned() {
            return Ok(d);
        }
        let d = self.forge.commit_detail(repo, sha).await?;
        self.details.lock().unwrap().insert(key, d.clone());
        Ok(d)
    }

    async fn first_parent(&self, repo: &str, sha: &str) -> Result<Option<String>> {
        Ok(self.commit_detail(repo, sha).await?.parent)
    }

    async fn checks_cached(
        &self,
        repo: &str,
        sha: &str,
        check: &str,
    ) -> Result<(Vec<CheckRun>, Vec<CommitStatus>)> {
        let key = (repo.to_string(), sha.to_string());
        if let Some((runs, statuses, read_at)) =
            self.checks_cache.lock().unwrap().get(&key).cloned()
        {
            // A pass of the walked check stays as it is. Without a
            // decisive run the check may be created later on this
            // commit, so the entry is trusted only for `cache_age`.
            if outcome_for(&runs, &statuses, check) == Some(CheckOutcome::Passed)
                || read_at.elapsed() < self.cache_age
            {
                return Ok((runs, statuses));
            }
        }
        let c = self.forge.checks(repo, sha).await?;
        // Remember only a non-empty, finished, all-passing set: a
        // failed or cancelled run can be re-run on the same commit,
        // and an empty list may predate the checks being created.
        if checks_are_cacheable(&c.0, &c.1) {
            let mut cache = self.checks_cache.lock().unwrap();
            if cache.len() >= CHECKS_CACHE_MAX {
                cache.clear();
            }
            cache.insert(key, (c.0.clone(), c.1.clone(), std::time::Instant::now()));
        }
        Ok(c)
    }

    /// Walk first parents from `tip` back to (and including) the
    /// recorded failing commit. A pass anywhere newer than it repairs
    /// it. Failures with no pass between them and the recorded commit
    /// are the same failure, pinned where it was; a failure after a
    /// pass is a new one, pinned to the first failing commit after
    /// that pass. Anything unreadable, or the history limit, is
    /// `Unknown`: the recorded failure stands, unverified.
    async fn walk(
        &self,
        repo: &str,
        tip: &str,
        tip_runs: &[CheckRun],
        tip_statuses: &[CommitStatus],
        failure: &CheckFailure,
    ) -> Walk {
        let mut current = tip.to_string();
        let mut seen: HashSet<String> = HashSet::new();
        let mut failures_after_pass: Vec<String> = Vec::new();
        for _ in 0..HISTORY_LIMIT {
            if !seen.insert(current.clone()) {
                return Walk::Unknown;
            }
            let (runs, statuses) = if current == tip {
                (tip_runs.to_vec(), tip_statuses.to_vec())
            } else {
                match self.checks_cached(repo, &current, &failure.check).await {
                    Ok(c) => c,
                    Err(_) => return Walk::Unknown,
                }
            };
            match outcome_for(&runs, &statuses, &failure.check) {
                Some(CheckOutcome::Passed) => {
                    return if failures_after_pass.is_empty() {
                        Walk::Repaired
                    } else {
                        // Oldest failing commit after this pass.
                        Walk::StillFailing(failures_after_pass.last().unwrap().clone())
                    };
                }
                Some(CheckOutcome::Failed) => failures_after_pass.push(current.clone()),
                _ => {}
            }
            if current == failure.commit {
                return if failures_after_pass.is_empty() {
                    Walk::Unknown
                } else {
                    Walk::StillFailing(failure.commit.clone())
                };
            }
            match self.first_parent(repo, &current).await {
                Ok(Some(parent)) => current = parent,
                _ => return Walk::Unknown,
            }
        }
        Walk::Unknown
    }

    /// Whether `change` may merge, with the rule that decided. The trait's
    /// [`MergeGuard::may_merge`] is this as a [`Permit`].
    ///
    /// The forge is read up to `READ_ATTEMPTS` times: main's tip and
    /// checks, then whether the head contains that tip. A read that still
    /// fails refuses the merge as [`Reason::HeadUnreadable`], and the message
    /// says which read failed and how.
    pub async fn decide(&self, change: &Change, verdict: &Verdict) -> Result<Decision> {
        self.decide_inner(change, verdict, verdict, None).await
    }

    /// A `same_files` merge whose head is behind `expected_tip` but touches
    /// no file the base changed since the merge base. The freshness rule
    /// is replaced by that comparison, and `gates` is the verdict for the
    /// head brought up to date with `expected_tip` (run in scratch, not
    /// pushed), which is not `change.head`: the two are never passed off
    /// as one another. The guard still re-reads main and refuses when its
    /// tip is no longer the one compared. A behind head may merge only
    /// while main is clear or a person overrode the guardrail: passing a
    /// failing check on a head that does not contain main's newest commit
    /// proves nothing about the merged result.
    pub async fn decide_disjoint(
        &self,
        change: &Change,
        gates: &Verdict,
        expected_tip: &str,
    ) -> Result<Decision> {
        self.decide_inner(change, gates, gates, Some(expected_tip))
            .await
    }

    async fn decide_inner(
        &self,
        change: &Change,
        verdict: &Verdict,
        gates: &Verdict,
        disjoint_tip: Option<&str>,
    ) -> Result<Decision> {
        if disjoint_tip.is_none() && verdict.head != change.head {
            return Ok(Decision {
                allow: false,
                reason: Reason::GatesNotPassed,
                message: format!(
                    "the verdict is for {}, not {}; rebase and re-verify",
                    verdict.head, change.head
                ),
            });
        }
        if disjoint_tip.is_some() && gates.head == change.head {
            // A disjoint decision needs a verdict for a different commit:
            // the head brought up to date with the tip.
            return Ok(Decision {
                allow: false,
                reason: Reason::GatesNotPassed,
                message: format!(
                    "the gates ran on {}, the head as it is, not on the head brought up to date with the tip",
                    gates.head
                ),
            });
        }
        if !gates.passed() {
            return Ok(Decision {
                allow: false,
                reason: Reason::GatesNotPassed,
                message: gates
                    .conflict
                    .as_ref()
                    .map(|c| format!("rebase conflict: {c}"))
                    .unwrap_or_else(|| "the gates did not pass".into()),
            });
        }
        let t = self.target(&change.project)?;
        let head = &change.head[..change.head.len().min(12)];
        let mut attempt = 1;
        let (o, behind, observed_tip) = loop {
            // Held for one read, not across the pause.
            let turn = self.turn.lock().await;
            let (o, tip) = self.observe_locked(&change.project, &t).await?;
            let observed_tip = tip.clone();
            let behind = match tip {
                Ok(tip) => self
                    .forge
                    .behind_by(&t.repo, &tip, &change.head)
                    .await
                    .map_err(|e| {
                        format!(
                            "could not read whether {head} contains {}'s tip: {e}",
                            t.branch
                        )
                    }),
                Err(e) => Err(format!(
                    "could not read {}'s tip and checks on {}, so not whether {head} contains \
                     that tip: {e}",
                    t.branch, t.repo
                )),
            };
            drop(turn);
            match &behind {
                Err(why) if attempt < READ_ATTEMPTS => {
                    tracing::info!(repo = %t.repo, attempt, "{why}; reading again");
                    attempt += 1;
                    tokio::time::sleep(self.read_pause).await;
                }
                _ => break (o, behind, observed_tip),
            }
        };
        let _turn = self.turn.lock().await;
        let mut green = BTreeSet::new();
        let mut skipped = BTreeSet::new();
        let mut ran = BTreeSet::new();
        let mut settled = false;
        if o.status == MainStatus::Red {
            if let Ok((runs, statuses)) = self.forge.checks(&t.repo, &change.head).await {
                green = green_checks(&runs, &statuses);
                skipped = skipped_checks(&runs, &statuses);
                (ran, settled) = ran_checks(&runs, &statuses);
            }
        }
        let freshness = match (disjoint_tip, &behind) {
            // Compared against this tip and still that tip: the file
            // comparison, not freshness, is what lets a behind head merge.
            (Some(expected), Ok(_)) if observed_tip.as_ref().is_ok_and(|t| t == expected) => {
                Freshness::Fresh
            }
            (Some(_), Ok(_)) => Freshness::Stale,
            _ => Freshness::from_behind(behind.as_ref().ok().copied()),
        };
        let facts = MergeFacts {
            head: change.head.clone(),
            freshness,
            // The verdict passed on this head, which is the gate evidence.
            gates: None,
            main: o.status,
            failing: o.episode.map(|e| e.checks).unwrap_or_default(),
            green,
            skipped,
            ran,
            settled,
            branch: t.branch.clone(),
        };
        let mut d = merge_decision(&facts);
        // A head behind main does not contain main's newest commit, so its
        // green run of a failing check says nothing about the merged
        // result: `FixesMain` and `RedOffPulls` do not apply to it. It
        // merges only while main is clear or a person overrode the
        // guardrail; otherwise the caller brings it up to date and
        // checks again, as `always` does.
        if disjoint_tip.is_some()
            && d.allow
            && matches!(behind, Ok(n) if n > 0)
            && !matches!(o.status, MainStatus::Clear | MainStatus::Overridden)
        {
            d = Decision {
                allow: false,
                reason: Reason::MainRed,
                message: format!(
                    "{} is not clear and this head does not contain {}'s newest commit, so \
                     its passing checks prove nothing about the merged result; bringing it \
                     up to date and checking again",
                    t.branch, t.branch
                ),
            };
        }
        if let (Reason::HeadUnreadable, Err(why)) = (d.reason, behind) {
            d.message = format!("{why} (read {attempt} times)");
        }
        self.record(
            &change.project,
            Some(&change.task),
            &GuardDecision {
                op: "merge".into(),
                repo: t.repo,
                branch: t.branch,
                head: Some(change.head.clone()),
                pull_request: change.pull_request.clone(),
                main: o.status,
                decision: d.clone(),
            },
        )
        .await;
        Ok(d)
    }

    async fn record(&self, project: &ProjectId, task: Option<&TaskId>, d: &GuardDecision) {
        let event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            task.cloned(),
            kinds::DECISION,
            d,
        );
        let result = match event {
            Ok(e) => self.log.append(e).await.map(|_| ()),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, "could not record a guard decision");
        }
    }
}

#[async_trait]
impl MergeGuard for NativeGuard {
    async fn main_health(&self, project: &ProjectId) -> Result<MainHealth> {
        let t = self.target(project)?;
        let _turn = self.turn.lock().await;
        let (o, tip) = self.observe_locked(project, &t).await?;
        let unread = tip.err().map(|e| format!(": {e}")).unwrap_or_default();
        Ok(match (o.status, o.episode) {
            (MainStatus::Clear, _) => MainHealth::Green,
            (MainStatus::Unknown, _) => MainHealth::Unknown {
                reason: format!("could not read {} on {}{unread}", t.branch, t.repo),
            },
            (_, Some(e)) => MainHealth::Red {
                check: e.checks.join(", "),
                commit: e.commit,
            },
            (_, None) => MainHealth::Unknown {
                reason: "red without an episode".into(),
            },
        })
    }

    async fn may_merge(&self, change: &Change, verdict: &Verdict) -> Result<Permit> {
        Ok(self.decide(change, verdict).await?.permit())
    }

    async fn may_dispatch(&self, project: &ProjectId, task: &TaskId) -> Result<Permit> {
        let t = self.target(project)?;
        let _turn = self.turn.lock().await;
        let (o, tip) = self.observe_locked(project, &t).await?;
        if let Err(e) = tip {
            tracing::warn!(repo = %t.repo, error = %e, "main health unreadable");
        }
        let prior = o.episode.as_ref().and_then(|e| e.fix_task.clone());
        let prior_live = prior
            .as_ref()
            .is_some_and(|p| self.live.lock().unwrap().contains(&TaskId::new(p.clone())));
        let facts = DispatchFacts {
            task: task.to_string(),
            main: o.status,
            fix_main: self.fix_main.lock().unwrap().contains(task),
            prior_fix: prior,
            prior_fix_live: prior_live,
        };
        let d = dispatch_decision(&facts);
        if d.reason == Reason::FixMainClaimed {
            if let Some(mut ep) = o.episode.clone() {
                ep.fix_task = Some(task.to_string());
                self.save(project, &t, Some(ep), "fix_main").await?;
            }
        }
        if d.allow {
            self.live.lock().unwrap().insert(task.clone());
        }
        self.record(
            project,
            Some(task),
            &GuardDecision {
                op: "dispatch".into(),
                repo: t.repo,
                branch: t.branch,
                head: None,
                pull_request: None,
                main: o.status,
                decision: d.clone(),
            },
        )
        .await;
        Ok(d.permit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::FakeForge;
    use crate::health::CheckRun;
    use quark_core::fake::MemoryEventLog;
    use quark_core::verify::{GateStage, StageResult};

    const RED: &str = "1111111111111111111111111111111111111111";
    const HEAD: &str = "2222222222222222222222222222222222222222";
    const FIXED: &str = "3333333333333333333333333333333333333333";

    fn setup() -> (Arc<FakeForge>, Arc<MemoryEventLog>, NativeGuard, ProjectId) {
        let forge = Arc::new(FakeForge::new());
        let log = Arc::new(MemoryEventLog::new());
        let guard = NativeGuard::new(forge.clone(), log.clone(), "h".into())
            .read_pause(Duration::from_millis(1));
        let p = ProjectId::from("p");
        guard.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        (forge, log, guard, p)
    }

    fn change(p: &ProjectId, task: &str) -> Change {
        Change {
            project: p.clone(),
            task: task.into(),
            pull_request: Some("https://github.com/acme/app/pull/1".into()),
            branch: "b".into(),
            head: HEAD.into(),
        }
    }

    fn passed(head: &str) -> Verdict {
        Verdict {
            head: head.into(),
            stages: vec![StageResult {
                stage: GateStage::RepoChecks,
                passed: true,
                summary: String::new(),
            }],
            conflict: None,
        }
    }

    #[tokio::test]
    async fn guards_merges_and_dispatch_through_a_red_episode() {
        let (forge, log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "ci", "completed", Some("success"))],
            vec![],
        );
        forge.set_behind(RED, HEAD, 0);
        let c = change(&p, "t1");

        assert!(guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        assert!(!guard.may_merge(&c, &passed("old")).await.unwrap().allowed());
        forge.set_behind(RED, HEAD, 2);
        let deny = guard.may_merge(&c, &passed(HEAD)).await.unwrap();
        assert!(matches!(deny, Permit::Deny { reason } if reason.contains("stale head")));
        forge.set_behind(RED, HEAD, 0);

        // Main turns red: unrelated merges and dispatch stop.
        forge.set_checks(
            RED,
            vec![CheckRun::new(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert_eq!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red {
                check: "ci".into(),
                commit: RED.into()
            }
        );
        forge.set_checks(HEAD, vec![], vec![]);
        assert!(!guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        assert!(!guard.may_dispatch(&p, &"w".into()).await.unwrap().allowed());
        // One fix-main task at a time.
        guard.declare_fix_main("fix-a".into());
        guard.declare_fix_main("fix-b".into());
        assert!(guard
            .may_dispatch(&p, &"fix-a".into())
            .await
            .unwrap()
            .allowed());
        assert!(!guard
            .may_dispatch(&p, &"fix-b".into())
            .await
            .unwrap()
            .allowed());
        assert_eq!(
            guard.episode(&p).unwrap().fix_task.as_deref(),
            Some("fix-a")
        );
        guard.task_ended(&"fix-a".into());
        assert!(guard
            .may_dispatch(&p, &"fix-b".into())
            .await
            .unwrap()
            .allowed());

        // A change that passes the failing check may merge.
        forge.set_checks(
            HEAD,
            vec![CheckRun::new(3, "ci", "completed", Some("success"))],
            vec![],
        );
        assert!(guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());

        // A restarted guard keeps the episode, and the person's answer overrides it.
        guard.decision_filed(&p, "d1").await.unwrap();
        let again = NativeGuard::new(forge.clone(), log.clone(), "h".into());
        again.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        again.restore().await.unwrap();
        let ep = again.episode(&p).unwrap();
        assert_eq!(
            (ep.decision.as_deref(), ep.fix_task.as_deref()),
            (Some("d1"), Some("fix-b"))
        );
        forge.set_checks(HEAD, vec![], vec![]);
        assert!(!again.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        again.answer("d1").await.unwrap();
        assert!(again.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());

        // Green closes the episode.
        forge.set_tip("acme/app", "main", FIXED);
        forge.set_checks(
            FIXED,
            vec![CheckRun::new(4, "ci", "completed", Some("success"))],
            vec![],
        );
        assert_eq!(again.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(again.episode(&p).is_none());

        let kinds: Vec<String> = log
            .read(Seq::ZERO, 1000)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.kind.0)
            .collect();
        assert!(kinds.iter().any(|k| k == kinds::DECISION));
        assert!(kinds.iter().any(|k| k == kinds::RED_MAIN));
    }

    fn green_main(forge: &FakeForge) {
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "ci", "completed", Some("success"))],
            vec![],
        );
    }

    #[tokio::test]
    async fn a_merge_reads_the_forge_again_after_a_dropped_read() {
        let (forge, _log, guard, p) = setup();
        green_main(&forge);
        forge.set_behind(RED, HEAD, 0);
        let c = change(&p, "t1");

        // Two reads of main fail; the third attempt answers.
        forge.fail_reads(2);
        let d = guard.decide(&c, &passed(HEAD)).await.unwrap();
        assert!(d.allow, "{d:?}");

        // The forge stays down: refused, naming the read and its error.
        forge.fail_reads(usize::MAX);
        let d = guard.decide(&c, &passed(HEAD)).await.unwrap();
        assert_eq!((d.allow, d.reason), (false, Reason::HeadUnreadable));
        assert!(
            d.message
                .starts_with("could not read main's tip and checks on acme/app"),
            "{}",
            d.message
        );
        assert!(d.message.contains("HTTP 502"), "{}", d.message);
        assert!(d.message.ends_with("(read 3 times)"), "{}", d.message);
        forge.fail_reads(0);
        assert!(guard.decide(&c, &passed(HEAD)).await.unwrap().allow);
    }

    #[tokio::test]
    async fn an_unreadable_comparison_says_so_with_the_forges_error() {
        let (forge, log, guard, p) = setup();
        green_main(&forge);
        // Main is readable; how far the head is behind it is not.
        let c = change(&p, "t1");
        let before = forge.reads();
        let d = guard.decide(&c, &passed(HEAD)).await.unwrap();
        assert_eq!((d.allow, d.reason), (false, Reason::HeadUnreadable));
        assert!(
            d.message
                .starts_with("could not read whether 222222222222 contains main's tip: "),
            "{}",
            d.message
        );
        assert!(d.message.contains("no answer for"), "{}", d.message);
        // Main's tip, its checks and the comparison, three times over.
        assert_eq!(forge.reads() - before, 9);
        // The recorded decision carries the same words.
        let events = log.read(Seq::ZERO, 100).await.unwrap();
        let recorded: GuardDecision = events
            .iter()
            .rfind(|e| e.kind.as_str() == kinds::DECISION)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(recorded.decision, d);
        assert_eq!(recorded.main, MainStatus::Clear);
    }

    #[tokio::test]
    async fn a_skipped_check_never_fixes_a_red_main_but_merges_when_main_is_clear() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "rust", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(RED, HEAD, 0);
        let c = change(&p, "t1");
        // The change's rust job was skipped (docs-only): that is not a fix.
        forge.set_checks(
            HEAD,
            vec![CheckRun::new(2, "rust", "completed", Some("skipped"))],
            vec![],
        );
        let d = guard.decide(&c, &passed(HEAD)).await.unwrap();
        assert_eq!((d.allow, d.reason), (false, Reason::MainRed), "{d:?}");
        assert!(
            d.message.contains("rust was skipped on this pull request"),
            "{}",
            d.message
        );
        // An actual pass of rust fixes it.
        forge.set_checks(
            HEAD,
            vec![CheckRun::new(3, "rust", "completed", Some("success"))],
            vec![],
        );
        assert!(guard.decide(&c, &passed(HEAD)).await.unwrap().allow);
        // Main clear: a skipped check merges.
        forge.set_checks(
            RED,
            vec![CheckRun::new(4, "rust", "completed", Some("success"))],
            vec![],
        );
        forge.set_checks(
            HEAD,
            vec![CheckRun::new(5, "rust", "completed", Some("skipped"))],
            vec![],
        );
        assert!(guard.decide(&c, &passed(HEAD)).await.unwrap().allow);
    }

    #[tokio::test]
    async fn a_main_only_check_failing_lets_a_skipped_rust_change_merge() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        // The Browser suite runs on main only and fails there.
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "Browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(RED, HEAD, 0);
        let c = change(&p, "t1");
        // An app-only change: CI skips rust for it, the rest passes.
        forge.set_checks(
            HEAD,
            vec![
                CheckRun::new(2, "rust", "completed", Some("skipped")),
                CheckRun::new(3, "desktop-app", "completed", Some("success")),
            ],
            vec![],
        );
        let d = guard.decide(&c, &passed(HEAD)).await.unwrap();
        assert_eq!(d.reason, Reason::RedOffPulls, "{d:?}");
        assert!(d.allow, "{d:?}");
    }

    #[tokio::test]
    async fn a_cancelled_check_on_main_opens_no_episode_and_does_not_close_one() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "ci", "completed", Some("cancelled"))],
            vec![],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
        // A red read opens it; a cancelled read after does not close it.
        forge.set_checks(
            RED,
            vec![CheckRun::new(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_checks(
            RED,
            vec![CheckRun::new(3, "ci", "completed", Some("cancelled"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        assert!(guard.episode(&p).is_some());
    }

    #[tokio::test]
    async fn unreadable_main_refuses_merges_but_not_dispatch() {
        let (_forge, _log, guard, p) = setup();
        let c = change(&p, "t1");
        assert!(!guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        assert!(guard.may_dispatch(&p, &"w".into()).await.unwrap().allowed());
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Unknown { .. }
        ));
    }
    #[tokio::test]
    async fn asking_about_another_branch_keeps_the_projects_target() {
        let (forge, _log, guard, p) = setup();
        // Main turns red and a merge decision opens its episode.
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![CheckRun::new(1, "ci", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(RED, HEAD, 0);
        assert!(!guard
            .may_merge(&change(&p, "t1"), &passed(HEAD))
            .await
            .unwrap()
            .allowed());
        let target = guard.current_target(&p).unwrap();
        let episode = guard.episode(&p).unwrap();
        assert_eq!(
            (target.repo.as_str(), target.branch.as_str()),
            ("acme/app", "main")
        );
        // Ask about another base branch, green and then red: the
        // question is answered, but the Project still merges into main
        // and `episode` still names main's episode.
        forge.set_tip("acme/app", "dev", FIXED);
        forge.set_checks(
            FIXED,
            vec![CheckRun::new(2, "ci", "completed", Some("success"))],
            vec![],
        );
        assert_eq!(
            guard.base_standing(&p, "acme/app", "dev").await.unwrap(),
            MainStatus::Clear
        );
        forge.set_checks(
            FIXED,
            vec![CheckRun::new(3, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert_eq!(
            guard.base_standing(&p, "acme/app", "dev").await.unwrap(),
            MainStatus::Red
        );
        assert_eq!(guard.current_target(&p).unwrap(), target);
        assert_eq!(guard.episode(&p).unwrap(), episode);
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }
    fn run(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
        CheckRun::new(id, name, status, conclusion)
    }
    #[tokio::test]
    async fn a_path_filtered_check_repaired_before_a_cancelled_tip_opens_no_question() {
        let (forge, _log, guard, p) = setup();
        let (red, mid, tip) = (sha('a'), sha('b'), sha('c'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![
                run(1, "browser", "completed", Some("failure")),
                run(2, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&tip, Some(&mid));
        forge.set_parent(&mid, Some(&red));
        forge.set_checks(
            &mid,
            vec![
                run(3, "browser", "completed", Some("success")),
                run(4, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        forge.set_checks(
            &tip,
            vec![
                run(5, "browser", "completed", Some("cancelled")),
                run(6, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        // The cancelled tip says nothing; the pass two commits back repairs it.
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn a_green_tip_without_the_failing_check_stays_red() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&tip, Some(&red));
        forge.set_tip("acme/app", "main", &tip);
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("success"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let before = forge.reads();
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        // Second read reuses the cached parent but re-reads the
        // failing commit: failed runs are not cached, so a re-run
        // there can still repair it.
        assert_eq!(forge.reads() - before, 3);
    }

    #[tokio::test]
    async fn a_check_repaired_two_commits_ago_is_green() {
        let (forge, _log, guard, p) = setup();
        let (red, fixed, mid, tip) = (sha('a'), sha('e'), sha('f'), sha('1'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&tip, Some(&mid));
        forge.set_parent(&mid, Some(&fixed));
        forge.set_parent(&fixed, Some(&red));
        forge.set_checks(
            &fixed,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        forge.set_checks(
            &mid,
            vec![run(3, "ci", "completed", Some("success"))],
            vec![],
        );
        forge.set_checks(
            &tip,
            vec![run(4, "ci", "completed", Some("success"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn the_same_check_failing_again_after_an_override_asks_again() {
        let (forge, _log, guard, p) = setup();
        let (red, fixed, again) = (sha('a'), sha('e'), sha('2'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(&red, HEAD, 0);
        let c = change(&p, "t1");
        assert!(!guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        assert!(guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        forge.set_parent(&fixed, Some(&red));
        forge.set_checks(
            &fixed,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &fixed);
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(!guard.is_answered("d1"));
        forge.set_parent(&again, Some(&fixed));
        forge.set_checks(
            &again,
            vec![run(3, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &again);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        assert_eq!((ep.decision.is_none(), ep.commit), (true, again));
    }

    #[tokio::test]
    async fn another_check_failing_during_an_override_asks_again() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('3'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        // browser still fails (older decisive run), ci is new: not overridden.
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        // A new decision for the new set is filed in the same event,
        // and it is not answered.
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "d1");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.checks, vec!["browser", "ci"]);
    }

    #[tokio::test]
    async fn an_override_survives_a_pending_tip() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('4'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(&red, HEAD, 0);
        let c = change(&p, "t1");
        assert!(!guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        forge.set_parent(&tip, Some(&red));
        forge.set_behind(&tip, HEAD, 0);
        forge.set_checks(&tip, vec![run(2, "browser", "in_progress", None)], vec![]);
        forge.set_tip("acme/app", "main", &tip);
        // Pending says nothing yet; the older failure still stands, and the
        // override covers exactly it.
        assert!(guard.may_merge(&c, &passed(HEAD)).await.unwrap().allowed());
    }

    #[tokio::test]
    async fn unreadable_forge_keeps_an_open_episode() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.fail_reads(usize::MAX);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        assert!(guard.episode(&p).is_some());
    }

    #[tokio::test]
    async fn an_old_recorded_episode_and_override_survive_a_restart() {
        let forge = Arc::new(FakeForge::new());
        let log = Arc::new(MemoryEventLog::new());
        let p = ProjectId::from("p");
        let ep = Episode {
            since: "t0".into(),
            commit: RED.into(),
            checks: vec!["browser".into()],
            failures: Vec::new(),
            tip: None,
            unverified: Vec::new(),
            decision: Some("old-d".into()),
            fix_task: None,
        };
        log.append(
            NewEvent::typed(
                "h".into(),
                p.clone(),
                None,
                kinds::RED_MAIN,
                &EpisodeChange {
                    repo: "acme/app".into(),
                    branch: "main".into(),
                    episode: Some(ep),
                    change: "decision".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        log.append(
            NewEvent::typed(
                "h".into(),
                ProjectId::engine(),
                None,
                kinds::OVERRIDE,
                &Override {
                    decision: "old-d".into(),
                    failures: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let guard = NativeGuard::new(forge, log, "h".into());
        guard.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        guard.restore().await.unwrap();
        let ep = guard.episode(&p).unwrap();
        assert_eq!(ep.failures()[0].key(), ("browser".into(), RED.into()));
        assert!(guard.is_answered("old-d"));
    }

    #[tokio::test]
    async fn an_open_question_closes_by_itself_when_main_is_repaired() {
        let (forge, _log, mut guard, p) = setup();
        guard = guard.refresh_within(Duration::ZERO);
        let (red, fixed) = (sha('a'), sha('e'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        forge.set_parent(&fixed, Some(&red));
        forge.set_checks(
            &fixed,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &fixed);
        assert_eq!(guard.refresh_episode(&p).await.unwrap(), None);
        assert!(guard.episode(&p).is_none());
    }

    // -- Round 2: A (question reads), B (cache), C (override scope), E, G, I --

    #[tokio::test]
    async fn refresh_episode_reads_nothing_without_an_open_question() {
        let (forge, _log, guard, p) = setup();
        let before = forge.reads();
        for _ in 0..20 {
            assert_eq!(guard.refresh_episode(&p).await.unwrap(), None);
        }
        assert_eq!(forge.reads() - before, 0);
        // Green main: still nothing.
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "ci", "completed", Some("success"))],
            vec![],
        );
        let before = forge.reads();
        for _ in 0..20 {
            assert_eq!(guard.refresh_episode(&p).await.unwrap(), None);
        }
        assert_eq!(forge.reads() - before, 0);
        // Overridden: nothing either.
        forge.set_checks(
            RED,
            vec![run(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        let before = forge.reads();
        for _ in 0..20 {
            assert!(guard.refresh_episode(&p).await.unwrap().is_some());
        }
        assert_eq!(forge.reads() - before, 0);
    }

    #[tokio::test]
    async fn refresh_episode_reads_once_within_the_interval() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        let before = forge.reads();
        for _ in 0..20 {
            assert!(guard.refresh_episode(&p).await.unwrap().is_some());
        }
        // One read: tip and checks.
        assert_eq!(forge.reads() - before, 2);
    }

    #[tokio::test]
    async fn a_slow_forge_does_not_hold_up_the_question() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "ci", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        forge.slow(Duration::from_secs(10));
        let started = std::time::Instant::now();
        let ep = guard.refresh_episode(&p).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited {:?}",
            started.elapsed()
        );
        // The last state answers, and the failed/slow attempt throttles.
        assert_eq!(ep.unwrap().decision.as_deref(), Some("d1"));
        let before = forge.reads();
        assert!(guard.refresh_episode(&p).await.unwrap().is_some());
        assert_eq!(forge.reads() - before, 0);
    }

    #[tokio::test]
    async fn a_rerun_on_the_red_commit_under_a_newer_tip_repairs_it() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("success"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        // The job is re-run on the same commit and passes.
        forge.set_checks(
            &red,
            vec![run(3, "browser", "completed", Some("success"))],
            vec![],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn an_empty_check_list_first_is_not_remembered() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("success"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        // First read of the red commit comes back empty: unreadable.
        forge.set_checks(&red, vec![], vec![]);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        // Then it fails again, then passes.
        forge.set_checks(
            &red,
            vec![run(3, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_checks(
            &red,
            vec![run(4, "browser", "completed", Some("success"))],
            vec![],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
    }

    #[tokio::test]
    async fn an_override_keeps_a_repaired_failure_and_asks_for_a_new_one() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![
                run(1, "browser", "completed", Some("failure")),
                run(2, "ci", "completed", Some("failure")),
            ],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        // browser passes on the tip, ci still fails: only ci remains,
        // and the override still covers it.
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![
                run(3, "browser", "completed", Some("success")),
                run(4, "ci", "completed", Some("failure")),
            ],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        assert_eq!(
            (ep.decision.as_deref(), ep.checks),
            (Some("d1"), vec!["ci".to_string()])
        );
    }

    #[tokio::test]
    async fn the_same_check_failing_again_without_a_pass_is_the_same_failure() {
        let (forge, _log, guard, p) = setup();
        let (red, again) = (sha('a'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        // Fails again on a newer commit, no pass in between: still
        // the covered failure, pinned where it was.
        forge.set_parent(&again, Some(&red));
        forge.set_checks(
            &again,
            vec![run(2, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &again);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        assert_eq!((ep.decision.as_deref(), ep.commit), (Some("d1"), red));
    }

    #[tokio::test]
    async fn fail_pass_fail_asks_again_pinned_to_the_new_failure() {
        let (forge, _log, guard, p) = setup();
        let (red, fixed, again) = (sha('a'), sha('e'), sha('d'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        forge.set_parent(&fixed, Some(&red));
        forge.set_checks(
            &fixed,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        forge.set_parent(&again, Some(&fixed));
        forge.set_checks(
            &again,
            vec![run(3, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &again);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "d1");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.commit, again);
    }

    #[test]
    fn decision_id_is_short_and_stable_for_a_failure_set() {
        let mut ep = Episode {
            since: "t".into(),
            commit: sha('a'),
            checks: vec!["Analyze (rust)".into()],
            failures: vec![CheckFailure::new("Analyze (rust)", sha('a'))],
            tip: None,
            unverified: Vec::new(),
            decision: None,
            fix_task: None,
        };
        let id = NativeGuard::decision_id(&ep);
        assert!(
            id.starts_with(&format!("red-main-{}-", &sha('a')[..12])),
            "{id}"
        );
        assert!(!id.contains("Analyze"), "{id}");
        assert!(id.len() < 40, "{id}");
        assert_eq!(id, NativeGuard::decision_id(&ep));
        ep.failures[0].commit = sha('b');
        ep.commit = sha('b');
        assert_ne!(id, NativeGuard::decision_id(&ep));
    }

    #[tokio::test]
    async fn answering_a_closed_question_is_refused() {
        let (_forge, _log, guard, _p) = setup();
        let err = guard.answer("no-such-decision").await.unwrap_err();
        assert!(err.to_string().contains("this question is closed"), "{err}");
    }

    #[tokio::test]
    async fn the_29_december_sequence_opens_no_question() {
        // browser fails on A, passes on B (B never read while it was
        // the tip), then D with a cancelled iOS job: no question.
        let (forge, _log, guard, p) = setup();
        let (a, b, c, d) = (sha('a'), sha('b'), sha('c'), sha('d'));
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(
            &a,
            vec![
                run(1, "browser", "completed", Some("failure")),
                run(2, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&b, Some(&a));
        forge.set_checks(
            &b,
            vec![
                run(3, "browser", "completed", Some("success")),
                run(4, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        forge.set_parent(&c, Some(&b));
        forge.set_checks(&c, vec![run(5, "ci", "completed", Some("success"))], vec![]);
        forge.set_parent(&d, Some(&c));
        forge.set_checks(
            &d,
            vec![
                run(6, "ios", "completed", Some("cancelled")),
                run(7, "ci", "completed", Some("success")),
            ],
            vec![],
        );
        forge.set_tip("acme/app", "main", &d);
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn the_29_december_second_half_asks_again() {
        // Overridden for A; browser passes on B, fails on C; tip D is
        // green without a browser run: red again, and asked again.
        let (forge, _log, guard, p) = setup();
        let (a, b, c, d) = (sha('a'), sha('b'), sha('c'), sha('d'));
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(
            &a,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        forge.set_parent(&b, Some(&a));
        forge.set_checks(
            &b,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        // B is never read while it is the tip.
        forge.set_parent(&c, Some(&b));
        forge.set_checks(
            &c,
            vec![run(3, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_parent(&d, Some(&c));
        forge.set_checks(&d, vec![run(4, "ci", "completed", Some("success"))], vec![]);
        forge.set_tip("acme/app", "main", &d);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let ep = guard.episode(&p).unwrap();
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "d1");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.commit, c);
    }

    // -- Round 3 --

    #[tokio::test]
    async fn base_standing_alone_files_a_new_decision_for_a_new_failure() {
        let (forge, _log, guard, p) = setup();
        let (red, tip) = (sha('a'), sha('b'));
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        guard.decision_filed(&p, "d1").await.unwrap();
        guard.answer("d1").await.unwrap();
        // A new failure appears; only a base question runs, no merge.
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        assert_eq!(
            guard.base_standing(&p, "acme/app", "main").await.unwrap(),
            MainStatus::Red
        );
        let ep = guard.episode(&p).unwrap();
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "d1");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.checks, vec!["browser", "ci"]);
    }

    #[tokio::test]
    async fn a_cached_list_without_the_check_is_read_again_after_its_age() {
        let (forge, _log, mut guard, p) = setup();
        guard = guard.cache_within(Duration::ZERO);
        let (a, b, c) = (sha('a'), sha('b'), sha('c'));
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(
            &a,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&b, Some(&a));
        forge.set_checks(&b, vec![run(2, "ci", "completed", Some("success"))], vec![]);
        forge.set_parent(&c, Some(&b));
        forge.set_checks(&c, vec![run(3, "ci", "completed", Some("success"))], vec![]);
        forge.set_tip("acme/app", "main", &c);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        // browser is created on B later and passes: past the age, B
        // is read again and main is green.
        forge.set_checks(
            &b,
            vec![
                run(4, "ci", "completed", Some("success")),
                run(5, "browser", "completed", Some("success")),
            ],
            vec![],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn a_cached_list_without_the_check_is_not_read_again_within_its_age() {
        let (forge, _log, guard, p) = setup();
        let (a, b, c) = (sha('a'), sha('b'), sha('c'));
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(
            &a,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&b, Some(&a));
        forge.set_checks(&b, vec![run(2, "ci", "completed", Some("success"))], vec![]);
        forge.set_parent(&c, Some(&b));
        forge.set_checks(&c, vec![run(3, "ci", "completed", Some("success"))], vec![]);
        forge.set_tip("acme/app", "main", &c);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        let before = forge.reads();
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        // Tip and checks, plus the recorded failing commit re-read
        // (failed runs are not cached); B is not read again.
        assert_eq!(forge.reads() - before, 3);
    }

    fn old_form_log() -> (Arc<FakeForge>, Arc<MemoryEventLog>, ProjectId) {
        let forge = Arc::new(FakeForge::new());
        let log = Arc::new(MemoryEventLog::new());
        (forge, log, ProjectId::from("p"))
    }

    #[tokio::test]
    async fn an_old_override_still_covers_its_episode_after_a_restart() {
        let (forge, log, p) = old_form_log();
        let ep = Episode {
            since: "t0".into(),
            commit: RED.into(),
            checks: vec!["browser".into()],
            failures: Vec::new(),
            tip: None,
            unverified: Vec::new(),
            decision: Some("old-d".into()),
            fix_task: None,
        };
        log.append(
            NewEvent::typed(
                "h".into(),
                p.clone(),
                None,
                kinds::RED_MAIN,
                &EpisodeChange {
                    repo: "acme/app".into(),
                    branch: "main".into(),
                    episode: Some(ep),
                    change: "decision".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        log.append(
            NewEvent::typed(
                "h".into(),
                ProjectId::engine(),
                None,
                kinds::OVERRIDE,
                &Override {
                    decision: "old-d".into(),
                    failures: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let guard = NativeGuard::new(forge.clone(), log, "h".into());
        guard.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        guard.restore().await.unwrap();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_behind(RED, HEAD, 0);
        // Overridden for exactly that failure: a merge goes through.
        assert!(guard
            .may_merge(&change(&p, "t1"), &passed(HEAD))
            .await
            .unwrap()
            .allowed());
    }

    #[tokio::test]
    async fn an_old_override_does_not_cover_a_new_check() {
        let (forge, log, p) = old_form_log();
        let (red, tip) = (sha('a'), sha('b'));
        let ep = Episode {
            since: "t0".into(),
            commit: red.clone(),
            checks: vec!["browser".into()],
            failures: Vec::new(),
            tip: None,
            unverified: Vec::new(),
            decision: Some("old-d".into()),
            fix_task: None,
        };
        log.append(
            NewEvent::typed(
                "h".into(),
                p.clone(),
                None,
                kinds::RED_MAIN,
                &EpisodeChange {
                    repo: "acme/app".into(),
                    branch: "main".into(),
                    episode: Some(ep),
                    change: "decision".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        log.append(
            NewEvent::typed(
                "h".into(),
                ProjectId::engine(),
                None,
                kinds::OVERRIDE,
                &Override {
                    decision: "old-d".into(),
                    failures: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let guard = NativeGuard::new(forge.clone(), log, "h".into());
        guard.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        guard.restore().await.unwrap();
        forge.set_tip("acme/app", "main", &red);
        forge.set_checks(
            &red,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_parent(&tip, Some(&red));
        forge.set_checks(
            &tip,
            vec![run(2, "ci", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &tip);
        assert_eq!(
            guard.base_standing(&p, "acme/app", "main").await.unwrap(),
            MainStatus::Red
        );
        let ep = guard.episode(&p).unwrap();
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "old-d");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.checks, vec!["browser", "ci"]);
    }

    #[tokio::test]
    async fn an_old_override_fail_pass_fail_asks_again() {
        let (forge, log, p) = old_form_log();
        let (a, b, c) = (sha('a'), sha('b'), sha('c'));
        let ep = Episode {
            since: "t0".into(),
            commit: a.clone(),
            checks: vec!["browser".into()],
            failures: Vec::new(),
            tip: None,
            unverified: Vec::new(),
            decision: Some("old-d".into()),
            fix_task: None,
        };
        log.append(
            NewEvent::typed(
                "h".into(),
                p.clone(),
                None,
                kinds::RED_MAIN,
                &EpisodeChange {
                    repo: "acme/app".into(),
                    branch: "main".into(),
                    episode: Some(ep),
                    change: "decision".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        log.append(
            NewEvent::typed(
                "h".into(),
                ProjectId::engine(),
                None,
                kinds::OVERRIDE,
                &Override {
                    decision: "old-d".into(),
                    failures: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let guard = NativeGuard::new(forge.clone(), log, "h".into());
        guard.set_target(
            p.clone(),
            Target {
                repo: "acme/app".into(),
                branch: "main".into(),
            },
        );
        guard.restore().await.unwrap();
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(
            &a,
            vec![run(1, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_parent(&b, Some(&a));
        forge.set_checks(
            &b,
            vec![run(2, "browser", "completed", Some("success"))],
            vec![],
        );
        forge.set_parent(&c, Some(&b));
        forge.set_checks(
            &c,
            vec![run(3, "browser", "completed", Some("failure"))],
            vec![],
        );
        forge.set_tip("acme/app", "main", &c);
        assert_eq!(
            guard.base_standing(&p, "acme/app", "main").await.unwrap(),
            MainStatus::Red
        );
        let ep = guard.episode(&p).unwrap();
        let new = ep.decision.clone().expect("a new decision is filed");
        assert_ne!(new, "old-d");
        assert!(!guard.is_answered(&new));
        assert_eq!(ep.commit, c);
    }

    // -- Round 4: one judgment for a name on one commit --

    #[tokio::test]
    async fn a_passing_run_and_a_failing_status_stay_red_until_the_status_passes() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "x", "completed", Some("success"))],
            vec![CommitStatus::new("x", "failure")],
        );
        for _ in 0..3 {
            assert!(matches!(
                guard.main_health(&p).await.unwrap(),
                MainHealth::Red { .. }
            ));
        }
        assert!(guard.episode(&p).is_some());
        forge.set_checks(
            RED,
            vec![run(1, "x", "completed", Some("success"))],
            vec![CommitStatus::new("x", "success")],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
        assert!(guard.episode(&p).is_none());
    }

    #[tokio::test]
    async fn a_passing_status_and_a_failing_run_stay_red_until_the_run_passes() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![run(1, "x", "completed", Some("failure"))],
            vec![CommitStatus::new("x", "success")],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_checks(
            RED,
            vec![run(2, "x", "completed", Some("success"))],
            vec![CommitStatus::new("x", "success")],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
    }

    #[tokio::test]
    async fn a_pass_and_a_pending_status_in_the_middle_do_not_repair() {
        let (forge, _log, guard, p) = setup();
        let (a, b, c) = (sha('a'), sha('b'), sha('c'));
        forge.set_tip("acme/app", "main", &a);
        forge.set_checks(&a, vec![run(1, "x", "completed", Some("failure"))], vec![]);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_parent(&b, Some(&a));
        forge.set_checks(
            &b,
            vec![run(2, "x", "completed", Some("success"))],
            vec![CommitStatus::new("x", "pending")],
        );
        forge.set_parent(&c, Some(&b));
        forge.set_checks(&c, vec![run(3, "ci", "completed", Some("success"))], vec![]);
        forge.set_tip("acme/app", "main", &c);
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        forge.set_checks(
            &b,
            vec![run(2, "x", "completed", Some("success"))],
            vec![CommitStatus::new("x", "success")],
        );
        assert_eq!(guard.main_health(&p).await.unwrap(), MainHealth::Green);
    }

    #[tokio::test]
    async fn two_raw_names_that_clean_to_the_same_are_one_red_check() {
        let (forge, _log, guard, p) = setup();
        forge.set_tip("acme/app", "main", RED);
        forge.set_checks(
            RED,
            vec![
                run(1, "a\nb", "completed", Some("success")),
                run(2, "a b", "completed", Some("failure")),
            ],
            vec![],
        );
        assert!(matches!(
            guard.main_health(&p).await.unwrap(),
            MainHealth::Red { .. }
        ));
        assert_eq!(guard.episode(&p).unwrap().checks, vec!["a b"]);
    }
}
