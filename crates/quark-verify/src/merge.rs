//! [`GuardedMerge`]: the native guarded merge, firstmate's `fm-pr-merge.sh`.
//!
//! A merge goes through every rule in `docs/engine/verify.md`, in order:
//!
//! 1. The pull request is rebased onto its base branch's current tip, read
//!    from the forge and fetched from the clone's remote for that repo, and
//!    the gates run on the rebased head ([`NativePipeline`]). A head that
//!    did not contain the tip is pushed rebased and the merge is refused
//!    until the forge's checks have run on it: a stale head never merges.
//!    That refusal is a step of the merge, not a verdict on the change, so
//!    it is marked `retry` (see [`Outcome::Refused`]), as is any other
//!    refusal that ends with no one acting: checks still running, main
//!    moving under the gates, or a forge read that failed.
//!    When the commits do not replay onto the tip but the branch's content
//!    merges cleanly, the tip is merged into the branch instead; for a pull
//!    request that lands by a rebase merge, the merged content becomes one
//!    commit on the tip.
//!    A pull request with no checks at all (a repo without CI) has none to
//!    wait for, so once the forge reports the rebased head it merges that.
//!    With [`MergeRecheck::SameFiles`], a head behind its base is first
//!    compared by file: if the base changed no file the pull request
//!    changes (files in [`LandRequest::recheck_exempt`] do not count, when
//!    the trial merge is clean) and a trial merge onto the newest tip is
//!    clean, rule 1 is skipped. The gates then run on the head brought up
//!    to date with the tip, in scratch and without pushing, and the
//!    original head merges only if they pass there; the pull request's
//!    own checks must still be green on that original head. A file in
//!    common, a trial-merge conflict, or anything that cannot be read
//!    falls through to the rebase above.
//! 2. The gates must pass on exactly the head that merges.
//! 3. The pull request's own checks must be green (or absent).
//! 4. The [`NativeGuard`] re-reads main and decides: fresh head (or, for a
//!    file-disjoint `same_files` merge, a head whose base tip is still the
//!    one compared), and while main is red only a change that passes every
//!    failing check, unless a person overrode the episode. A `same_files`
//!    head behind main merges only while main is clear or overrode: its
//!    passing checks prove nothing about the merged result.
//! 5. The forge merges only that head; a head that moved since is refused
//!    by the forge itself.
//!
//! Standing approval (firstmate's per-repo yolo posture) is kept here too,
//! as [`kinds::STANDING_APPROVAL`] events.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quark_core::verify::{Change, Verdict, VerifyPipeline};
use quark_core::{CoreError, EventId, EventLog, HostId, NewEvent, ProjectId, Result, Seq, TaskId};
use serde::{Deserialize, Serialize};

use crate::forge::{parse_pull_url, Forge, MergeMethod, PullHead, PullState};
use crate::guard::{NativeGuard, Target};
use crate::health::{classify, HealthState};
use crate::kinds;
use crate::pipeline::{forge_remote, NativePipeline, PipelineTarget, ReplayConflict, RepoGates};
use crate::rules::Reason;

/// When a merge re-checks a finished pull request whose base has moved on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeRecheck {
    /// Rebase onto the base's newest commit, push it, and wait for its
    /// checks: the default.
    #[default]
    Always,
    /// Merge on the checks the head already passed when the base changed
    /// no file the pull request changes and the trial merge is clean;
    /// otherwise rebase and re-check as [`MergeRecheck::Always`].
    SameFiles,
}

/// The files left out of the `same_files` comparison by default.
pub fn default_recheck_exempt() -> Vec<String> {
    vec!["CHANGELOG.md".to_string()]
}

/// One merge to attempt.
#[derive(Debug, Clone)]
pub struct LandRequest {
    pub project: ProjectId,
    /// The task that opened the pull request; `None` for one no task owns
    /// (the coordinator opened it itself). Its merge is recorded with no
    /// task, which wakes the coordinator all the same.
    pub task: Option<TaskId>,
    /// The GitHub pull request URL.
    pub pull_request: String,
    /// `None` picks the first method the repository allows, preferring
    /// squash (see [`MergeMethod::pick`]).
    pub method: Option<MergeMethod>,
    /// A clone of the repo; never changed.
    pub checkout: PathBuf,
    /// The repo name the gates config is keyed by.
    pub repo_name: String,
    pub gates: RepoGates,
    /// Where the gates run and leave their logs.
    pub scratch: PathBuf,
    /// When to re-check before merging.
    pub recheck: MergeRecheck,
    /// Files left out of the `same_files` file comparison.
    pub recheck_exempt: Vec<String>,
    /// The head the caller decided to merge. When the pull request
    /// is on a different head, the merge waits instead of
    /// verifying and merging a head nobody decided on.
    pub expected_head: Option<String>,
}

impl Default for LandRequest {
    fn default() -> Self {
        Self {
            project: ProjectId::new(String::new()),
            task: None,
            pull_request: String::new(),
            method: None,
            checkout: PathBuf::new(),
            repo_name: String::new(),
            gates: RepoGates::default(),
            scratch: PathBuf::new(),
            recheck: MergeRecheck::default(),
            recheck_exempt: default_recheck_exempt(),
            expected_head: None,
        }
    }
}

/// The task name a [`LandRequest`] with no task is verified under.
pub const COORDINATOR_CHANGE: &str = "coordinator";

/// Why a merge attempt ended without merging, in typed form, so
/// callers do not guess from the reason's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalCause {
    /// Refused for good, for the reason given.
    Refused,
    /// The head was rebased and pushed; the new head (in the payload)
    /// waits for its checks.
    RebasedWaiting(String),
    /// The head was rebased and pushed, but the gates did not pass on
    /// the new head: a refusal, not a wait. Carries the failed
    /// stages' summaries.
    RebasedGatesFailed(Vec<String>),
    /// The pull request's own checks are still running.
    ChecksRunning,
    /// A check was cancelled before it finished.
    CheckCancelled,
    /// The base branch is failing.
    MainFailing,
    /// GitHub did not answer.
    ForgeUnavailable,
    /// The base branch moved while the gates ran.
    MainMoved,
    /// The pull request moved to a different head than the one the
    /// merge was decided on: wait, and re-decide on the new head.
    HeadMoved,
    /// The head does not rebase cleanly onto the base branch.
    Conflict,
    /// The pull request's own checks failed. Carries their names.
    ChecksFailed(Vec<String>),
    /// The repository does not allow the merge method that would be used.
    MethodNotAllowed,
    /// The gates did not pass on the head that would merge. Carries
    /// the failed stages' summaries.
    GatesFailed(Vec<String>),
}

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Merged {
        head: String,
    },
    /// The forge already reports it merged; nothing was run.
    AlreadyMerged,
    /// A rule refused it, with the reason a person reads.
    Refused {
        reason: String,
        /// The same merge can go through later with no one acting on the
        /// pull request: its rebased head was pushed and waits for checks,
        /// its checks are still running, main moved while the gates ran, or
        /// a forge read failed. Whoever merges unasked tries again; anything
        /// else stays refused until its worker or a person acts.
        retry: bool,
        cause: RefusalCause,
    },
}

/// An attempt's outcome, with the gates' verdict when they ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub verdict: Option<Verdict>,
    pub outcome: Outcome,
}

impl Landing {
    fn refused(verdict: Option<Verdict>, reason: impl Into<String>, cause: RefusalCause) -> Self {
        Self {
            verdict,
            outcome: Outcome::Refused {
                reason: reason.into(),
                retry: false,
                cause,
            },
        }
    }

    /// Refused for now: `retry` of [`Outcome::Refused`].
    fn waiting(verdict: Option<Verdict>, reason: impl Into<String>, cause: RefusalCause) -> Self {
        Self {
            verdict,
            outcome: Outcome::Refused {
                reason: reason.into(),
                retry: true,
                cause,
            },
        }
    }
}

/// Payload of a [`kinds::STRANDED`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stranded {
    pub pull_request: String,
    /// The branch it merged into.
    pub base: String,
    /// The repository's default branch, which its change never reached.
    pub default_branch: String,
}

/// Payload of a [`kinds::MERGE_HELD`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeHeld {
    pub pull_request: String,
    /// Why the automatic merge waited, or what the merge left behind.
    pub reason: String,
}

/// Payload of a [`kinds::BASE_CLOSED`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseClosed {
    /// The stacked pull request, still open.
    pub pull_request: String,
    /// Its base branch.
    pub base: String,
    /// The base branch's own pull request, closed without merging.
    pub below: String,
    /// The repository's default branch.
    pub default_branch: String,
}

/// Payload of a [`kinds::MERGED`] event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merged {
    pub pull_request: String,
    pub repo: String,
    pub head: String,
    /// The default when [`Merged::outside`]: the forge does not say.
    pub method: MergeMethod,
    /// Merged on the forge, not by this guarded merge (a person pressed
    /// merge, or the worker merged its own pull request).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
    /// The branch it merged into; absent in records from before it was
    /// kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Why the merge took the way it did, in plain words: which way was
    /// taken and why (a `same_files` merge on the checks it had, or a
    /// re-check because both sides changed a file). Absent for merges
    /// recorded before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Payload of a [`kinds::STANDING_APPROVAL`] event: whether green pull
/// requests for `repo` merge without asking a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingApproval {
    pub repo: String,
    pub on: bool,
}

