//! Slice 2 for the native engine: the guarded merge, standing approval and
//! the verification gates, on [`quark_verify`] with no firstmate.
//!
//! State lives in the event log (merges, red-main episodes, standing
//! approval) and under the Project workspace root:
//!
//! - `config/gates.json`: the gates config (schema `quark.gates.v1`, or the
//!   older `fm.gates.v1`; see [`crate::gates`]);
//! - `verify/<task>/`: where a task's gates run, with their logs under
//!   `logs/` and the last run's evidence in `evidence.json`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use quark_core::verify::{Change, VerifyPipeline};
use quark_core::{CoreError, EventLog, HostId, ProjectId, TaskId};
use quark_eventlog::TaskRecord;
use quark_supervisor::Supervisor;
use quark_systems::{
    ArtifactKind, Evidence, EvidenceArtifact, Gate, GateCase, GateKind, GateState, MergeMethod,
    TaskState,
};
use quark_verify::{
    default_recheck_exempt, Forge, GatesConfig, GuardedMerge, LandRequest, MergeRecheck,
    NativePipeline, Outcome, PipelineTarget, RepoGates, StandingApproval,
};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::{EngineError, WorkspaceRef};

/// The gates config, relative to the workspace root.
pub const GATES_CONFIG: &str = "config/gates.json";
/// Each task's gate directory, relative to the workspace root.
pub const VERIFY_DIR: &str = "verify";
const EVIDENCE: &str = "evidence.json";
/// Where a review loop round runs a task's gates, in its gate directory.
const ROUND_DIR: &str = "round";

pub struct NativeVerify {
    merge: GuardedMerge,
    /// Held while gates that start an app run: two runs of one repo's
    /// journeys would want the same port.
    app: tokio::sync::Mutex<()>,
}

impl NativeVerify {
    pub fn new(forge: Arc<dyn Forge>, log: Arc<dyn EventLog>, host: HostId) -> Self {
        Self {
            merge: GuardedMerge::new(forge, log, host),
            app: tokio::sync::Mutex::new(()),
        }
    }

    /// Records each rebase Quark pushes before the push, in the store.
    pub fn with_rebased_recorder(
        mut self,
        recorder: Arc<dyn quark_verify::RebasedRecorder>,
    ) -> Self {
        self.merge = self.merge.with_rebased_recorder(recorder);
        self
    }

    /// Merge `url`, the pull request `task` opened, through the guarded
    /// merge, and mark the task landed. A rule's refusal is an
    /// [`EngineError::MergeRefused`] naming it; a read or write that failed
    /// is an [`EngineError::Command`].
    pub async fn merge(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        self.merge_with_recheck(
            supervisor,
            ws,
            task,
            url,
            method,
            MergeRecheck::Always,
            default_recheck_exempt(),
        )
        .await
    }

    /// [`Self::merge`] with the Project's re-check setting.
    #[allow(clippy::too_many_arguments)]
    pub async fn merge_with_recheck(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        url: &str,
        method: Option<MergeMethod>,
        recheck: MergeRecheck,
        exempt: Vec<String>,
    ) -> Result<(), EngineError> {
        self.merge_with_recheck_expected(supervisor, ws, task, url, method, recheck, exempt, None)
            .await
    }

