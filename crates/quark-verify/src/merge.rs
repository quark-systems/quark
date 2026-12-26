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
//!    A pull request with no checks at all (a repo without CI) has none to
//!    wait for, so once the forge reports the rebased head it merges that.
//! 2. The gates must pass on exactly the head that merges.
//! 3. The pull request's own checks must be green (or absent).
//! 4. The [`NativeGuard`] re-reads main and decides: fresh head, and while
//!    main is red only a change that passes every failing check, unless a
//!    person overrode the episode.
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

use crate::forge::{parse_pull_url, Forge, MergeMethod, PullState};
use crate::guard::{NativeGuard, Target};
use crate::health::{classify, HealthState};
use crate::kinds;
use crate::pipeline::{forge_remote, NativePipeline, PipelineTarget, RepoGates};
use crate::rules::Reason;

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
}

/// The task name a [`LandRequest`] with no task is verified under.
pub const COORDINATOR_CHANGE: &str = "coordinator";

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
    },
}

/// An attempt's outcome, with the gates' verdict when they ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub verdict: Option<Verdict>,
    pub outcome: Outcome,
}

impl Landing {
    fn refused(verdict: Option<Verdict>, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            outcome: Outcome::Refused {
                reason: reason.into(),
                retry: false,
            },
        }
    }

    /// Refused for now: `retry` of [`Outcome::Refused`].
    fn waiting(verdict: Option<Verdict>, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            outcome: Outcome::Refused {
                reason: reason.into(),
                retry: true,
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
}

/// Payload of a [`kinds::STANDING_APPROVAL`] event: whether green pull
/// requests for `repo` merge without asking a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingApproval {
    pub repo: String,
    pub on: bool,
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
        }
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
                return Ok(Landing::refused(None, "it was closed without merging"))
            }
        }
        // Pick the method before rebasing, so a merge the repository would
        // refuse pushes nothing. If its settings cannot be read, the request
        // (or squash) is tried and the forge has the last word.
        let method = match self.forge.merge_methods(&repo).await {
            Ok(allowed) => match MergeMethod::pick(req.method, &allowed) {
                Ok(m) => m,
                Err(reason) => return Ok(Landing::refused(None, reason)),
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
            },
        );
        let verdict = pipeline.rebase_and_reverify(&change).await?;
        if let Some(c) = &verdict.conflict {
            let reason = format!("it does not rebase cleanly onto {}: {c}", pull.base);
            return Ok(Landing::refused(Some(verdict), reason));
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
            let reason = format!(
                "{} did not contain {}'s tip, so it was rebased and pushed as {}; {}",
                short(&change.head),
                pull.base,
                short(&verdict.head),
                if passed {
                    "the gates passed on it, so merge again once its checks pass"
                } else {
                    "the gates did not pass on it"
                }
            );
            return Ok(if passed {
                Landing::waiting(Some(verdict), reason)
            } else {
                Landing::refused(Some(verdict), reason)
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
            return Ok(Landing::refused(Some(verdict), reason));
        }

        // Rule 3: the pull request's own checks.
        let (runs, statuses) = self.forge.checks(&repo, &change.head).await?;
        let own = classify(&change.head, &runs, &statuses);
        match own.state {
            HealthState::Red => {
                let reason = format!("its checks failed: {}", own.red.join(", "));
                return Ok(Landing::refused(Some(verdict), reason));
            }
            HealthState::Pending => {
                return Ok(Landing::waiting(
                    Some(verdict),
                    "its checks are still running",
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
                    let short: String = ep.commit.chars().take(12).collect();
                    self.guard
                        .decision_filed(&req.project, &format!("red-main-{short}"))
                        .await?;
                }
            }
            return Ok(match decision.reason {
                // Main moved under the gates, or the forge did not answer:
                // neither says anything about the change.
                Reason::StaleHead | Reason::HeadUnreadable | Reason::MainUnknown => {
                    Landing::waiting(Some(verdict), decision.message)
                }
                _ => Landing::refused(Some(verdict), decision.message),
            });
        }
        self.forge
            .merge(&repo, number, &change.head, method)
            .await?;
        let merged = Merged {
            pull_request: req.pull_request.clone(),
            repo,
            head: change.head.clone(),
            method,
            outside: false,
            base: Some(pull.base.clone()),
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
            verdict: Some(verdict),
            outcome: Outcome::Merged { head: change.head },
        })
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
            }
        }

        async fn land(&self, check: &str) -> Landing {
            self.merge.land(&self.request(check)).await.unwrap()
        }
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
}