/// What a `same_files` attempt ended in.
enum SameFilesOutcome {
    /// The merge is decided: merged, or refused on the head as it is.
    Done(Landing),
    /// Bring the head up to date and check again, as `always` does.
    /// The note says why, when there is a reason worth naming.
    Fallback(Option<String>),
}

/// The native guarded merge. One per daemon: its guard keeps red-main
/// episodes, restored from the log on first use.
pub struct GuardedMerge {
    forge: Arc<dyn Forge>,
    log: Arc<dyn EventLog>,
    host: HostId,
    guard: NativeGuard,
    restored: tokio::sync::OnceCell<()>,
    /// The guard's target is per Project, so one Project's merges take
    /// turns from setting it to merging. The gates run outside the turn.
    turns: Mutex<HashMap<ProjectId, Arc<tokio::sync::Mutex<()>>>>,
    /// How long a pushed rebase may take to show as the pull request's head.
    settle: Duration,
    /// Records each rebase before it is pushed (see
    /// [`crate::pipeline::PipelineTarget::on_rebased`]).
    rebased_recorder: Option<Arc<dyn crate::pipeline::RebasedRecorder>>,
}

/// GitHub shows a force-pushed head within a few seconds.
const SETTLE: Duration = Duration::from_secs(15);

impl GuardedMerge {
    pub fn new(forge: Arc<dyn Forge>, log: Arc<dyn EventLog>, host: HostId) -> Self {
        Self {
            guard: NativeGuard::new(forge.clone(), log.clone(), host.clone()),
            forge,
            log,
            host,
            restored: tokio::sync::OnceCell::new(),
            turns: Mutex::default(),
            settle: SETTLE,
            rebased_recorder: None,
        }
    }

    /// Records each pushed rebase before the push, so the fact survives
    /// a restart and a worktree still on the old head is not held.
    pub fn with_rebased_recorder(
        mut self,
        recorder: Arc<dyn crate::pipeline::RebasedRecorder>,
    ) -> Self {
        self.rebased_recorder = Some(recorder);
        self
    }