    /// [`Self::merge_with_recheck`] for the head the caller decided
    /// on: the guarded merge waits when the pull request is on a
    /// different head.
    #[allow(clippy::too_many_arguments)]
    pub async fn merge_with_recheck_expected(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        url: &str,
        method: Option<MergeMethod>,
        recheck: MergeRecheck,
        exempt: Vec<String>,
        expected_head: Option<String>,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        let (record, worker) = supervisor
            .tasks(&project)
            .await
            .map_err(core)?
            .into_iter()
            .find(|(_, w)| &w.task == task)
            .ok_or_else(|| EngineError::TaskNotFound(task.to_string()))?;
        // A pull request outlives its task: one a cancelled, failed or
        // blocked task left open still merges, and the merge lands the
        // task. Refusing it would strand the pull request, as no other
        // state ever comes back to it.
        let opened = task_pull_requests(&record);
        if !opened.is_empty() && !opened.iter().any(|pr| pr == url) {
            return Err(EngineError::Invalid(format!(
                "task {task} opened {}, not {url}",
                opened.join(", ")
            )));
        }
        let outcome = self
            .land(
                ws,
                Some(task),
                worker.assignment.repo.clone(),
                url,
                method,
                recheck,
                exempt,
                expected_head,
            )
            .await?;
        match outcome {
            Outcome::Merged { .. } => {
                if record.state != TaskState::Done && self.rest_closed(&record, url).await {
                    supervisor.complete(&project, task).await.map_err(core)?;
                }
                crate::clone_sync::after_merge(worker.assignment.repo.clone());
                Ok(())
            }
            Outcome::AlreadyMerged => {
                if record.state != TaskState::Done {
                    self.land_outside(supervisor, &project, &record, url)
                        .await?;
                }
                crate::clone_sync::after_merge(worker.assignment.repo.clone());
                Ok(())
            }
            Outcome::Refused {
                reason,
                retry,
                cause,
            } => Err(EngineError::MergeRefused {
                reason,
                retry,
                cause,
            }),
        }
    }

    /// Merge `url`, a pull request no task owns (the coordinator opened it
    /// itself), through the same guarded merge. Its repo is the workspace's
    /// checkout named like the pull request's repository, or its only one.
    /// The merge is recorded with no task, which wakes the coordinator.
    pub async fn merge_untasked(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        self.merge_untasked_with_recheck(
            ws,
            url,
            method,
            MergeRecheck::Always,
            default_recheck_exempt(),
        )
        .await
    }

    /// [`Self::merge_untasked`] with the Project's re-check setting.
    pub async fn merge_untasked_with_recheck(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: MergeRecheck,
        exempt: Vec<String>,
    ) -> Result<(), EngineError> {
        self.merge_untasked_with_recheck_expected(ws, url, method, recheck, exempt, None)
            .await
    }

