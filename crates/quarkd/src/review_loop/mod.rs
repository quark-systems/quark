//! The review loop: a round on each new head of a task's pull request.
//!
//! Every [`INTERVAL`] (`QUARK_REVIEW_LOOP_SECS` changes it) it looks for open pull requests whose task is in review
//! and whose head has no verdict yet, in the repos whose Project turned the
//! loop on (`verification.loop` in `project.yaml`, see [`crate::gates`]). A
//! round:
//!
//! 1. makes the pull request a draft and sets `quark/verify` to pending;
//! 2. runs the repo's gates on exactly that head;
//! 3. when they pass, has another agent review the change ([`review`]);
//! 4. when that passes too, has an agent use the running app ([`verify`]);
//! 5. posts the report and the statuses, and records `verify.round`;
//! 6. marks the pull request ready when it passed, else tells the worker, or
//!    after `max_rounds` failed ones asks a person ([`escalate`]).
//!
//! A head that has the change an earlier round passed (it was only rebased)
//! keeps that verdict without running anything. A round that cannot run says
//! nothing about the change: its status says so, and it is tried again a few
//! times.

mod claim;
mod drivers;
mod escalate;
pub(crate) mod patch;
pub mod report;
mod review;
mod verify;

pub use escalate::AnswerError;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use quark_core::{EventLog, HostId, NewEvent, ProjectId, TaskId};
use quark_systems::{
    Evidence, GateKind, GateState, PullRequest, PullRequestState, ReviewLoopSettings, ReviewRound,
    RoundStage, RoundStageKind, RoundState,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::engine::{EngineAdapter, HeadToVerify, WorkspaceRef};
use crate::forge::Forge;
use crate::gates::{self, LoopRules};
use crate::pr_center::{owner_target, PrError};
use crate::store::{PrOwner, Store, StoreError};
use crate::worker_files::WorkerFiles;

pub const INTERVAL: Duration = Duration::from_secs(30);
/// Rounds that run at once, over all Projects: each may build and test a repo.
const AT_ONCE: usize = 2;

/// [`INTERVAL`], or `QUARK_REVIEW_LOOP_SECS` when set.
fn interval() -> Duration {
    std::env::var("QUARK_REVIEW_LOOP_SECS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|&s| s > 0)
        .map_or(INTERVAL, Duration::from_secs)
}

pub struct ReviewLoop {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    forge: Arc<dyn Forge>,
    log: Option<(Arc<dyn EventLog>, HostId)>,
    slots: Arc<Semaphore>,
    /// Tasks with a round running.
    claims: claim::Claims,
    /// Reads the files a verifier shows.
    files: WorkerFiles,
    /// Asks coordinators for verification drivers.
    triggers: Option<Arc<quark_triggers::Engine>>,
    /// How often a running review is looked at, and how long it may take.
    review_every: Duration,
    review_for: Duration,
}

impl ReviewLoop {
    pub fn new(
        store: Arc<Store>,
        engine: Arc<dyn EngineAdapter>,
        forge: Arc<dyn Forge>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            engine,
            forge,
            log: None,
            slots: Arc::new(Semaphore::new(AT_ONCE)),
            claims: claim::Claims::default(),
            files: WorkerFiles::default(),
            triggers: None,
            review_every: review::EVERY.min(interval()),
            review_for: review::AT_MOST,
        })
    }

    /// Record each round in `log` too.
    pub fn with_log(self: Arc<Self>, log: Arc<dyn EventLog>, host: HostId) -> Arc<Self> {
        let me = Arc::into_inner(self).expect("set up before it is shared");
        Arc::new(Self {
            log: Some((log, host)),
            ..me
        })
    }

    /// Read verifiers' files through `files`, on worker hosts too.
    pub fn with_files(self: Arc<Self>, files: WorkerFiles) -> Arc<Self> {
        let me = Arc::into_inner(self).expect("set up before it is shared");
        Arc::new(Self { files, ..me })
    }

    /// Ask coordinators for verification drivers through `triggers`.
    pub fn with_triggers(
        self: Arc<Self>,
        triggers: Option<Arc<quark_triggers::Engine>>,
    ) -> Arc<Self> {
        let me = Arc::into_inner(self).expect("set up before it is shared");
        Arc::new(Self { triggers, ..me })
    }

    /// Look at a running review every `every`, and give up on it after
    /// `at_most`.
    pub fn with_review_times(self: Arc<Self>, every: Duration, at_most: Duration) -> Arc<Self> {
        let me = Arc::into_inner(self).expect("set up before it is shared");
        Arc::new(Self {
            review_every: every,
            review_for: at_most,
            ..me
        })
    }

    /// Runs rounds until dropped.
    pub async fn run(self: Arc<Self>) {
        if let Err(e) = self.db(|s| s.drop_running_rounds()).await {
            tracing::error!(error = %e, "rounds left running were not dropped");
        }
        let mut rounds = tokio::task::JoinSet::new();
        let mut ticker = tokio::time::interval(interval());
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            while let Some(done) = rounds.try_join_next() {
                if let Err(e) = done {
                    tracing::error!(error = %e, "a review loop round panicked");
                }
            }
            self.tidy().await;
            for (owner, settings) in self.due().await {
                // The rounds of one task share its files and its evidence, so
                // a push meanwhile waits for the round that runs.
                let Some(claim) = self.claims.claim(&owner.pull_request) else {
                    continue;
                };
                let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                    break;
                };
                // Claimed here, so the next tick does not start it again.
                let Some(round) = self.begin(&owner, &settings).await else {
                    continue;
                };
                let me = self.clone();
                rounds.spawn(async move {
                    me.round(&owner, &settings, round, Some(slot)).await;
                    drop(claim);
                });
            }
        }
    }

    /// One pass that waits for its rounds.
    pub async fn pass(&self) {
        self.tidy().await;
        for (owner, settings) in self.due().await {
            if let Some(round) = self.begin(&owner, &settings).await {
                self.round(&owner, &settings, round, None).await;
            }
        }
    }

    /// What needs no round: drafts to let go of, questions to close and
    /// questions to ask.
    async fn tidy(&self) {
        self.release_drafts().await;
        self.close_settled().await;
        self.settle_disputes().await;
        self.end_upkeep().await;
    }

    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| StoreError::Invalid(e.to_string()))?
    }

    async fn due(&self) -> Vec<(PrOwner, ReviewLoopSettings)> {
        let owners = match self.db(|s| s.rounds_due()).await {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(error = %e, "listing pull requests due for a round failed");
                return Vec::new();
            }
        };
        let mut due = Vec::new();
        for owner in owners {
            let settings = settings_for(&self.store, &owner.pull_request).await;
            if settings.enabled {
                due.push((owner, settings));
            }
        }
        due
    }

    /// Marks ready the drafts the loop left when it, or its drafts, were
    /// turned off, and the ones that passed when the forge did not answer.
    async fn release_drafts(&self) {
        let drafts = match self.db(|s| s.drafts_with_rounds()).await {
            Ok(d) => d,
            Err(e) => {
                tracing::error!(error = %e, "listing the review loop's drafts failed");
                return;
            }
        };
        for owner in drafts {
            let pr = &owner.pull_request;
            let settings = settings_for(&self.store, pr).await;
            if !(settings.enabled && settings.draft) {
                self.set_draft(pr, false).await;
            }
        }
        match self.db(|s| s.drafts_owed_ready()).await {
            Ok(owed) => {
                for pr in &owed {
                    self.mark_ready(pr).await;
                }
            }
            Err(e) => tracing::error!(error = %e, "listing passed drafts failed"),
        }
    }

    /// Starts the round on the pull request's head, unless its change
    /// already passed or was accepted: then that verdict is carried to the head.
    async fn begin(&self, owner: &PrOwner, settings: &ReviewLoopSettings) -> Option<ReviewRound> {
        let pr = &owner.pull_request;
        let head = pr.head_sha.clone()?;
        let patch = self.patch_id(&pr.url, &head).await;
        let id = pr.id.clone();
        if let Some(patch) = &patch {
            let (id, patch, head) = (id.clone(), patch.clone(), head.clone());
            let carried = self
                .db(move |s| match s.passed_round(&id, &patch)? {
                    Some(r) => s.carry_round(&id, &r, &head, &patch).map(Some),
                    None => Ok(None),
                })
                .await;
            match carried {
                Ok(Some(round)) => {
                    tracing::info!(pr = %pr.url, round = round.number, "rebased only; its round still holds");
                    self.set_status(pr, settings, &round).await;
                    self.cleared(pr, &round).await;
                    self.record(owner, &round).await;
                    return None;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(pr = %pr.url, error = %e, "earlier rounds not read"),
            }
        }
        match self
            .db(move |s| s.begin_round(&id, &head, patch.as_deref()))
            .await
        {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::error!(pr = %pr.url, error = %e, "a round could not start");
                None
            }
        }
    }

    /// What `head` changes, or `None` when the diff cannot be read whole or
    /// is no longer that head's.
    async fn patch_id(&self, url: &str, head: &str) -> Option<String> {
        let (diff, cut) = self.forge.diff(url).await.ok()?;
        let now = self.forge.pull_request_head(url).await.ok()?;
        (!cut && now.sha.as_deref() == Some(head)).then(|| patch::id(&diff))
    }

    /// `slot` is given back once the gates ran: a review waits on another
    /// machine, and dispatch has its own limits.
    async fn round(
        &self,
        owner: &PrOwner,
        settings: &ReviewLoopSettings,
        round: ReviewRound,
        slot: Option<OwnedSemaphorePermit>,
    ) {
        let pr = &owner.pull_request;
        let (ws, task) = match owner_target(owner) {
            Ok(t) => t,
            Err(e) => {
                self.finish(&round, RoundState::Error, Vec::new(), Some(e.to_string()))
                    .await;
                return;
            }
        };
        if settings.draft && pr.state == PullRequestState::Open {
            self.set_draft(pr, true).await;
        }
        self.set_status(pr, settings, &round).await;
        let head = HeadToVerify {
            url: pr.url.clone(),
            repo: pr.repo.clone(),
            sha: round.head_sha.clone(),
            branch: pr.head_ref.clone().unwrap_or_default(),
            base: pr.base_ref.clone().unwrap_or_else(|| "main".into()),
        };
        let evidence = self.engine.verify_head(&ws, &task, &head).await;
        drop(slot);
        let mut evidence = match evidence {
            Ok(e) => e,
            Err(e) => {
                self.could_not_run(pr, settings, &round, Vec::new(), e.to_string())
                    .await;
                return;
            }
        };
        let mut stages = stages(evidence.as_ref());
        let mut found = None;
        if settings.review.enabled {
            let gates_passed = verdict(&stages) == RoundState::Passed;
            let stage = |state, summary: Option<String>| RoundStage {
                kind: RoundStageKind::Review,
                state,
                summary,
            };
            if gates_passed {
                stages.push(stage(GateState::Running, None));
                let run = review::Run {
                    owner,
                    ws: &ws,
                    task: &task,
                    head: &head,
                    round: &round,
                    stages: &stages,
                };
                let result = self.review(&run, &settings.review).await;
                stages.pop();
                match result {
                    Ok(r) => {
                        let blocking = review::blocking(&r, &settings.review).count();
                        let state = match blocking {
                            0 => GateState::Passed,
                            _ => GateState::Failed,
                        };
                        stages.push(stage(state, Some(review::counts(&r, blocking))));
                        found = Some(r);
                    }
                    Err(e) => {
                        self.could_not_run(pr, settings, &round, stages, e).await;
                        return;
                    }
                }
            } else {
                stages.push(stage(GateState::Skipped, None));
            }
        }
        if settings.verify.enabled {
            let stage = |state| RoundStage {
                kind: RoundStageKind::Verify,
                state,
                summary: None,
            };
            if verdict(&stages) == RoundState::Passed {
                stages.push(stage(GateState::Running));
                let run = review::Run {
                    owner,
                    ws: &ws,
                    task: &task,
                    head: &head,
                    round: &round,
                    stages: &stages,
                };
                let result = self.verify(&run, &settings.verify).await;
                stages.pop();
                match result {
                    Ok(v) => {
                        stages.push(v.stage);
                        evidence = v.evidence.or(evidence);
                    }
                    Err(e) => {
                        stages.push(stage(GateState::Pending));
                        self.could_not_run(pr, settings, &round, stages, e).await;
                        return;
                    }
                }
            } else {
                stages.push(stage(GateState::Skipped));
            }
        }
        let state = verdict(&stages);
        let Some(mut round) = self.finish(&round, state, stages, None).await else {
            return;
        };
        // A push while it ran: the next round judges the change as it is now.
        let current = match self.forge.pull_request_head(&pr.url).await {
            Ok(h) => h.sha.as_deref() == Some(round.head_sha.as_str()),
            Err(_) => true,
        };
        if current && settings.post_to_pr {
            if let Some(r) = &found {
                self.post_review(pr, &mut round, r, &settings.review).await;
            }
        }
        self.set_status(pr, settings, &round).await;
        if current && settings.post_to_pr {
            let logs = self.logs(&ws, &task, evidence.as_ref());
            match self
                .forge
                .post_comment(&pr.url, &report::comment(&round, evidence.as_ref(), &logs))
                .await
            {
                Ok(url) => {
                    round.report_url = Some(url.clone());
                    let id = round.id.clone();
                    if let Err(e) = self.db(move |s| s.set_round_report(&id, &url)).await {
                        tracing::warn!(pr = %pr.url, error = %e, "a round's report was not kept");
                    }
                }
                Err(e) => tracing::warn!(pr = %pr.url, error = %e, "a round's report not posted"),
            }
        }
        self.record(owner, &round).await;
        if !current {
            return;
        }
        if round.state == RoundState::Passed {
            self.cleared(pr, &round).await;
            return;
        }
        if self.escalated(pr, &round, settings).await {
            return;
        }
        let message = report::worker_message(pr, &round, &settings.review);
        let start_id = crate::generation_recorder::note_quark_start(
            self.store.clone(),
            ws.project_id.clone(),
            task.to_string(),
            "review",
            quark_systems::GenerationCause::Wake,
        )
        .await;
        if let Err(e) = self
            .engine
            .send_message(&ws, &task, &message, start_id)
            .await
        {
            tracing::warn!(pr = %pr.url, error = %e, "worker not told of a failed round");
        }
    }

    /// Lets go of what earlier rounds held against the pull request: `round`
    /// passed, or was accepted, on its head.
    async fn cleared(&self, pr: &PullRequest, round: &ReviewRound) {
        self.withdraw(&pr.id, "a newer round passed").await;
        self.dismiss_requests(pr, round.number).await;
        self.mark_ready(pr).await;
    }

    /// Ends a round that says nothing about the change.
    async fn could_not_run(
        &self,
        pr: &PullRequest,
        settings: &ReviewLoopSettings,
        round: &ReviewRound,
        stages: Vec<RoundStage>,
        why: String,
    ) {
        tracing::warn!(pr = %pr.url, error = %why, "a review loop round could not run");
        if let Some(round) = self
            .finish(round, RoundState::Error, stages, Some(why))
            .await
        {
            self.set_status(pr, settings, &round).await;
        }
    }

    async fn finish(
        &self,
        round: &ReviewRound,
        state: RoundState,
        stages: Vec<RoundStage>,
        error: Option<String>,
    ) -> Option<ReviewRound> {
        let id = round.id.clone();
        match self
            .db(move |s| s.finish_round(&id, state, &stages, error.as_deref()))
            .await
        {
            Ok(r) => Some(r),
            // The pull request was removed while it ran.
            Err(StoreError::NotFound) => None,
            Err(e) => {
                tracing::error!(error = %e, "a round's verdict was not kept");
                None
            }
        }
    }

    /// Marks a passed pull request ready, whoever made it a draft: its
    /// worker said it is done, and its round passed. Tried again on the next
    /// pass until the forge does it; after that a person may make it a draft
    /// again.
    async fn mark_ready(&self, pr: &PullRequest) {
        self.owe_ready(pr, true).await;
        let id = pr.id.clone();
        // The draft may have been made in this very round.
        let draft = match self.forge.pull_request(&pr.url).await {
            Ok(p) => p.state == PullRequestState::Draft,
            Err(_) => self
                .db(move |s| s.get_pull_request(&id))
                .await
                .is_ok_and(|p| p.state == PullRequestState::Draft),
        };
        if !draft || self.set_draft(pr, false).await {
            self.owe_ready(pr, false).await;
        }
    }

    async fn owe_ready(&self, pr: &PullRequest, owed: bool) {
        let id = pr.id.clone();
        if let Err(e) = self.db(move |s| s.set_ready_owed(&id, owed)).await {
            tracing::warn!(pr = %pr.url, error = %e, "a passed draft was not noted");
        }
    }

    /// Not every repository has drafts (a private one on GitHub's free plan
    /// does not); the round goes on without. Whether the forge did it.
    async fn set_draft(&self, pr: &PullRequest, draft: bool) -> bool {
        match self.forge.set_draft(&pr.url, draft).await {
            Ok(()) => {
                if let Err(e) =
                    crate::pr_center::sync(&self.store, self.forge.as_ref(), &pr.id, &pr.url).await
                {
                    tracing::debug!(pr = %pr.url, error = %e, "pull request not read back");
                }
                true
            }
            Err(e) => {
                tracing::info!(pr = %pr.url, draft, error = %e, "draft state not changed");
                false
            }
        }
    }

    async fn set_status(
        &self,
        pr: &PullRequest,
        settings: &ReviewLoopSettings,
        round: &ReviewRound,
    ) {
        if !settings.post_to_pr {
            return;
        }
        for status in report::statuses(round, settings.review.enabled) {
            if let Err(e) = self
                .forge
                .set_status(&pr.url, &round.head_sha, &status)
                .await
            {
                tracing::warn!(pr = %pr.url, error = %e, "commit status not set");
            }
        }
    }

    async fn record(&self, owner: &PrOwner, round: &ReviewRound) {
        let Some((log, host)) = &self.log else {
            return;
        };
        let pr = &owner.pull_request;
        let payload = quark_verify::Round {
            pull_request: pr.url.clone(),
            head: round.head_sha.clone(),
            number: round.number,
            passed: round.state == RoundState::Passed,
            carried: round.carried,
            stages: round
                .stages
                .iter()
                .map(|s| format!("{}: {}", report::name(s.kind), report::outcome(s.state)))
                .collect(),
            report: round.report_url.clone(),
        };
        let task = owner
            .task
            .as_ref()
            .map(|t| TaskId::from(t.engine_id.as_str()));
        let event = NewEvent::typed(
            host.clone(),
            ProjectId::new(pr.project_id.clone()),
            task,
            quark_verify::kinds::ROUND,
            &payload,
        );
        let res = match event {
            Ok(e) => log.append(e).await.map(drop),
            Err(e) => Err(e),
        };
        if let Err(e) = res {
            tracing::warn!(pr = %pr.url, error = %e, "could not record a round");
        }
    }

    /// The logs of the cases that failed, by case name.
    fn logs(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        evidence: Option<&Evidence>,
    ) -> Vec<(String, PathBuf)> {
        evidence
            .into_iter()
            .flat_map(|e| &e.gates)
            .flat_map(|g| &g.cases)
            .filter(|c| c.state == GateState::Failed)
            .flat_map(|c| &c.artifacts)
            .filter_map(|a| {
                let path = self.engine.gate_artifact(ws, task, &a.id).ok()?;
                Some((a.name.clone(), path))
            })
            .collect()
    }
}