    /// Wait at most `settle` for a pushed rebase to reach the forge.
    pub fn settle_within(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// Pause `pause` before the guard reads the forge again after a failed
    /// read (see [`NativeGuard::read_pause`]).
    pub fn read_pause(mut self, pause: Duration) -> Self {
        self.guard = self.guard.read_pause(pause);
        self
    }

    /// Re-read main at most every `interval` while a red-main question is
    /// open (see [`NativeGuard::refresh_within`]).
    pub fn refresh_within(mut self, interval: Duration) -> Self {
        self.guard = self.guard.refresh_within(interval);
        self
    }

    /// How long a cached check list with no decisive run of the
    /// walked check may be used before it is read again.
    pub fn cache_within(mut self, age: Duration) -> Self {
        self.guard = self.guard.cache_within(age);
        self
    }

    /// Whether the forge reports `head` as pull request `number`'s head
    /// within [`Self::settle`].
    async fn settled(&self, repo: &str, number: u64, head: &str) -> Result<bool> {
        let deadline = tokio::time::Instant::now() + self.settle;
        loop {
            if self.forge.pull_request(repo, number).await?.sha == head {
                return Ok(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    pub fn guard(&self) -> &NativeGuard {
        &self.guard
    }

    /// Whether `repo`/`branch` may be merged into without a full merge
    /// try: its newest checks pass, or a person overrode the red-main
    /// guardrail for the open episode. Reads only the base branch's tip
    /// and checks (through the guard, so the episode and override are
    /// the ones a merge would see); a base that cannot be read counts
    /// as still failing. A head that itself turns the base green is not
    /// covered by this: it is decided by [`Self::land`] on its first
    /// try, which runs the gates and the guard's full decision.
    pub async fn base_clear(&self, project: &ProjectId, repo: &str, branch: &str) -> Result<bool> {
        self.restore().await?;
        Ok(matches!(
            self.guard.base_standing(project, repo, branch).await?,
            crate::rules::MainStatus::Clear | crate::rules::MainStatus::Overridden
        ))
    }

    /// Rebuild the guard from the log, once.
    pub async fn restore(&self) -> Result<()> {
        self.restored
            .get_or_try_init(|| self.guard.restore())
            .await
            .map(drop)
    }

    fn turn(&self, project: &ProjectId) -> Arc<tokio::sync::Mutex<()>> {
        self.turns
            .lock()
            .unwrap()
            .entry(project.clone())
            .or_default()
            .clone()
    }

    /// Attempt one merge. A rule's refusal is an [`Outcome::Refused`]; an
    /// `Err` is a read or write that failed.
    pub async fn land(&self, req: &LandRequest) -> Result<Landing> {
        self.restore().await?;
        let (repo, number) = parse_pull_url(&req.pull_request)?;
        let pull = self.forge.pull_request(&repo, number).await?;
        match pull.state {
            PullState::Open => {}
            PullState::Merged => {
                return Ok(Landing {
                    verdict: None,
                    outcome: Outcome::AlreadyMerged,
                })
            }
            PullState::Closed => {
                return Ok(Landing::refused(
                    None,
                    "it was closed without merging",
                    RefusalCause::Refused,
                ))
            }
        }
        if let Some(expected) = &req.expected_head {
            if pull.sha != *expected {
                return Ok(Landing::waiting(
                    None,
                    format!(
                        "the head moved from {expected} to {}: re-decide on the new head",
                        pull.sha
                    ),
                    RefusalCause::HeadMoved,
                ));
            }
        }
        // Pick the method before rebasing, so a merge the repository would
        // refuse pushes nothing. If its settings cannot be read, the request
        // (or squash) is tried and the forge has the last word.
        let method = match self.forge.merge_methods(&repo).await {
            Ok(allowed) => match MergeMethod::pick(req.method, &allowed) {
                Ok(m) => m,
                Err(reason) => {
                    return Ok(Landing::refused(
                        None,
                        reason,
                        RefusalCause::MethodNotAllowed,
                    ))
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, repo, "could not read allowed merge methods");
                req.method.unwrap_or_default()
            }
        };
        let mut change = Change {
            project: req.project.clone(),
            // A pull request no task owns is verified under the
            // coordinator's name; only the guard's records and the scratch
            // directory carry it.
            task: req
                .task
                .clone()
                .unwrap_or_else(|| TaskId::new(COORDINATOR_CHANGE)),
            pull_request: Some(req.pull_request.clone()),
            branch: pull.branch.clone(),
            head: pull.sha.clone(),
        };

        // `same_files`: a head behind its base may merge on the checks it
        // already passed, when main changed no file it changes. Anything
        // else falls through to the rebase below, as `always` does, and
        // the reason for the new round is kept for the message that ends
        // this attempt, not lost with it.
        let mut recheck_note: Option<String> = None;
        if req.recheck == MergeRecheck::SameFiles {
            match self.try_same_files(req, &pull, &change, method).await? {
                SameFilesOutcome::Done(landing) => return Ok(landing),
                SameFilesOutcome::Fallback(note) => {
                    if let Some(note) = &note {
                        tracing::info!(pr = %req.pull_request, "{note}");
                    }
                    recheck_note = note;
                }
            }
        }
        // The reason, when this attempt ends on a rebase, goes in the
        // message the task is told, not only in the log.
        let with_note = |reason: String| match &recheck_note {
            Some(note) => format!("{note}; {reason}"),
            None => reason,
        };

        // Rules 1 and 2: rebase onto the current tip and verify that head.
        let tip = self.forge.branch_tip(&repo, &pull.base).await?;
        let pipeline = NativePipeline::new(&req.scratch);
        pipeline.set_target(
            req.project.clone(),
            PipelineTarget {
                checkout: req.checkout.clone(),
                remote: forge_remote(&req.checkout, &repo).await,
                repo_name: req.repo_name.clone(),
                base: pull.base.clone(),
                tip: Some(tip),
                gates: req.gates.clone(),
                push_rebased: true,
                on_replay_conflict: match method {
                    MergeMethod::Rebase => ReplayConflict::Squash,
                    _ => ReplayConflict::Merge,
                },
                on_rebased: self.rebased_recorder.clone(),
            },
        );
        let verdict = pipeline.rebase_and_reverify(&change).await?;
        if let Some(c) = &verdict.conflict {
            let reason = format!("it does not rebase cleanly onto {}: {c}", pull.base);
            return Ok(Landing::refused(
                Some(verdict),
                with_note(reason),
                RefusalCause::Conflict,
            ));
        }
        if verdict.head != change.head {
            // With no checks on the old head there are none to wait for on
            // the rebased one: merge it once the forge shows it.
            let unchecked = verdict.passed() && {
                let (runs, statuses) = self.forge.checks(&repo, &change.head).await?;
                classify(&change.head, &runs, &statuses).state == HealthState::None
            };
            if unchecked && self.settled(&repo, number, &verdict.head).await? {
                change.head = verdict.head.clone();
            }
        }
        if verdict.head != change.head {
            let passed = verdict.passed();
            let reason = with_note(format!(
                "{} did not contain {}'s tip, so it was rebased and pushed as {}; {}",
                short(&change.head),
                pull.base,
                short(&verdict.head),
                if passed {
                    "the gates passed on it, so merge again once its checks pass"
                } else {
                    "the gates did not pass on it"
                }
            ));
            let new_head = verdict.head.clone();
            let failed: Vec<String> = verdict
                .stages
                .iter()
                .filter(|s| !s.passed)
                .map(|s| s.summary.clone())
                .collect();
            return Ok(if passed {
                Landing::waiting(
                    Some(verdict),
                    reason,
                    RefusalCause::RebasedWaiting(new_head),
                )
            } else {
                Landing::refused(
                    Some(verdict),
                    reason,
                    RefusalCause::RebasedGatesFailed(failed),
                )
            });
        }
        if !verdict.passed() {
            let failed: Vec<&str> = verdict
                .stages
                .iter()
                .filter(|s| !s.passed)
                .map(|s| s.summary.as_str())
                .collect();
            let reason = format!(
                "the gates did not pass on {}: {}",
                short(&verdict.head),
                failed.join("; ")
            );
            let failed: Vec<String> = failed.iter().map(|s| s.to_string()).collect();
            return Ok(Landing::refused(
                Some(verdict),
                reason,
                RefusalCause::GatesFailed(failed),
            ));
        }

        // Rule 3: the pull request's own checks.
        let (runs, statuses) = self.forge.checks(&repo, &change.head).await?;
        let own = classify(&change.head, &runs, &statuses);
        match own.state {
            HealthState::Red => {
                let reason = format!("its checks failed: {}", own.red.join(", "));
                return Ok(Landing::refused(
                    Some(verdict),
                    reason,
                    RefusalCause::ChecksFailed(own.red.clone()),
                ));
            }
            HealthState::Pending => {
                return Ok(Landing::waiting(
                    Some(verdict),
                    "its checks are still running",
                    RefusalCause::ChecksRunning,
                ))
            }
            HealthState::Cancelled => {
                return Ok(Landing::waiting(
                    Some(verdict),
                    format!(
                        "a check was cancelled before it finished ({}): it says nothing \
                         about the change, so the merge waits for the check to run again",
                        own.cancelled.join(", ")
                    ),
                    RefusalCause::CheckCancelled,
                ))
            }
            HealthState::Green | HealthState::None => {}
        }

        // Rules 4 and 5: the guard re-reads main, then the forge merges
        // exactly the verified head.
        let turn = self.turn(&req.project);
        let _turn = turn.lock().await;
        self.guard.set_target(
            req.project.clone(),
            Target {
                repo: repo.clone(),
                branch: pull.base.clone(),
            },
        );
        let decision = self.guard.decide(&change, &verdict).await?;
        if !decision.allow {
            // A red main asks a person once per episode whether to override.
            if let Some(ep) = self.guard.episode(&req.project) {
                if ep.decision.is_none() {
                    self.guard
                        .decision_filed(&req.project, &NativeGuard::decision_id(&ep))
                        .await?;
                }
            }
            return Ok(match decision.reason {
                Reason::StaleHead => {
                    Landing::waiting(Some(verdict), decision.message, RefusalCause::MainMoved)
                }
                Reason::HeadUnreadable | Reason::MainUnknown => Landing::waiting(
                    Some(verdict),
                    decision.message,
                    RefusalCause::ForgeUnavailable,
                ),
                Reason::MainRed => {
                    Landing::refused(Some(verdict), decision.message, RefusalCause::MainFailing)
                }
                _ => Landing::refused(Some(verdict), decision.message, RefusalCause::Refused),
            });
        }
        self.merge_and_record(
            req,
            &repo,
            number,
            &change,
            &pull.base,
            method,
            &verdict,
            recheck_note,
        )
        .await
    }

    /// The forge merges exactly `change.head`, and the merge is recorded.
    /// A head that moved since is refused by the forge itself.
    #[allow(clippy::too_many_arguments)]
    async fn merge_and_record(
        &self,
        req: &LandRequest,
        repo: &str,
        number: u64,
        change: &Change,
        base: &str,
        method: MergeMethod,
        verdict: &Verdict,
        note: Option<String>,
    ) -> Result<Landing> {
        if let Some(note) = &note {
            tracing::info!(pr = %req.pull_request, "{note}");
        }
        self.forge.merge(repo, number, &change.head, method).await?;
        let merged = Merged {
            pull_request: req.pull_request.clone(),
            repo: repo.to_string(),
            head: change.head.clone(),
            method,
            outside: false,
            base: Some(base.to_string()),
            note,
        };
        let event = NewEvent::typed(
            self.host.clone(),
            req.project.clone(),
            req.task.clone(),
            kinds::MERGED,
            &merged,
        )?;
        if let Err(e) = self.log.append(event).await {
            // The merge happened; losing its record must not report it failed.
            tracing::warn!(error = %e, "could not record a merge");
        }
        Ok(Landing {
            verdict: Some(verdict.clone()),
            outcome: Outcome::Merged {
                head: change.head.clone(),
            },
        })
    }

    /// A `same_files` merge: compare the files first, then try the merge,
    /// then run the gates on the head brought up to date with the tip
    /// (in scratch, without pushing). Disjoint and clean and passing
    /// merges the original head on its own checks; everything else falls
    /// back to the rebase in [`Self::land`].
    async fn try_same_files(
        &self,
        req: &LandRequest,
        pull: &PullHead,
        change: &Change,
        method: MergeMethod,
    ) -> Result<SameFilesOutcome> {
        let (repo, number) = parse_pull_url(&req.pull_request)?;
        // An unreadable main is an error, as in `always`.
        let tip = self.forge.branch_tip(&repo, &pull.base).await?;
        if tip == change.head {
            return Ok(SameFilesOutcome::Fallback(None));
        }
        let unreadable = || {
            SameFilesOutcome::Fallback(Some(
                "checked again: the files main and this pull request changed could not \
                 be read, so it was brought up to date"
                    .to_string(),
            ))
        };
        let pipeline = NativePipeline::new(&req.scratch);
        pipeline.set_target(
            req.project.clone(),
            PipelineTarget {
                checkout: req.checkout.clone(),
                remote: forge_remote(&req.checkout, &repo).await,
                repo_name: req.repo_name.clone(),
                base: pull.base.clone(),
                tip: Some(tip.clone()),
                gates: req.gates.clone(),
                push_rebased: false,
                // A rebase merge replays the head's own commits, so a head
                // that needs settling cannot merge as it is.
                on_replay_conflict: match method {
                    MergeMethod::Rebase => ReplayConflict::Report,
                    _ => ReplayConflict::Merge,
                },
                on_rebased: None,
            },
        );
        // The pipeline's fetch, with its time limit and no prompts: a
        // hanging fetch fails the comparison instead of blocking merges.
        if pipeline
            .fetch_target(&req.project, &pull.branch)
            .await
            .is_err()
        {
            return Ok(unreadable());
        }
        let Ok(base) = git_out(&req.checkout, &["merge-base", &tip, &change.head]).await else {
            return Ok(unreadable());
        };
        if base == tip {
            return Ok(SameFilesOutcome::Fallback(None));
        }
        let (Ok(pr_diff), Ok(main_diff)) = (
            git_bytes(
                &req.checkout,
                &["diff", "--name-status", "-z", "-M", &base, &change.head],
            )
            .await,
            git_bytes(
                &req.checkout,
                &["diff", "--name-status", "-z", "-M", &base, &tip],
            )
            .await,
        ) else {
            return Ok(unreadable());
        };
        let (pr_files, main_files) = (changed_files_z(&pr_diff), changed_files_z(&main_diff));
        let mut common: Vec<String> = pr_files
            .iter()
            .filter(|f| main_files.contains(f))
            .cloned()
            .collect();
        common.sort();
        common.dedup();
        let in_common: Vec<&String> = common
            .iter()
            .filter(|f| !is_recheck_exempt(f, &req.recheck_exempt))
            .collect();
        if !in_common.is_empty() {
            return Ok(SameFilesOutcome::Fallback(Some(format!(
                "checked again: both changed {}",
                in_common
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))));
        }
        // Only exempt files (or none) are in common: they do not count
        // when the trial merge onto the newest tip is clean.
        match quark_worktree::checks::trial_merge(&req.checkout, &change.head, &tip).await {
            Err(_) => return Ok(unreadable()),
            Ok(None) => return Ok(unreadable()),
            Ok(Some(trial)) if !trial.conflicts.is_empty() => {
                return Ok(SameFilesOutcome::Fallback(Some(
                    "checked again: merging onto main's newest commit does not merge cleanly, \
                     so it was brought up to date"
                        .to_string(),
                )));
            }
            Ok(Some(_)) => {}
        }
        // Gates on the result of bringing the head up to date with the tip,
        // in scratch and without pushing: a gate that fails only on the
        // merged result must not merge, and one that failed only because
        // the head was old never gets here.
        let trial_verdict = pipeline.rebase_and_reverify(change).await?;
        if let Some(c) = &trial_verdict.conflict {
            return Ok(SameFilesOutcome::Fallback(Some(format!(
                "checked again: bringing the head up to date does not merge cleanly ({c}), \
                 so it was brought up to date"
            ))));
        }
        if trial_verdict.head == change.head {
            return Ok(SameFilesOutcome::Fallback(None));
        }
        if !trial_verdict.passed() {
            let failed: Vec<String> = trial_verdict
                .stages
                .iter()
                .filter(|s| !s.passed)
                .map(|s| s.summary.clone())
                .collect();
            let (trial_head, merged_head) = (trial_verdict.head.clone(), change.head.clone());
            return Ok(SameFilesOutcome::Done(Landing::refused(
                Some(trial_verdict),
                format!(
                    "the gates did not pass on the head brought up to date with {} \
                     ({}): {}; the head {} was not merged",
                    pull.base,
                    short(&trial_head),
                    failed.join("; "),
                    short(&merged_head)
                ),
                RefusalCause::RebasedGatesFailed(failed),
            )));
        }
        // Rule 3, on the head that merges: a check that ran green on an
        // older head never counts for a newer one, and this head is it.
        let (runs, statuses) = self.forge.checks(&repo, &change.head).await?;
        match classify(&change.head, &runs, &statuses).state {
            HealthState::Red => {
                let own = classify(&change.head, &runs, &statuses);
                return Ok(SameFilesOutcome::Done(Landing::refused(
                    Some(trial_verdict),
                    format!("its checks failed: {}", own.red.join(", ")),
                    RefusalCause::ChecksFailed(own.red.clone()),
                )));
            }
            HealthState::Pending => {
                return Ok(SameFilesOutcome::Done(Landing::waiting(
                    Some(trial_verdict),
                    "its checks are still running",
                    RefusalCause::ChecksRunning,
                )));
            }
            HealthState::Cancelled => {
                let own = classify(&change.head, &runs, &statuses);
                return Ok(SameFilesOutcome::Done(Landing::waiting(
                    Some(trial_verdict),
                    format!(
                        "a check was cancelled before it finished ({}): it says nothing \
                         about the change, so the merge waits for the check to run again",
                        own.cancelled.join(", ")
                    ),
                    RefusalCause::CheckCancelled,
                )));
            }
            HealthState::Green | HealthState::None => {}
        }
        let note = if common.is_empty() {
            format!(
                "merged on the checks it had: main changed no file this pull request changes; \
                 gates ran on {} (the head brought up to date with main), {} was merged",
                short(&trial_verdict.head),
                short(&change.head)
            )
        } else {
            format!(
                "merged on the checks it had: main changed no file this pull request changes \
                 besides the left-out {}; gates ran on {} (the head brought up to date with \
                 main), {} was merged",
                common.join(", "),
                short(&trial_verdict.head),
                short(&change.head)
            )
        };
        // Rules 4 and 5, with the freshness rule replaced by the comparison
        // above: the guard re-reads main, and a newer tip than the one
        // compared refuses the merge.
        let turn = self.turn(&req.project);
        let _turn = turn.lock().await;
        self.guard.set_target(
            req.project.clone(),
            Target {
                repo: repo.clone(),
                branch: pull.base.clone(),
            },
        );
        let decision = self
            .guard
            .decide_disjoint(change, &trial_verdict, &tip)
            .await?;
        if !decision.allow {
            if let Some(ep) = self.guard.episode(&req.project) {
                if ep.decision.is_none() {
                    self.guard
                        .decision_filed(&req.project, &NativeGuard::decision_id(&ep))
                        .await?;
                }
            }
            return Ok(match decision.reason {
                // Main moved under the gates, or the forge did not answer:
                // neither says anything about the change.
                Reason::StaleHead => SameFilesOutcome::Done(Landing::waiting(
                    Some(trial_verdict),
                    decision.message,
                    RefusalCause::MainMoved,
                )),
                Reason::HeadUnreadable => SameFilesOutcome::Done(Landing::waiting(
                    Some(trial_verdict),
                    decision.message,
                    RefusalCause::ForgeUnavailable,
                )),
                // Main is red or unreadable: a behind head's passing checks
                // prove nothing, so `always` decides instead.
                Reason::MainRed | Reason::MainUnknown => SameFilesOutcome::Fallback(Some(
                    "checked again: main is not clear, so it was brought up to date and \
                     checked again"
                        .to_string(),
                )),
                _ => SameFilesOutcome::Done(Landing::refused(
                    Some(trial_verdict),
                    decision.message,
                    RefusalCause::Refused,
                )),
            });
        }
        Ok(SameFilesOutcome::Done(
            self.merge_and_record(
                req,
                &repo,
                number,
                change,
                &pull.base,
                method,
                &trial_verdict,
                Some(note),
            )
            .await?,
        ))
    }

    /// Record a merge that happened on the forge, outside [`Self::land`],
    /// so whoever waits on [`kinds::MERGED`] hears of it. `task` is `None`
    /// for a pull request no task opened (the coordinator opened it itself).
    /// Returns false, recording nothing, when the forge does not report it
    /// merged.
    pub async fn record_outside(
        &self,
        project: &ProjectId,
        task: Option<&TaskId>,
        pull_request: &str,
    ) -> Result<bool> {
        let (repo, number) = parse_pull_url(pull_request)?;
        let pull = self.forge.pull_request(&repo, number).await?;
        if pull.state != PullState::Merged {
            return Ok(false);
        }
        let merged = Merged {
            pull_request: pull_request.to_string(),
            repo,
            head: pull.sha,
            method: MergeMethod::default(),
            outside: true,
            base: Some(pull.base.clone()),
            note: None,
        };
        let mut event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            task.cloned(),
            kinds::MERGED,
            &merged,
        )?;
        // One record per merge, however often it is reported: a task with
        // several pull requests hears of each merge while the rest are open.
        event.id = EventId(uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!(
                "quark-verify/merged-outside\0{}\0{}\0{pull_request}",
                project.0,
                task.map(|t| t.0.as_str()).unwrap_or("")
            )
            .as_bytes(),
        ));
        self.log.append(event).await?;
        Ok(true)
    }

    /// Whether every one of `pull_requests` is merged or closed on the
    /// forge: none is still open. One that does not exist is not open.
    pub async fn all_closed(&self, pull_requests: &[String]) -> Result<bool> {
        for url in pull_requests {
            let (repo, number) = parse_pull_url(url)?;
            match self.forge.pull_request(&repo, number).await {
                Ok(p) if p.state == PullState::Open => return Ok(false),
                Ok(_) | Err(CoreError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Record that `pull_request` merged into a branch other than the
    /// default and its change will not reach the default branch, so whoever
    /// waited on its merge hears it did not land.
    pub async fn record_stranded(
        &self,
        project: &ProjectId,
        task: Option<&TaskId>,
        stranded: &Stranded,
    ) -> Result<()> {
        let event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            task.cloned(),
            kinds::STRANDED,
            stranded,
        )?;
        self.log.append(event).await?;
        Ok(())
    }

    /// Record that an automatic merge of `pull_request` was held, or landed
    /// with leftovers, which wakes the coordinator with `reason`.
    pub async fn record_merge_held(
        &self,
        project: &ProjectId,
        task: Option<&TaskId>,
        pull_request: &str,
        reason: &str,
    ) -> Result<()> {
        let event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            task.cloned(),
            kinds::MERGE_HELD,
            &MergeHeld {
                pull_request: pull_request.to_string(),
                reason: reason.to_string(),
            },
        )?;
        self.log.append(event).await?;
        Ok(())
    }

    /// As [`Self::record_merge_held`], for a pull request that merged with
    /// work left. One record per reason, however often it is reported, so
    /// a repeat with nothing new in it does not wake the coordinator.
    pub async fn record_merge_left(
        &self,
        project: &ProjectId,
        task: &TaskId,
        pull_request: &str,
        reason: &str,
    ) -> Result<()> {
        let mut event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            Some(task.clone()),
            kinds::MERGE_HELD,
            &MergeHeld {
                pull_request: pull_request.to_string(),
                reason: reason.to_string(),
            },
        )?;
        event.id = EventId(uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!(
                "quark-verify/merge-left\0{}\0{}\0{pull_request}\0{reason}",
                project.0, task.0
            )
            .as_bytes(),
        ));
        self.log.append(event).await?;
        Ok(())
    }

    /// Record that `closed.pull_request`'s base was abandoned, which wakes
    /// the coordinator. Quark does not retarget it: the branch still holds
    /// the closed pull request's commits.
    pub async fn record_base_closed(
        &self,
        project: &ProjectId,
        task: Option<&TaskId>,
        closed: &BaseClosed,
    ) -> Result<()> {
        let event = NewEvent::typed(
            self.host.clone(),
            project.clone(),
            task.cloned(),
            kinds::BASE_CLOSED,
            closed,
        )?;
        self.log.append(event).await?;
        Ok(())
    }

    /// Record standing approval for each of `repos` in `project`.
    pub async fn set_standing_approval(
        &self,
        project: &ProjectId,
        repos: &[String],
        on: bool,
    ) -> Result<()> {
        for repo in repos {
            let event = NewEvent::typed(
                self.host.clone(),
                project.clone(),
                None,
                kinds::STANDING_APPROVAL,
                &StandingApproval {
                    repo: repo.clone(),
                    on,
                },
            )?;
            self.log.append(event).await?;
        }
        Ok(())
    }

    /// Each repo of `project` with standing approval recorded, and whether
    /// it is on, read back from the log.
    pub async fn standing_approvals(&self, project: &ProjectId) -> Result<BTreeMap<String, bool>> {
        let mut out = BTreeMap::new();
        let mut after = Seq::ZERO;
        loop {
            let batch = self.log.read(after, 500).await?;
            let Some(last) = batch.last() else { break };
            after = last.seq;
            for e in batch
                .iter()
                .filter(|e| e.kind.as_str() == kinds::STANDING_APPROVAL && &e.project == project)
            {
                let a: StandingApproval = e.decode()?;
                out.insert(a.repo, a.on);
            }
        }
        Ok(out)
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// Whether `path` is left out of the `same_files` comparison: named in
/// `exempt` exactly, or by its file name (so `CHANGELOG.md` covers
/// `docs/CHANGELOG.md` too).
fn is_recheck_exempt(path: &str, exempt: &[String]) -> bool {
    exempt.iter().any(|e| {
        e == path
            || std::path::Path::new(path)
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == *e)
    })
}

/// Every path `git diff --name-status -z` names, both sides of a rename
/// or copy, so a file counts on either side under its old and its new
/// path. `-z` keeps names with special characters unquoted, so they match
/// the left-out list exactly as written.
fn changed_files_z(diff: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut fields = diff.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(status) = fields.next() {
        let status = String::from_utf8_lossy(status).into_owned();
        if status.starts_with('R') || status.starts_with('C') {
            for _ in 0..2 {
                if let Some(path) = fields.next() {
                    out.push(String::from_utf8_lossy(path).into_owned());
                }
            }
        } else if let Some(path) = fields.next() {
            out.push(String::from_utf8_lossy(path).into_owned());
        }
    }
    out
}

/// Run git in `dir`; its stdout on success, the first stderr line as an
/// error otherwise.
async fn git_out(dir: &std::path::Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git_bytes(dir, args).await?)
        .trim()
        .to_string())
}

/// Run git in `dir` and return its raw stdout on success, the first stderr
/// line as an error otherwise.
async fn git_bytes(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_COMMITTER_NAME", "quark")
        .env("GIT_COMMITTER_EMAIL", "quark@localhost")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| CoreError::Backend(format!("git: {e}")))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(CoreError::Backend(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            err.lines().next().unwrap_or("failed").trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::forge::{FakeForge, PullHead};
    use crate::health::CheckRun;
    use crate::pipeline::CheckGate;
    use quark_core::fake::MemoryEventLog;

    const URL: &str = "https://github.com/acme/app/pull/1";

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@x")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@x")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A bare origin with `main`, a clone of it, and branch `b` one commit
    /// ahead, pushed. The forge reports both green and the pull open.
    struct Repo {
        dir: tempfile::TempDir,
        origin: PathBuf,
        checkout: PathBuf,
        forge: Arc<FakeForge>,
        log: Arc<MemoryEventLog>,
        merge: GuardedMerge,
    }

    impl Repo {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let origin = dir.path().join("origin.git");
            let checkout = dir.path().join("app");
            git(
                dir.path(),
                &["init", "-q", "--bare", "-b", "main", "origin.git"],
            );
            git(dir.path(), &["clone", "-q", "origin.git", "app"]);
            git(&checkout, &["checkout", "-q", "-b", "main"]);
            commit(&checkout, "README");
            git(&checkout, &["push", "-q", "origin", "main"]);
            git(&checkout, &["checkout", "-q", "-b", "b"]);
            commit(&checkout, "feature");
            git(&checkout, &["push", "-q", "origin", "b"]);
            git(&checkout, &["checkout", "-q", "main"]);
            let forge = Arc::new(FakeForge::new());
            let log = Arc::new(MemoryEventLog::new());
            let merge = GuardedMerge::new(forge.clone(), log.clone(), "h".into())
                .read_pause(Duration::from_millis(1));
            let r = Self {
                dir,
                origin,
                checkout,
                forge,
                log,
                merge,
            };
            r.sync();
            r
        }

        fn origin_sha(&self, branch: &str) -> String {
            git(&self.origin, &["rev-parse", branch])
        }

        /// Point the forge at origin as it is now, all green.
        fn sync(&self) {
            let (main, head) = (self.origin_sha("main"), self.origin_sha("b"));
            self.forge.set_tip("acme/app", "main", &main);
            self.forge.set_checks(&main, vec![ci("success")], vec![]);
            self.forge.set_checks(&head, vec![ci("success")], vec![]);
            self.forge.set_behind(&main, &head, 0);
            self.forge.set_pull(
                "acme/app",
                1,
                PullHead {
                    sha: head,
                    branch: "b".into(),
                    base: "main".into(),
                    state: PullState::Open,
                },
            );
        }

        fn request(&self, check: &str) -> LandRequest {
            LandRequest {
                project: "p".into(),
                task: Some("t1".into()),
                pull_request: URL.into(),
                method: None,
                checkout: self.checkout.clone(),
                repo_name: "app".into(),
                gates: RepoGates {
                    checks: vec![CheckGate {
                        name: "test".into(),
                        run: check.into(),
                        timeout_s: Some(30),
                    }],
                    ..RepoGates::default()
                },
                scratch: self.dir.path().join("scratch"),
                recheck: MergeRecheck::default(),
                recheck_exempt: default_recheck_exempt(),
                expected_head: None,
            }
        }

        async fn land(&self, check: &str) -> Landing {
            self.merge.land(&self.request(check)).await.unwrap()
        }

        fn request_for(&self, url: &str, check: &str) -> LandRequest {
            let mut req = self.request(check);
            req.pull_request = url.to_string();
            req.recheck = MergeRecheck::SameFiles;
            req
        }

        async fn land_same_files(&self, check: &str) -> Landing {
            let req = self.request_for(URL, check);
            self.merge.land(&req).await.unwrap()
        }
    }

    /// Write `content` to `file` on the checkout's current branch and commit.
    fn commit_content(dir: &Path, file: &str, content: &str) -> String {
        std::fs::write(dir.join(file), content).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// Main moves on, changing `file`; the forge reports the new tip green
    /// and `head` behind it.
    fn main_moves(r: &Repo, file: &str, content: &str) -> (String, String) {
        let old = r.origin_sha("b");
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, file, content);
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        (old, main)
    }

    fn ci(conclusion: &str) -> CheckRun {
        CheckRun::new(1, "ci", "completed", Some(conclusion))
    }

    fn refusal(l: &Landing) -> &str {
        match &l.outcome {
            Outcome::Refused { reason, .. } => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Whether the refusal ends with no one acting.
    fn retried(l: &Landing) -> bool {
        match &l.outcome {
            Outcome::Refused { retry, .. } => *retry,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn merges_with_the_method_the_repository_allows() {
        // A rebase-only repository: squash and merge commits are off.
        let r = Repo::new();
        r.forge
            .set_merge_methods("acme/app", &[MergeMethod::Rebase]);
        let head = r.origin_sha("b");
        let l = r.land("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head: head.clone() });
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, head, MergeMethod::Rebase)]
        );
        let events = r.log.read(Seq::ZERO, 100).await.unwrap();
        let merged: Merged = events
            .iter()
            .find(|e| e.kind.as_str() == kinds::MERGED)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(merged.method, MergeMethod::Rebase);
    }

    #[tokio::test]
    async fn refuses_a_requested_method_the_repository_disallows() {
        let r = Repo::new();
        r.forge
            .set_merge_methods("acme/app", &[MergeMethod::Merge, MergeMethod::Rebase]);
        let mut req = r.request("test -f feature");
        req.method = Some(MergeMethod::Squash);
        let l = r.merge.land(&req).await.unwrap();
        let reason = refusal(&l);
        assert!(reason.contains("does not allow squash"), "{reason}");
        assert!(reason.contains("merge, rebase"), "{reason}");
        assert!(!retried(&l));
        // Refused before the gates ran, and nothing merged.
        assert!(l.verdict.is_none());
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn unreadable_settings_fall_back_to_squash() {
        let r = Repo::new();
        r.forge.fail_merge_methods(true);
        let head = r.origin_sha("b");
        let l = r.land("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head: head.clone() });
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, head, MergeMethod::Squash)]
        );
    }

    #[tokio::test]
    async fn merges_a_fresh_verified_green_head() {
        let r = Repo::new();
        let head = r.origin_sha("b");
        let l = r.land("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head: head.clone() });
        assert!(l.verdict.unwrap().passed());
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, head, MergeMethod::Squash)]
        );
        let events = r.log.read(Seq::ZERO, 100).await.unwrap();
        let merged: Merged = events
            .iter()
            .find(|e| e.kind.as_str() == kinds::MERGED)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(merged.pull_request, URL);
        // The gates logged into the scratch directory.
        let logs = crate::pipeline::logs_dir(&r.dir.path().join("scratch"));
        assert!(logs
            .join(crate::pipeline::check_log(&merged.head, "test"))
            .is_file());

        // Merged already: nothing runs again.
        let again = r.land("false").await;
        assert_eq!(
            (again.outcome, again.verdict),
            (Outcome::AlreadyMerged, None)
        );
    }