    /// [`Self::merge_untasked_with_recheck`] for the head the caller
    /// decided on; see [`Self::merge_with_recheck_expected`].
    pub async fn merge_untasked_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: MergeRecheck,
        exempt: Vec<String>,
        expected_head: Option<String>,
    ) -> Result<(), EngineError> {
        let checkout = untasked_checkout(ws, url)?;
        match self
            .land(
                ws,
                None,
                checkout.clone(),
                url,
                method,
                recheck,
                exempt,
                expected_head,
            )
            .await?
        {
            Outcome::Merged { .. } | Outcome::AlreadyMerged => {
                crate::clone_sync::after_merge(checkout);
                Ok(())
            }
            Outcome::Refused {
                reason,
                retry,
                cause,
            } => Err(EngineError::MergeRefused {
                reason,
                retry,
                cause,
            }),
        }
    }

    /// One guarded merge of `url` from `checkout`, with the repo's gates,
    /// keeping the run's evidence under the task's (or the coordinator's)
    /// verify directory.
    #[allow(clippy::too_many_arguments)]
    async fn land(
        &self,
        ws: &WorkspaceRef,
        task: Option<&TaskId>,
        checkout: PathBuf,
        url: &str,
        method: Option<MergeMethod>,
        recheck: MergeRecheck,
        recheck_exempt: Vec<String>,
        expected_head: Option<String>,
    ) -> Result<Outcome, EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        let repo_name = checkout
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| EngineError::Invalid(format!("{url} has no repo checkout")))?;
        let gates = GatesConfig::load(&ws.root.join(GATES_CONFIG))
            .map_err(core)?
            .repos
            .remove(&repo_name)
            .unwrap_or_default();
        let dir = match task {
            Some(t) => task_dir(ws, t),
            None => ws
                .root
                .join(VERIFY_DIR)
                .join(quark_verify::COORDINATOR_CHANGE),
        };
        // Only the last run's logs are kept; its evidence lists them.
        let logs = quark_verify::logs_dir(&dir);
        if logs.exists() {
            std::fs::remove_dir_all(&logs)?;
        }
        let _app = match gates.journeys {
            Some(_) => Some(self.app.lock().await),
            None => None,
        };
        let started_at = now();
        let landing = self
            .merge
            .land(&LandRequest {
                project,
                task: task.cloned(),
                pull_request: url.to_string(),
                method: method.map(verify_method),
                checkout,
                repo_name,
                gates: gates.clone(),
                scratch: dir.clone(),
                recheck,
                recheck_exempt,
                expected_head,
            })
            .await
            .map_err(core)?;
        match (&landing.verdict, gates.declared()) {
            (Some(v), true) => {
                let e = evidence(v, &gates, &dir, started_at, now());
                write_atomic(&dir.join(EVIDENCE), &serde_json::to_vec_pretty(&e).unwrap())?;
            }
            // A run without gates leaves no evidence, as firstmate's does not.
            (Some(_), false) => remove_if_present(&dir.join(EVIDENCE))?,
            (None, _) => {}
        }
        Ok(landing.outcome)
    }

    /// Run the gates of `task`'s repo on exactly `head`, for a round of the
    /// review loop. It keeps its files under [`ROUND_DIR`], away from a merge
    /// that runs meanwhile, and its evidence becomes the task's.
    pub async fn verify_head(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        head: &super::HeadToVerify,
    ) -> Result<Option<Evidence>, EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        let checkout = supervisor
            .tasks(&project)
            .await
            .map_err(core)?
            .into_iter()
            .find(|(_, w)| &w.task == task)
            .map(|(_, w)| w.assignment.repo.clone())
            .ok_or_else(|| EngineError::TaskNotFound(task.to_string()))?;
        let repo_name = checkout
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| EngineError::Invalid(format!("{} has no repo checkout", head.url)))?;
        let gates = GatesConfig::load(&ws.root.join(GATES_CONFIG))
            .map_err(core)?
            .repos
            .remove(&repo_name)
            .unwrap_or_default();
        if !gates.declared() {
            return Ok(None);
        }
        let dir = task_dir(ws, task);
        let scratch = dir.join(ROUND_DIR);
        let logs = quark_verify::logs_dir(&scratch);
        if logs.exists() {
            std::fs::remove_dir_all(&logs)?;
        }
        let _app = match gates.journeys {
            Some(_) => Some(self.app.lock().await),
            None => None,
        };
        let pipeline = NativePipeline::new(&scratch);
        pipeline.set_target(
            project.clone(),
            PipelineTarget {
                remote: quark_verify::forge_remote(&checkout, &head.repo).await,
                checkout,
                repo_name,
                base: head.base.clone(),
                tip: None,
                gates: gates.clone(),
                push_rebased: false,
                on_replay_conflict: quark_verify::ReplayConflict::Report,
                on_rebased: None,
            },
        );
        let started_at = now();
        let verdict = pipeline
            .verify(&Change {
                project,
                task: task.clone(),
                pull_request: Some(head.url.clone()),
                branch: head.branch.clone(),
                head: head.sha.clone(),
            })
            .await
            .map_err(core)?;
        let mut e = evidence(&verdict, &gates, &scratch, started_at, now());
        for a in e
            .gates
            .iter_mut()
            .flat_map(|g| g.cases.iter_mut())
            .flat_map(|c| c.artifacts.iter_mut())
        {
            a.id = format!("{ROUND_DIR}/{}", a.id);
        }
        write_atomic(&dir.join(EVIDENCE), &serde_json::to_vec_pretty(&e).unwrap())?;
        Ok(Some(e))
    }

    /// The forge reports `url` merged outside [`Self::merge`]: mark the task
    /// landed and record the merge, so the coordinator wakes for it as it
    /// does for its own merges. A cancelled or failed task lands too, as
    /// [`Self::merge`] lands it. A task that is gone, already done, or that
    /// opened another pull request is left alone.
    pub async fn merged_outside(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        url: &str,
    ) -> Result<(), EngineError> {
        self.merged_outside_with_left(supervisor, ws, task, url, &[])
            .await
    }

    /// As [`Self::merged_outside`], but when `left` names messages the
    /// worker had not answered or commits not in the merged head, the task
    /// is not completed: its worker and branch stay, so a running turn can
    /// finish and the leftovers can still be made, and the coordinator is
    /// told what was left instead of the merge landing cleanly.
    pub async fn merged_outside_with_left(
        &self,
        supervisor: &Supervisor,
        ws: &WorkspaceRef,
        task: &TaskId,
        url: &str,
        left: &[String],
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        let Some((record, worker)) = supervisor
            .tasks(&project)
            .await
            .map_err(core)?
            .into_iter()
            .find(|(_, w)| &w.task == task)
        else {
            return Ok(());
        };
        let opened = task_pull_requests(&record);
        if record.state == TaskState::Done
            || (!opened.is_empty() && !opened.iter().any(|pr| pr == url))
        {
            return Ok(());
        }
        if !left.is_empty() {
            if self
                .merge
                .record_outside(&project, Some(task), url)
                .await
                .map_err(core)?
            {
                self.merge
                    .record_merge_left(
                        &project,
                        task,
                        url,
                        &format!(
                            "{url} merged with {} still left: {}",
                            left.len(),
                            left.join("; ")
                        ),
                    )
                    .await
                    .map_err(core)?;
            }
            crate::clone_sync::after_merge(worker.assignment.repo.clone());
            return Ok(());
        }
        self.land_outside(supervisor, &project, &record, url)
            .await?;
        crate::clone_sync::after_merge(worker.assignment.repo.clone());
        Ok(())
    }

    /// Records that an automatic merge of `url` was held (or landed with
    /// leftovers), waking the coordinator with `reason`.
    pub async fn merge_held(
        &self,
        ws: &WorkspaceRef,
        task: Option<&TaskId>,
        url: &str,
        reason: &str,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        self.merge
            .record_merge_held(&project, task, url, reason)
            .await
            .map_err(core)
    }

    /// The forge reports `url` merged, a pull request the Project's
    /// coordinator opened itself: no task owns it, so only the merge is
    /// recorded, and the coordinator wakes for it as it does for a task's.
    pub async fn coordinator_merged(
        &self,
        ws: &WorkspaceRef,
        url: &str,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        if self
            .merge
            .record_outside(&project, None, url)
            .await
            .map_err(core)?
        {
            Ok(())
        } else {
            Err(EngineError::Command(format!(
                "the forge does not report {url} merged"
            )))
        }
    }

    /// `url` merged into `base`, not the default branch, and nothing will
    /// carry it on: the task stays open, and the coordinator wakes to get
    /// the change onto the default branch.
    pub async fn stranded(
        &self,
        ws: &WorkspaceRef,
        task: Option<&TaskId>,
        url: &str,
        base: &str,
        default_branch: &str,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        self.merge
            .record_stranded(
                &project,
                task,
                &quark_verify::Stranded {
                    pull_request: url.to_string(),
                    base: base.to_string(),
                    default_branch: default_branch.to_string(),
                },
            )
            .await
            .map_err(core)
    }

    /// `url` is stacked on `base`, whose pull request `below` was closed
    /// unmerged: record it, which wakes the coordinator to decide.
    pub async fn base_closed(
        &self,
        ws: &WorkspaceRef,
        task: Option<&TaskId>,
        closed: &quark_verify::BaseClosed,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        self.merge
            .record_base_closed(&project, task, closed)
            .await
            .map_err(core)
    }

    /// Record the merge first: a lost completion is retried, a lost record
    /// would leave the coordinator waiting. The task completes once none of
    /// its other pull requests is still open.
    async fn land_outside(
        &self,
        supervisor: &Supervisor,
        project: &ProjectId,
        record: &TaskRecord,
        url: &str,
    ) -> Result<(), EngineError> {
        if self
            .merge
            .record_outside(project, Some(&record.task), url)
            .await
            .map_err(core)?
            && self.rest_closed(record, url).await
        {
            supervisor
                .complete(project, &record.task)
                .await
                .map_err(core)?;
        }
        Ok(())
    }

    /// Whether every pull request `record` opened besides `url` is merged
    /// or closed, so merging `url` finishes the task. A stack's lower pull
    /// request merging leaves the task open for the ones above it. A failed
    /// read keeps the task open; the next merge report tries again.
    ///
    /// A worker still on the task (running, or waiting on its own
    /// question) is never finished by a merge: it may have merged a pull
    /// request it named mid-task and still have work to do, such as a
    /// deploy. Its `done` sends the task to review on its pull requests,
    /// and the merge lands it from there.
    async fn rest_closed(&self, record: &TaskRecord, url: &str) -> bool {
        if matches!(record.state, TaskState::Running | TaskState::NeedsDecision) {
            return false;
        }
        let rest: Vec<String> = task_pull_requests(record)
            .into_iter()
            .filter(|pr| pr != url)
            .collect();
        match self.merge.all_closed(&rest).await {
            Ok(closed) => closed,
            Err(e) => {
                tracing::warn!(task = %record.task, error = %e, "could not read the task's other pull requests");
                false
            }
        }
    }

    /// The Project's red-main episode waiting on a person, as its decision
    /// id and the question: whether to merge anyway while main is red.
    pub async fn red_main_question(
        &self,
        project: &ProjectId,
    ) -> Result<Option<(String, String)>, EngineError> {
        self.merge.restore().await.map_err(core)?;
        let guard = self.merge.guard();
        // No merge target yet: no episode, so no question.
        if guard.current_target(project).is_none() {
            return Ok(None);
        }
        // Read main afresh before asking: a repair since the last merge
        // closes the question here, and the words name the failures as
        // they stand now.
        let Some(ep) = guard.refresh_episode(project).await.map_err(core)? else {
            return Ok(None);
        };
        let Some(decision) = ep.decision.clone().filter(|d| !guard.is_answered(d)) else {
            return Ok(None);
        };
        // Name a target other than main, so the question is never read as
        // about main.
        let branch = match guard.current_target(project) {
            Some(t) if t.branch != "main" => format!("{} of {}", t.branch, t.repo),
            _ => "Main".to_string(),
        };
        let mut parts = Vec::new();
        for f in ep.failures() {
            let short: String = f.commit.chars().take(12).collect();
            let mut part = format!("`{}` failed on {short}", f.check);
            if let Some(title) = &f.title {
                if !title.is_empty() {
                    part.push_str(&format!(" ({title})"));
                }
            }
            if let Some(at) = &f.at {
                part.push_str(&format!(" on {at}"));
            }
            if ep.unverified.contains(&f.check) {
                part.push_str(" (could not be checked for a later pass)");
            }
            parts.push(part);
        }
        // Only claim no later run passed for checks the walk actually
        // checked; an unverified one says so in its own part instead.
        let since = if ep.unverified.is_empty() {
            match (&ep.tip, ep.tip.as_deref() == Some(ep.commit.as_str())) {
                (Some(tip), false) => {
                    let short: String = tip.chars().take(12).collect();
                    format!(
                        " {branch} has since moved to {short}, and no run of {} since then has passed.",
                        ep.checks.join(" or ")
                    )
                }
                _ => format!(" No later run of {} has passed.", ep.checks.join(" or ")),
            }
        } else if let Some(tip) = &ep.tip {
            if tip != &ep.commit {
                let short: String = tip.chars().take(12).collect();
                format!(" {branch} has since moved to {short}.")
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        Ok(Some((
            decision,
            format!(
                "{branch} is red: {}.{} Merges into it wait until each failure is repaired. \
                 Merge anyway until then?",
                parts.join("; "),
                since
            ),
        )))
    }

    /// A person answered the red-main decision: merges go ahead until main
    /// is green again.
    pub async fn override_red_main(&self, decision: &str) -> Result<(), EngineError> {
        self.merge.restore().await.map_err(core)?;
        self.merge.guard().answer(decision).await.map_err(core)
    }

    /// Whether `repo`'s `base` branch may be merged into without a full
    /// merge try: its newest checks pass, or a person overrode the
    /// red-main guardrail. Only the guard's reading of the base branch
    /// is spent; see [`GuardedMerge::base_clear`].
    pub async fn base_clear(
        &self,
        project_id: &str,
        repo: &str,
        base: &str,
    ) -> Result<bool, EngineError> {
        self.merge
            .base_clear(&ProjectId::new(project_id.to_string()), repo, base)
            .await
            .map_err(core)
    }

    /// Standing approval is recorded per repo in the event log.
    pub async fn set_standing_approval(
        &self,
        ws: &WorkspaceRef,
        repos: &[String],
        on: bool,
    ) -> Result<(), EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        self.merge
            .set_standing_approval(&project, repos, on)
            .await
            .map_err(core)
    }

    /// Whether each repo with recorded standing approval has it on.
    pub async fn standing_approvals(
        &self,
        ws: &WorkspaceRef,
    ) -> Result<Vec<StandingApproval>, EngineError> {
        let project = ProjectId::new(ws.project_id.clone());
        Ok(self
            .merge
            .standing_approvals(&project)
            .await
            .map_err(core)?
            .into_iter()
            .map(|(repo, on)| StandingApproval { repo, on })
            .collect())
    }

    /// Replace the gates config. A config that is not `quark.gates.v1` (or
    /// the older `fm.gates.v1`) is refused and the old one stays.
    pub fn set_gates(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        GatesConfig::parse(config).map_err(core)?;
        if !ws.root.is_dir() {
            return Err(EngineError::WorkspaceNotFound(ws.root.clone()));
        }
        write_atomic(&ws.root.join(GATES_CONFIG), config.as_bytes())
    }

    /// The last gate run's evidence for `task`, if its gates have run.
    pub fn gate_evidence(
        &self,
        ws: &WorkspaceRef,
        task: &TaskId,
    ) -> Result<Option<Evidence>, EngineError> {
        let path = task_dir(ws, task).join(EVIDENCE);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| EngineError::Parse(format!("{}: {e}", path.display())))
    }

    /// Adds a gate that ran elsewhere to the evidence of `task`'s round, with
    /// the files of its artifacts.
    pub fn keep_evidence(
        &self,
        ws: &WorkspaceRef,
        task: &TaskId,
        head: &str,
        mut gate: Gate,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<Evidence, EngineError> {
        let dir = task_dir(ws, task);
        let mut e = match self.gate_evidence(ws, task) {
            Ok(Some(e)) if e.head_sha.as_deref() == Some(head) => e,
            _ => super::new_evidence(head),
        };
        let scratch = dir.join(ROUND_DIR);
        for (id, bytes) in files {
            if !safe_relative(&id) {
                return Err(EngineError::Invalid(format!("no gate artifact {id:?}")));
            }
            let path = scratch.join(&id);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)?;
        }
        std::fs::create_dir_all(&dir)?;
        for a in gate.cases.iter_mut().flat_map(|c| c.artifacts.iter_mut()) {
            a.id = format!("{ROUND_DIR}/{}", a.id);
        }
        super::add_gate(&mut e, gate);
        write_atomic(&dir.join(EVIDENCE), &serde_json::to_vec_pretty(&e).unwrap())?;
        Ok(e)
    }

    /// The file of an artifact `task`'s evidence lists.
    pub fn gate_artifact(
        &self,
        ws: &WorkspaceRef,
        task: &TaskId,
        path: &str,
    ) -> Result<PathBuf, EngineError> {
        if !safe_relative(path) {
            return Err(EngineError::Invalid(format!("no gate artifact {path:?}")));
        }
        let e = self
            .gate_evidence(ws, task)?
            .ok_or_else(|| EngineError::TaskNotFound(task.to_string()))?;
        super::listed_artifact(&e, path)?;
        Ok(task_dir(ws, task).join(path))
    }
}

