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

use crate::forge::Forge;
use crate::health::{classify, green_checks, ran_checks, skipped_checks};
use crate::kinds;
use crate::rules::{
    dispatch_decision, merge_decision, observe, Decision, DispatchFacts, Episode, Freshness,
    MainStatus, MergeFacts, Observation, Reason,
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
pub struct NativeGuard {
    forge: Arc<dyn Forge>,
    log: Arc<dyn EventLog>,
    host: HostId,
    targets: Mutex<HashMap<ProjectId, Target>>,
    episodes: Mutex<HashMap<(String, String), Episode>>,
    answered: Mutex<HashSet<String>>,
    fix_main: Mutex<HashSet<TaskId>>,
    live: Mutex<HashSet<TaskId>>,
    /// Serializes read-advance-record so two callers never open one episode
    /// twice.
    turn: tokio::sync::Mutex<()>,
    /// The pause before a merge reads the forge again after a failed read.
    read_pause: Duration,
}

/// How many times a merge reads main and its head's freshness from the forge
/// before it refuses for want of an answer. The gates have already run by
/// then, so one dropped request must not cost the merge.
const READ_ATTEMPTS: u32 = 3;
/// A forge that dropped a request usually answers a moment later.
const READ_PAUSE: Duration = Duration::from_secs(2);

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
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
        }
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
                            Some(ep) => {
                                eps.insert((c.repo, c.branch), ep);
                            }
                            None => {
                                eps.remove(&(c.repo, c.branch));
                            }
                        }
                    }
                    kinds::OVERRIDE => {
                        let o: Override = e.decode()?;
                        self.answered.lock().unwrap().insert(o.decision);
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
        self.answered.lock().unwrap().contains(decision)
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

    /// A person answered `decision`: the guardrail is overridden until main
    /// is green again.
    pub async fn answer(&self, decision: &str) -> Result<()> {
        let event = NewEvent::typed(
            self.host.clone(),
            ProjectId::engine(),
            None,
            kinds::OVERRIDE,
            &Override {
                decision: decision.to_string(),
            },
        )?;
        self.log.append(event).await?;
        self.answered.lock().unwrap().insert(decision.to_string());
        Ok(())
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
    async fn observe_locked(
        &self,
        project: &ProjectId,
        t: &Target,
    ) -> Result<(Observation, std::result::Result<String, CoreError>)> {
        let read = async {
            let tip = self.forge.branch_tip(&t.repo, &t.branch).await?;
            let (runs, statuses) = self.forge.checks(&t.repo, &tip).await?;
            Ok::<_, CoreError>(classify(&tip, &runs, &statuses))
        }
        .await;
        let prev = self
            .episodes
            .lock()
            .unwrap()
            .get(&(t.repo.clone(), t.branch.clone()))
            .cloned();
        let answered = self.answered.lock().unwrap().clone();
        let o = observe(prev.clone(), read.as_ref().ok(), &now(), |d| {
            answered.contains(d)
        });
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
        Ok((o, read.map(|r| r.tip)))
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
}