    #[tokio::test]
    async fn a_head_moved_since_the_decision_waits_before_verifying() {
        let r = Repo::new();
        let head = r.origin_sha("b");
        let mut req = r.request("test -f feature");
        req.expected_head = Some("0".repeat(40));
        let l = r.merge.land(&req).await.unwrap();
        match l.outcome {
            Outcome::Refused {
                reason,
                retry,
                cause,
            } => {
                assert!(retry, "a moved head re-decides on the next pass");
                assert_eq!(cause, RefusalCause::HeadMoved);
                assert!(reason.contains(&head), "{reason}");
            }
            other => panic!("expected a head-moved wait, got {other:?}"),
        }
        assert!(r.forge.merges().is_empty(), "nothing merged");
        // The same request at the real head merges.
        req.expected_head = Some(head);
        let l = r.merge.land(&req).await.unwrap();
        assert!(matches!(l.outcome, Outcome::Merged { .. }));
    }

    #[tokio::test]
    async fn refuses_failed_gates_and_unfinished_checks() {
        let r = Repo::new();
        let l = r.land("exit 4").await;
        assert!(refusal(&l).contains("test: failed (exit 4)"), "{l:?}");
        assert!(!retried(&l), "failed gates stay failed");
        assert!(!l.verdict.unwrap().passed());

        let head = r.origin_sha("b");
        r.forge.set_checks(
            &head,
            vec![CheckRun::new(1, "ci", "in_progress", None)],
            vec![],
        );
        let l = r.land("true").await;
        assert!(refusal(&l).contains("still running"));
        assert!(retried(&l), "running checks finish on their own");
        r.forge.set_checks(&head, vec![ci("failure")], vec![]);
        let l = r.land("true").await;
        assert!(refusal(&l).contains("its checks failed: ci"));
        assert!(!retried(&l), "failed checks need the worker");
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn a_stale_head_is_rebased_pushed_and_refused_until_rechecked() {
        let r = Repo::new();
        let old = r.origin_sha("b");
        // Main moves on.
        commit(&r.checkout, "other");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);

        let l = r.land("test -f feature && test -f other").await;
        let rebased = r.origin_sha("b");
        assert_ne!(rebased, old, "the rebased head was pushed");
        assert_eq!(git(&r.origin, &["merge-base", &main, &rebased]), main);
        let reason = refusal(&l);
        assert!(reason.contains("rebased and pushed"), "{reason}");
        assert!(reason.contains("gates passed"), "{reason}");
        assert!(retried(&l), "the rebased head merges once it is checked");
        assert_eq!(l.verdict.unwrap().head, rebased);
        assert!(r.forge.merges().is_empty());

        // The forge sees the rebased head and its checks pass: it merges.
        r.sync();
        let l = r.land("test -f feature && test -f other").await;
        assert_eq!(l.outcome, Outcome::Merged { head: rebased });
    }