/// The workspace checkout a pull request no task owns merges from: the
/// repo named like the pull request's repository, else the workspace's only
/// repo.
fn untasked_checkout(ws: &WorkspaceRef, url: &str) -> Result<PathBuf, EngineError> {
    let name = url
        .split("/pull/")
        .next()
        .and_then(|repo| repo.rsplit('/').next())
        .filter(|n| !n.is_empty());
    if let Some(name) = name {
        if let Ok(p) = super::native_dispatch_engine::source_repo(&ws.root, Some(name)) {
            return Ok(p);
        }
    }
    super::native_dispatch_engine::source_repo(&ws.root, None)
}

/// A non-empty relative path of normal components only.
fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn task_dir(ws: &WorkspaceRef, task: &TaskId) -> PathBuf {
    ws.root.join(VERIFY_DIR).join(task.as_str())
}

fn verify_method(m: MergeMethod) -> quark_verify::MergeMethod {
    match m {
        MergeMethod::Squash => quark_verify::MergeMethod::Squash,
        MergeMethod::Merge => quark_verify::MergeMethod::Merge,
        MergeMethod::Rebase => quark_verify::MergeMethod::Rebase,
    }
}

fn core(e: CoreError) -> EngineError {
    match e {
        CoreError::NotFound(m) => EngineError::TaskNotFound(m),
        CoreError::Invalid(m) | CoreError::Refused(m) | CoreError::Unsupported(m) => {
            EngineError::Invalid(m)
        }
        CoreError::Unreachable(m) => EngineError::Unreachable(m),
        other => EngineError::Command(other.to_string()),
    }
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), EngineError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn state(passed: bool) -> GateState {
    if passed {
        GateState::Passed
    } else {
        GateState::Failed
    }
}