/// The review loop's settings for `pr`, off when its Project's
/// `project.yaml` cannot be read.
pub async fn settings_for(store: &Arc<Store>, pr: &PullRequest) -> ReviewLoopSettings {
    rules_for(store, pr)
        .await
        .map(|r| r.for_repo(&pr.repo))
        .unwrap_or_default()
}

/// What `pr`'s Project declares for the loop, or `None` when its
/// `project.yaml` cannot be read.
async fn rules_for(store: &Arc<Store>, pr: &PullRequest) -> Option<LoopRules> {
    rules_of(store, &pr.project_id).await
}

async fn rules_of(store: &Arc<Store>, project: &str) -> Option<LoopRules> {
    let (store, project) = (store.clone(), project.to_string());
    tokio::task::spawn_blocking(move || {
        let bare = store.get_project(&project).ok()?.project_repo_path?;
        match rules(Path::new(&bare)) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::debug!(project, error = %e, "review loop settings not read");
                None
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn rules(bare: &Path) -> Result<LoopRules, String> {
    match gates::read_declared(bare)? {
        Some(d) => gates::loop_rules(&d.project_yaml),
        None => Ok(LoopRules::default()),
    }
}

/// Whether the loop holds `pr` back: it is on, and no round passed on the
/// head as it is now, nor did a person accept it.
pub async fn holds(store: &Arc<Store>, pr: &PullRequest) -> bool {
    settings_for(store, pr).await.enabled && !passed(pr)
}

/// Whether a round cleared the pull request's current head.
fn passed(pr: &PullRequest) -> bool {
    pr.rounds
        .iter()
        .any(|r| r.cleared() && Some(r.head_sha.as_str()) == pr.head_sha.as_deref())
}

/// Marks a draft ready before a person merges it: GitHub refuses to merge a
/// draft, and the loop is what made it one.
pub async fn ready_to_merge(forge: &dyn Forge, pr: &PullRequest) -> Result<(), PrError> {
    if pr.state == PullRequestState::Draft && !pr.rounds.is_empty() {
        forge.set_draft(&pr.url, false).await?;
    }
    Ok(())
}

fn stages(evidence: Option<&Evidence>) -> Vec<RoundStage> {
    let Some(e) = evidence else {
        return vec![RoundStage {
            kind: RoundStageKind::Checks,
            state: GateState::Skipped,
            summary: Some("project.yaml declares no checks for this repo".into()),
        }];
    };
    e.gates
        .iter()
        .map(|g| RoundStage {
            kind: match g.kind {
                GateKind::Checks => RoundStageKind::Checks,
                GateKind::Journeys => RoundStageKind::Journeys,
                GateKind::Holdout => RoundStageKind::Holdout,
                GateKind::Verify => RoundStageKind::Verify,
            },
            state: g.state,
            summary: match g.kind {
                // Why holdout tests could not run may name where they are.
                GateKind::Holdout if g.state == GateState::Failed && g.cases.is_empty() => {
                    Some("could not run".into())
                }
                _ => g.summary.clone(),
            },
        })
        .collect()
}

fn verdict(stages: &[RoundStage]) -> RoundState {
    if stages.iter().any(|s| s.state == GateState::Failed) {
        RoundState::Failed
    } else {
        RoundState::Passed
    }
}