    /// Main moves on past `b`, whose head has no checks: a repo without CI.
    fn main_moves_on_without_ci(r: &Repo) -> (String, String) {
        let old = r.origin_sha("b");
        r.forge.set_checks(&old, vec![], vec![]);
        commit(&r.checkout, "other");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![], vec![]);
        r.forge.set_behind(&main, &old, 1);
        (old, main)
    }

    #[tokio::test]
    async fn a_stale_head_without_checks_merges_once_the_forge_shows_its_rebase() {
        let r = Repo::new();
        let (old, main) = main_moves_on_without_ci(&r);
        // The forge shows the pushed rebase a moment later, still unchecked.
        let (forge, origin) = (r.forge.clone(), r.origin.clone());
        tokio::spawn(async move {
            loop {
                let head = git(&origin, &["rev-parse", "b"]);
                if head != old {
                    forge.set_checks(&head, vec![], vec![]);
                    forge.set_behind(&main, &head, 0);
                    let mut pull = forge.pull_request("acme/app", 1).await.unwrap();
                    pull.sha = head;
                    forge.set_pull("acme/app", 1, pull);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let l = r.land("test -f feature && test -f other").await;
        let rebased = r.origin_sha("b");
        assert_eq!(
            l.outcome,
            Outcome::Merged {
                head: rebased.clone()
            }
        );
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, rebased, MergeMethod::Squash)]
        );
    }

    #[tokio::test]
    async fn a_rebase_the_forge_never_shows_is_refused() {
        let mut r = Repo::new();
        r.merge = GuardedMerge::new(r.forge.clone(), r.log.clone(), "h".into())
            .settle_within(Duration::from_millis(100));
        main_moves_on_without_ci(&r);
        let l = r.land("true").await;
        assert!(refusal(&l).contains("rebased and pushed"), "{l:?}");
        assert!(r.forge.merges().is_empty());
    }

    /// Main moves on past `b` on the forge's copy of the repo, which the
    /// clone's `origin` never hears of. Returns that copy.
    fn main_moves_on_only_on_the_forge(r: &Repo) -> PathBuf {
        let root = r.dir.path();
        git(root, &["clone", "-q", "--bare", "origin.git", "forge.git"]);
        git(root, &["clone", "-q", "forge.git", "elsewhere"]);
        commit(&root.join("elsewhere"), "other");
        git(&root.join("elsewhere"), &["push", "-q", "origin", "main"]);
        let forge_git = root.join("forge.git");
        let main = git(&forge_git, &["rev-parse", "main"]);
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &r.origin_sha("b"), 1);
        forge_git
    }

    #[tokio::test]
    async fn a_clone_of_a_local_checkout_rebases_on_the_forges_remote() {
        let r = Repo::new();
        let old = r.origin_sha("b");
        let forge_git = main_moves_on_only_on_the_forge(&r);
        let url = "https://github.com/acme/app.git";
        git(&r.checkout, &["remote", "add", "github", url]);
        let rewrite = format!("url.{}.insteadOf", forge_git.display());
        git(&r.checkout, &["config", &rewrite, url]);

        let l = r.land("test -f other").await;
        assert!(refusal(&l).contains("rebased and pushed"), "{l:?}");
        let rebased = git(&forge_git, &["rev-parse", "b"]);
        assert_ne!(rebased, old);
        let main = git(&forge_git, &["rev-parse", "main"]);
        assert_eq!(git(&forge_git, &["merge-base", &main, &rebased]), main);
        assert_eq!(r.origin_sha("b"), old, "the local origin is left alone");
    }

    #[tokio::test]
    async fn a_clone_without_the_forges_tip_is_refused_with_that_reason() {
        let r = Repo::new();
        let old = r.origin_sha("b");
        main_moves_on_only_on_the_forge(&r);
        let l = r.land("true").await;
        assert!(
            refusal(&l).contains("does not have the forge's tip"),
            "{l:?}"
        );
        assert!(!retried(&l));
        assert_eq!(r.origin_sha("b"), old);
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn a_clone_that_cannot_fetch_the_forges_tip_fails_as_a_read() {
        let r = Repo::new();
        main_moves_on_only_on_the_forge(&r);
        let gone = r.dir.path().join("gone.git");
        git(
            &r.checkout,
            &["remote", "set-url", "origin", gone.to_str().unwrap()],
        );
        // Not a refusal: nothing was decided about the change.
        let e = r.merge.land(&r.request("true")).await.unwrap_err();
        let e = e.to_string();
        assert!(
            e.contains("could not fetch main and b from origin into"),
            "{e}"
        );
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn a_rebased_head_whose_gates_fail_is_refused_for_good() {
        let r = Repo::new();
        let old = r.origin_sha("b");
        commit(&r.checkout, "other");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        let l = r.land("exit 3").await;
        assert!(
            refusal(&l).contains("the gates did not pass on it"),
            "{l:?}"
        );
        assert!(!retried(&l));
    }

    #[tokio::test]
    async fn a_forge_that_cannot_compare_the_head_refuses_for_now_and_says_why() {
        let r = Repo::new();
        let (main, head) = (r.origin_sha("main"), r.origin_sha("b"));
        // A forge that reads main, but not how far the head is behind it.
        let stale = Arc::new(FakeForge::new());
        stale.set_tip("acme/app", "main", &main);
        stale.set_checks(&main, vec![ci("success")], vec![]);
        stale.set_checks(&head, vec![ci("success")], vec![]);
        stale.set_pull(
            "acme/app",
            1,
            r.forge.pull_request("acme/app", 1).await.unwrap(),
        );
        let merge = GuardedMerge::new(stale.clone(), r.log.clone(), "h".into())
            .read_pause(Duration::from_millis(1));
        let l = merge.land(&r.request("true")).await.unwrap();
        let reason = refusal(&l);
        assert!(
            reason.starts_with(&format!(
                "could not read whether {} contains main's tip: ",
                &head[..12]
            )),
            "{reason}"
        );
        assert!(retried(&l), "a failed read decides nothing");
        assert!(l.verdict.unwrap().passed());
        assert!(stale.merges().is_empty());

        // The forge answers again: the same head merges.
        stale.set_behind(&main, &head, 0);
        let l = merge.land(&r.request("true")).await.unwrap();
        assert_eq!(l.outcome, Outcome::Merged { head });
    }

    #[tokio::test]
    async fn while_main_is_red_only_a_change_that_fixes_it_merges() {
        let r = Repo::new();
        let (main, head) = (r.origin_sha("main"), r.origin_sha("b"));
        r.forge.set_checks(&main, vec![ci("failure")], vec![]);
        // Its own checks are absent: not red, but it does not fix main.
        r.forge.set_checks(&head, vec![], vec![]);
        let l = r.land("true").await;
        assert!(refusal(&l).starts_with("main is red"), "{l:?}");
        assert!(!retried(&l), "a red main waits for a person or a fix");
        assert!(r.merge.guard().episode(&"p".into()).is_some());

        r.forge.set_checks(&head, vec![ci("success")], vec![]);
        let l = r.land("true").await;
        assert_eq!(l.outcome, Outcome::Merged { head });
    }

    #[tokio::test]
    async fn a_red_main_asks_once_and_an_answer_overrides_it() {
        let r = Repo::new();
        let (main, head) = (r.origin_sha("main"), r.origin_sha("b"));
        r.forge.set_checks(&main, vec![ci("failure")], vec![]);
        r.forge.set_checks(&head, vec![], vec![]);
        let l = r.land("true").await;
        assert!(refusal(&l).starts_with("main is red"), "{l:?}");
        let decision = r
            .merge
            .guard()
            .episode(&"p".into())
            .and_then(|e| e.decision)
            .unwrap();
        assert!(decision.starts_with("red-main-"), "{decision}");
        // Refused again: still one decision.
        r.land("true").await;
        let again = r.merge.guard().episode(&"p".into()).unwrap().decision;
        assert_eq!(again.as_deref(), Some(decision.as_str()));

        // A daemon restart finds the Project's episode before any merge.
        let restarted = GuardedMerge::new(r.forge.clone(), r.log.clone(), "h".into());
        restarted.restore().await.unwrap();
        assert!(restarted.guard().episode(&"p".into()).is_some());
        assert!(!restarted.guard().is_answered(&decision));

        r.merge.guard().answer(&decision).await.unwrap();
        let l = r.land("true").await;
        assert_eq!(l.outcome, Outcome::Merged { head });
    }

    #[tokio::test]
    async fn refuses_closed_pulls_and_records_standing_approval() {
        let r = Repo::new();
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.state = PullState::Closed;
        r.forge.set_pull("acme/app", 1, pull);
        let l = r.land("true").await;
        assert!(refusal(&l).contains("closed"));
        assert!(!retried(&l));

        let p = ProjectId::from("p");
        let repos = vec!["app".to_string(), "lib".to_string()];
        r.merge
            .set_standing_approval(&p, &repos, true)
            .await
            .unwrap();
        r.merge
            .set_standing_approval(&p, &repos[1..], false)
            .await
            .unwrap();
        let approvals = r.merge.standing_approvals(&p).await.unwrap();
        assert_eq!(
            approvals.into_iter().collect::<Vec<_>>(),
            vec![("app".into(), true), ("lib".into(), false)]
        );
        assert!(r
            .merge
            .standing_approvals(&"other".into())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn an_outside_merge_is_recorded_once_and_a_stack_waits_for_its_open_ones() {
        let r = Repo::new();
        let p = ProjectId::from("p");
        let t = TaskId::from("t1");
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        let mut above = pull.clone();
        above.base = "b".into();
        r.forge.set_pull("acme/app", 2, above);
        pull.state = PullState::Merged;
        r.forge.set_pull("acme/app", 1, pull);
        assert!(r.merge.record_outside(&p, Some(&t), URL).await.unwrap());
        assert!(r.merge.record_outside(&p, Some(&t), URL).await.unwrap());
        let merged = r
            .log
            .read(Seq::ZERO, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.0 == kinds::MERGED)
            .count();
        assert_eq!(merged, 1);

        let top = "https://github.com/acme/app/pull/2".to_string();
        assert!(r.merge.all_closed(&[URL.to_string()]).await.unwrap());
        assert!(!r
            .merge
            .all_closed(&[URL.to_string(), top.clone()])
            .await
            .unwrap());
        assert!(r.merge.all_closed(&[]).await.unwrap());
        // One that does not exist holds nothing up; a failed read does.
        r.forge.set_no_pull("acme/app", 226);
        let stray = "https://github.com/acme/app/pull/226".to_string();
        assert!(r.merge.all_closed(&[stray]).await.unwrap());
        let unread = "https://github.com/acme/app/pull/3".to_string();
        assert!(r.merge.all_closed(&[unread]).await.is_err());
    }

    #[tokio::test]
    async fn the_same_work_left_by_a_merge_is_recorded_once() {
        let r = Repo::new();
        let (project, task) = (ProjectId::new("p"), TaskId::new("t"));
        for reason in ["1 left: a", "1 left: a", "1 left: b", "1 left: a"] {
            r.merge
                .record_merge_left(&project, &task, URL, reason)
                .await
                .unwrap();
        }
        let held = r
            .log
            .read(Seq::ZERO, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.0 == kinds::MERGE_HELD)
            .count();
        assert_eq!(held, 2);
    }

    #[tokio::test]
    async fn same_files_disjoint_merges_without_a_push() {
        let r = Repo::new();
        let (old, _main) = main_moves(&r, "other", "other");
        let l = r.land_same_files("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head: old.clone() });
        assert_eq!(r.origin_sha("b"), old, "the head was not pushed");
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, old.clone(), MergeMethod::Squash)]
        );
        let events = r.log.read(Seq::ZERO, 100).await.unwrap();
        let merged: Merged = events
            .iter()
            .find(|e| e.kind.as_str() == kinds::MERGED)
            .unwrap()
            .decode()
            .unwrap();
        let note = merged.note.unwrap();
        assert!(
            note.starts_with(
                "merged on the checks it had: main changed no file this pull request changes"
            ),
            "{note}"
        );
        assert!(note.contains("gates ran on"), "{note}");
        assert!(
            note.contains(&format!("{} was merged", &old[..12])),
            "{note}"
        );
        assert_ne!(
            note,
            "merged on the checks it had: main changed no file this pull request changes"
        );
    }

    #[tokio::test]
    async fn same_files_common_file_is_brought_up_to_date_and_checked_again() {
        let r = Repo::new();
        // A base file both sides change, on different lines.
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "shared.txt", "one\ntwo\nthree\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        git(&r.checkout, &["checkout", "-q", "-B", "b"]);
        commit_content(&r.checkout, "shared.txt", "ONE\ntwo\nthree\n");
        git(&r.checkout, &["push", "-q", "-f", "origin", "b"]);
        let old = r.origin_sha("b");
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.sha = old.clone();
        r.forge.set_pull("acme/app", 1, pull);
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "shared.txt", "one\ntwo\nTHREE\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        // The gate needs main's file too: it runs on the rebased head.
        let l = r.land_same_files("true").await;
        let rebased = r.origin_sha("b");
        assert_ne!(rebased, old, "the head was brought up to date");
        assert!(refusal(&l).contains("rebased and pushed"), "{l:?}");
        // The reason for the new round survives into the message the
        // task is told, not only into the log.
        assert!(
            refusal(&l).contains("checked again: both changed shared.txt"),
            "{l:?}"
        );
        assert!(l.verdict.unwrap().passed());
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn same_files_disjoint_head_does_not_fix_a_red_main() {
        let r = Repo::new();
        let (old, main) = main_moves(&r, "other", "other");
        // Main is red on `ci`; the disjoint head is green on `ci`, but it
        // does not contain main's newest commit, so that proves nothing.
        r.forge.set_checks(&main, vec![ci("failure")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        let l = r.land_same_files("test -f feature").await;
        assert!(r.forge.merges().is_empty());
        assert_ne!(r.origin_sha("b"), old, "it was brought up to date instead");
        let reason = refusal(&l);
        assert!(
            reason.contains("checked again: main is not clear"),
            "{reason}"
        );
        assert!(reason.contains("rebased and pushed"), "{reason}");
    }

    #[tokio::test]
    async fn same_files_gates_run_on_the_head_brought_up_to_date() {
        let r = Repo::new();
        let (old, _main) = main_moves(&r, "other", "other");
        // Passes on the old head, fails on the merged result (which has
        // main's file): the original head must not merge.
        let l = r
            .land_same_files("test -f feature && ! test -f other")
            .await;
        assert_eq!(r.origin_sha("b"), old, "nothing was pushed");
        assert!(r.forge.merges().is_empty());
        let reason = refusal(&l);
        assert!(
            reason.contains("gates did not pass on the head brought up to date"),
            "{reason}"
        );
        assert!(reason.contains("was not merged"), "{reason}");
    }

    #[test]
    fn changed_files_z_keeps_special_characters_unquoted() {
        let diff: Vec<u8> =
            b"A\0weird\tname.txt\0R100\0old name.txt\0new \"quoted\".txt\0D\0gone.txt\0".to_vec();
        assert_eq!(
            changed_files_z(&diff),
            vec![
                "weird\tname.txt",
                "old name.txt",
                "new \"quoted\".txt",
                "gone.txt"
            ]
        );
    }

    #[tokio::test]
    async fn same_files_changelog_only_in_common_merges_as_it_is() {
        let r = Repo::new();
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "CHANGELOG.md", "one\ntwo\nthree\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        git(&r.checkout, &["checkout", "-q", "-B", "b"]);
        commit_content(&r.checkout, "CHANGELOG.md", "ONE\ntwo\nthree\n");
        git(&r.checkout, &["push", "-q", "-f", "origin", "b"]);
        let old = r.origin_sha("b");
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.sha = old.clone();
        r.forge.set_pull("acme/app", 1, pull);
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "CHANGELOG.md", "one\ntwo\nTHREE\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        let l = r.land_same_files("true").await;
        assert_eq!(l.outcome, Outcome::Merged { head: old.clone() });
        assert_eq!(r.origin_sha("b"), old);
    }

    #[tokio::test]
    async fn same_files_rename_on_one_side_counts_as_common() {
        let r = Repo::new();
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "old.txt", "x\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        git(&r.checkout, &["checkout", "-q", "-B", "b"]);
        git(&r.checkout, &["mv", "old.txt", "new.txt"]);
        git(&r.checkout, &["commit", "-qm", "rename"]);
        git(&r.checkout, &["push", "-q", "-f", "origin", "b"]);
        let old = r.origin_sha("b");
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.sha = old.clone();
        r.forge.set_pull("acme/app", 1, pull);
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "old.txt", "y\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        let l = r.land_same_files("true").await;
        assert!(
            r.forge.merges().is_empty(),
            "a rename in common is not disjoint"
        );
        assert!(
            r.origin_sha("b") != old || refusal(&l).contains("does not rebase cleanly"),
            "{l:?}"
        );
    }

    #[tokio::test]
    async fn same_files_conflict_falls_back_to_a_rebase() {
        let r = Repo::new();
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "shared.txt", "one\ntwo\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        git(&r.checkout, &["checkout", "-q", "-B", "b"]);
        commit_content(&r.checkout, "shared.txt", "ONE\ntwo\n");
        git(&r.checkout, &["push", "-q", "-f", "origin", "b"]);
        let old = r.origin_sha("b");
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.sha = old.clone();
        r.forge.set_pull("acme/app", 1, pull);
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "shared.txt", "MAIN\ntwo\n");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main);
        r.forge.set_checks(&main, vec![ci("success")], vec![]);
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        r.forge.set_behind(&main, &old, 1);
        let l = r.land_same_files("true").await;
        assert!(refusal(&l).contains("does not rebase cleanly"), "{l:?}");
        assert_eq!(r.origin_sha("b"), old);
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn same_files_unreadable_main_falls_back() {
        let r = Repo::new();
        let old = r.origin_sha("b");
        commit(&r.checkout, "other");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        // The forge reports a tip the clone does not have: the file
        // comparison cannot be read, so `always` decides.
        r.forge.set_tip("acme/app", "main", &"a".repeat(40));
        r.forge.set_checks(&old, vec![ci("success")], vec![]);
        let l = r.land_same_files("true").await;
        assert!(
            refusal(&l).contains("does not have the forge's tip"),
            "{l:?}"
        );
        assert_eq!(r.origin_sha("b"), old, "nothing was pushed");
        assert!(r.forge.merges().is_empty());
    }

    #[tokio::test]
    async fn same_files_merges_the_head_it_verified_not_an_older_one() {
        let r = Repo::new();
        let (_old, _main) = main_moves(&r, "other", "other");
        // A push in between: a new head, green on its own, with a file
        // the old head did not have. The gate names it.
        git(&r.checkout, &["checkout", "-q", "b"]);
        commit(&r.checkout, "feature2");
        git(&r.checkout, &["push", "-q", "origin", "b"]);
        let head = r.origin_sha("b");
        r.forge.set_checks(&head, vec![ci("success")], vec![]);
        r.forge.set_behind(&_main, &head, 1);
        let mut pull = r.forge.pull_request("acme/app", 1).await.unwrap();
        pull.sha = head.clone();
        r.forge.set_pull("acme/app", 1, pull);
        let l = r.land_same_files("test -f feature2").await;
        assert_eq!(l.outcome, Outcome::Merged { head: head.clone() });
        assert_eq!(
            r.forge.merges(),
            vec![("acme/app".into(), 1, head, MergeMethod::Squash)]
        );
    }

    #[tokio::test]
    async fn same_files_two_finished_pull_requests_in_a_row() {
        let r = Repo::new();
        git(&r.checkout, &["checkout", "-q", "-b", "b2"]);
        commit(&r.checkout, "feature2");
        git(&r.checkout, &["push", "-q", "origin", "b2"]);
        git(&r.checkout, &["checkout", "-q", "main"]);
        let head2 = r.origin_sha("b2");
        r.forge.set_pull(
            "acme/app",
            2,
            PullHead {
                sha: head2.clone(),
                branch: "b2".into(),
                base: "main".into(),
                state: PullState::Open,
            },
        );
        let (head1, _main) = main_moves(&r, "other1", "other1");
        r.forge.set_checks(&head2, vec![ci("success")], vec![]);
        r.forge.set_behind(&_main, &head2, 1);
        let l = r.land_same_files("test -f feature").await;
        assert_eq!(
            l.outcome,
            Outcome::Merged {
                head: head1.clone()
            }
        );
        // Main moves again before the second one is compared.
        git(&r.checkout, &["checkout", "-q", "main"]);
        commit_content(&r.checkout, "other2", "other2");
        git(&r.checkout, &["push", "-q", "origin", "main"]);
        let main2 = r.origin_sha("main");
        r.forge.set_tip("acme/app", "main", &main2);
        r.forge.set_checks(&main2, vec![ci("success")], vec![]);
        r.forge.set_behind(&main2, &head2, 2);
        let req = r.request_for("https://github.com/acme/app/pull/2", "test -f feature2");
        let l = r.merge.land(&req).await.unwrap();
        assert_eq!(l.outcome, Outcome::Merged { head: head2 });
        assert_eq!(r.origin_sha("b2"), r.forge.merges()[1].2);
    }
    fn main_red(r: &Repo) {
        let main = r.origin_sha("main");
        r.forge.set_checks(&main, vec![ci("failure")], vec![]);
    }

    fn main_moves_red(r: &Repo, file: &str, content: &str) -> (String, String) {
        let (old, main) = main_moves(r, file, content);
        r.forge.set_checks(&main, vec![ci("failure")], vec![]);
        (old, main)
    }

    #[tokio::test]
    async fn repeats_ask_only_how_main_stands_while_it_stays_red() {
        let r = Repo::new();
        let head = r.origin_sha("b");
        main_red(&r);
        // The head passes no check main fails, so the guard refuses.
        r.forge.set_checks(&head, vec![], vec![]);
        let marker = r.dir.path().join("gate-ran");
        let check = format!("touch {} && test -f feature", marker.display());
        // First try: a full merge, refused only because main is red.
        let l = r.land(&check).await;
        assert!(!retried(&l));
        assert!(
            matches!(
                &l.outcome,
                Outcome::Refused {
                    cause: RefusalCause::MainFailing,
                    ..
                }
            ),
            "{l:?}"
        );
        assert!(marker.exists(), "the first try ran the gates");
        std::fs::remove_file(&marker).unwrap();
        // Main moves on, staying red: repeats ask only how it stands.
        let (_old, new_main) = main_moves_red(&r, "fix1", "fix1");
        r.forge.set_checks(&head, vec![ci("success")], vec![]);
        for _ in 0..3 {
            let reads = r.forge.reads();
            assert!(
                !r.merge
                    .base_clear(&"p".into(), "acme/app", "main")
                    .await
                    .unwrap(),
                "still red"
            );
            // The tip and its checks, plus one re-read of the recorded
            // failing commit: the walk must go back past the new tip
            // to look for a pass, and failed runs are not cached.
            assert_eq!(
                r.forge.reads() - reads,
                3,
                "one question is the tip, its checks and the failing commit"
            );
            assert_eq!(r.origin_sha("b"), head, "no rebase was pushed");
            assert!(!marker.exists(), "no gates ran");
            assert!(r.forge.merges().is_empty());
        }
        // Main green: the question answers clear, and one try brings the
        // head up to date; the new head then merges.
        r.forge.set_checks(&new_main, vec![ci("success")], vec![]);
        assert!(r
            .merge
            .base_clear(&"p".into(), "acme/app", "main")
            .await
            .unwrap());
        let l = r.land(&check).await;
        let Outcome::Refused {
            cause: RefusalCause::RebasedWaiting(new_head),
            ..
        } = l.outcome
        else {
            panic!("expected the rebased head to wait, got {:?}", l.outcome);
        };
        assert_eq!(r.origin_sha("b"), new_head);
        assert!(marker.exists(), "one try ran the gates once");
        r.forge.set_pull(
            "acme/app",
            1,
            PullHead {
                sha: new_head.clone(),
                branch: "b".into(),
                base: "main".into(),
                state: PullState::Open,
            },
        );
        r.forge.set_checks(&new_head, vec![ci("success")], vec![]);
        r.forge.set_behind(&new_main, &new_head, 0);
        let l = r.land(&check).await;
        assert_eq!(l.outcome, Outcome::Merged { head: new_head });
    }

    #[tokio::test]
    async fn an_override_lets_a_repeat_through_the_question() {
        let r = Repo::new();
        main_red(&r);
        r.forge.set_checks(&r.origin_sha("b"), vec![], vec![]);
        let l = r.land("test -f feature").await;
        assert!(!retried(&l));
        assert!(
            matches!(
                &l.outcome,
                Outcome::Refused {
                    cause: RefusalCause::MainFailing,
                    ..
                }
            ),
            "{l:?}"
        );
        let p: ProjectId = "p".into();
        r.merge.guard().decision_filed(&p, "d1").await.unwrap();
        assert!(!r.merge.base_clear(&p, "acme/app", "main").await.unwrap());
        r.merge.guard().answer("d1").await.unwrap();
        assert!(r.merge.base_clear(&p, "acme/app", "main").await.unwrap());
        let head = r.origin_sha("b");
        let l = r.land("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head });
    }

    #[tokio::test]
    async fn a_first_try_that_turns_main_green_merges_while_main_is_red() {
        let r = Repo::new();
        main_red(&r);
        // The base stands red, but this head passes the failing check:
        // a first try is never gated on the question.
        assert!(!r
            .merge
            .base_clear(&"p".into(), "acme/app", "main")
            .await
            .unwrap());
        let head = r.origin_sha("b");
        r.forge.set_checks(&head, vec![ci("success")], vec![]);
        let l = r.land("test -f feature").await;
        assert_eq!(l.outcome, Outcome::Merged { head });
    }
}