/// A verdict as gate evidence. Each declared gate is listed in run order;
/// one the run stopped before is skipped. Artifacts are the gate logs, by
/// their path relative to `dir`.
pub fn evidence(
    v: &quark_core::verify::Verdict,
    gates: &RepoGates,
    dir: &Path,
    started_at: String,
    completed_at: String,
) -> Evidence {
    use quark_core::verify::GateStage;
    let stage = |s: GateStage| v.stages.iter().find(|r| r.stage == s);
    let logs = quark_verify::logs_dir(dir);
    let log = |file: String| {
        let path = logs.join(&file);
        let size = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
        Some(EvidenceArtifact {
            id: format!("logs/{file}"),
            kind: ArtifactKind::Log,
            name: file,
            content_type: "text/plain".into(),
            size_bytes: Some(size),
            url: String::new(),
        })
    };
    let gate = |kind, result: Option<&quark_core::verify::StageResult>, cases| Gate {
        kind,
        state: result.map_or(GateState::Skipped, |r| state(r.passed)),
        summary: result.map(|r| r.summary.clone()),
        started_at: result.map(|_| started_at.clone()),
        completed_at: result.map(|_| completed_at.clone()),
        cases,
    };
    let mut out = Vec::new();

    if !gates.checks.is_empty() {
        let result = stage(GateStage::RepoChecks);
        // The checks run in order and stop at the first failure, so the
        // summary has one `name: outcome` part per check that ran.
        let parts: Vec<&str> = result.map_or(Vec::new(), |r| r.summary.split("; ").collect());
        let cases = gates
            .checks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let outcome = parts
                    .get(i)
                    .and_then(|p| p.strip_prefix(&format!("{}: ", c.name)));
                GateCase {
                    name: c.name.clone(),
                    state: outcome.map_or(GateState::Skipped, |o| state(o == "passed")),
                    duration_ms: None,
                    message: outcome.filter(|o| *o != "passed").map(str::to_string),
                    artifacts: outcome
                        .and_then(|_| log(quark_verify::check_log(&v.head, &c.name)))
                        .into_iter()
                        .collect(),
                }
            })
            .collect();
        out.push(gate(GateKind::Checks, result, cases));
    }

    if gates.journeys.is_some() {
        let result = stage(GateStage::Journeys);
        let cases = result
            .map(|r| {
                let prefix = quark_verify::journeys_log_prefix(&v.head);
                let mut files: Vec<String> = std::fs::read_dir(&logs)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with(&prefix))
                    .collect();
                files.sort();
                GateCase {
                    name: "journeys".into(),
                    state: state(r.passed),
                    duration_ms: None,
                    message: (!r.passed).then(|| r.summary.clone()),
                    artifacts: files.into_iter().filter_map(log).collect(),
                }
            })
            .into_iter()
            .collect();
        out.push(gate(GateKind::Journeys, result, cases));
    }

    if gates.holdout.is_some() {
        let result = stage(GateStage::Holdout);
        // Holdout cases carry only a category and pass or fail.
        let cases = result
            .map(|r| {
                let categories: Option<Vec<GateCase>> = r
                    .summary
                    .split("; ")
                    .map(|p| {
                        let (name, outcome) = p.split_once(": ")?;
                        matches!(outcome, "passed" | "failed").then(|| GateCase {
                            name: name.to_string(),
                            state: state(outcome == "passed"),
                            duration_ms: None,
                            message: None,
                            artifacts: Vec::new(),
                        })
                    })
                    .collect();
                categories.unwrap_or_default()
            })
            .unwrap_or_default();
        out.push(gate(GateKind::Holdout, result, cases));
    }

    Evidence {
        head_sha: Some(v.head.clone()),
        state: state(v.passed()),
        stale: false,
        started_at: Some(started_at.clone()),
        completed_at: Some(completed_at.clone()),
        gates: out,
    }
}

/// Every pull request the task reported, in order; the newest alone for a
/// record written before tasks kept them all.
fn task_pull_requests(record: &TaskRecord) -> Vec<String> {
    let mut prs = record.pull_requests.clone();
    if let Some(pr) = &record.pull_request {
        if !prs.contains(pr) {
            prs.push(pr.clone());
        }
    }
    prs
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::verify::{GateStage, StageResult, Verdict};
    use quark_verify::{CheckGate, HoldoutGate};

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn evidence_lists_each_declared_gate_and_its_logs() {
        let dir = tempfile::tempdir().unwrap();
        let logs = quark_verify::logs_dir(dir.path());
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join(quark_verify::check_log(HEAD, "lint")), "ok\n").unwrap();
        std::fs::write(logs.join(quark_verify::check_log(HEAD, "test")), "no\n").unwrap();
        let check = |name: &str| CheckGate {
            name: name.into(),
            run: "true".into(),
            timeout_s: None,
        };
        let gates = RepoGates {
            checks: vec![check("lint"), check("test"), check("e2e")],
            journeys: None,
            holdout: Some(HoldoutGate {
                repo: "/h.git".into(),
                git_ref: None,
                path: None,
                timeout_s: None,
            }),
        };
        let v = Verdict {
            head: HEAD.into(),
            stages: vec![StageResult {
                stage: GateStage::RepoChecks,
                passed: false,
                summary: "lint: passed; test: failed (exit 1)".into(),
            }],
            conflict: None,
        };
        let e = evidence(&v, &gates, dir.path(), "a".into(), "b".into());
        assert_eq!(
            (e.state, e.head_sha.as_deref()),
            (GateState::Failed, Some(HEAD))
        );
        let checks = &e.gates[0];
        let states: Vec<_> = checks.cases.iter().map(|c| c.state).collect();
        assert_eq!(
            states,
            vec![GateState::Passed, GateState::Failed, GateState::Skipped]
        );
        assert_eq!(checks.cases[1].message.as_deref(), Some("failed (exit 1)"));
        let a = &checks.cases[0].artifacts[0];
        assert_eq!(
            a.id,
            format!("logs/{}", quark_verify::check_log(HEAD, "lint"))
        );
        assert_eq!(a.size_bytes, Some(3));
        assert!(checks.cases[2].artifacts.is_empty());
        // The run stopped before the holdout gate.
        assert_eq!(e.gates[1].kind, GateKind::Holdout);
        assert_eq!(e.gates[1].state, GateState::Skipped);

        let v = Verdict {
            head: HEAD.into(),
            stages: vec![StageResult {
                stage: GateStage::Holdout,
                passed: false,
                summary: "auth: passed; billing: failed".into(),
            }],
            conflict: None,
        };
        let gates = RepoGates {
            checks: Vec::new(),
            ..gates
        };
        let e = evidence(&v, &gates, dir.path(), "a".into(), "b".into());
        let cases: Vec<_> = e.gates[0]
            .cases
            .iter()
            .map(|c| (c.name.as_str(), c.state, c.message.is_none()))
            .collect();
        assert_eq!(
            cases,
            vec![
                ("auth", GateState::Passed, true),
                ("billing", GateState::Failed, true)
            ]
        );
    }
}
