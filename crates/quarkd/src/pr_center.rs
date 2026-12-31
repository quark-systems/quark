//! Keeps the PR center's projection current and applies standing approval.
//!
//! On a timer, records a row for every pull request a task reports, reads
//! each one that is still open (or never read) from its forge, and projects
//! the result. Merged and closed pull requests are read once more and then
//! left alone, so the forge is only polled for live work.
//!
//! Each refresh also reads the owning task's verification gate results
//! (ADR-15) into the pull request's `evidence`.
//!
//! A pull request merged outside the engine (on the forge, or by its own
//! worker) is handed to the engine once per daemon run, so the task lands
//! and the coordinator hears of the merge.
//!
//! Standing approval: for each Project that has it on, every open pull
//! request that is mergeable, green and not held by a review is merged
//! through the engine's guarded merge. A head the merge refuses for good
//! (failed gates or checks, a conflict) is tried once, so the refusal is
//! not repeated until the pull request moves, and is logged as a warning.
//! A head refused only because its base branch is failing is tried again
//! on the backoff below, keeping its wait's `since` while the base stays
//! red. A repeat asks only how the base stands (one question per
//! Project, repo and base branch in a pass, through the guard's own
//! reading of the base's tip and checks) and runs the merge only when
//! the base is no longer failing or a person overrode it, so a still-red
//! base costs no fetch, gates, rebase or push. A first try of a new head
//! is not gated: a change that itself turns the base green must get
//! through while the base is red. The merge itself still refuses while
//! the base is red, and only the guard lets a try through once the base
//! passes or a person overrode it.
//!
//! A try that ends on its own is tried again without anyone asking, and is
//! logged as information, not trouble: the merge pushed a rebased head that
//! waits for its checks (the new head is tried once they pass), checks were
//! still running, main moved under the gates, or a read or write failed
//! before anything was decided. The same head is tried again after
//! [`RETRY_AFTER`], doubling up to [`RETRY_MAX`], and from the
//! [`QUIET_TRIES`]th try that ends this way it is logged as a warning.
//!
//! The user can also ask the coordinator to merge one pull request
//! ([`request_merge`]). It is then merged here like one under standing
//! approval, but as the user's own merge: no cooldown, review or worker
//! message holds it. The ask covers the head it was made for and the same
//! change brought up to date; a different change, or a lasting refusal, ends
//! it and wakes the coordinator.
//!
//! A merge refused because the change conflicts with its base asks the pull
//! request's worker to resolve it, once per head.
//!
//! An open pull request that conflicts with its base or has a failed check
//! cannot merge until someone acts, so its worker is told, once per head.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use quark_systems::{
    ChecksState, MergeWaitKind, Mergeability, PullRequest, PullRequestState, Review, ReviewState,
    TaskMessageStatus,
};

use crate::engine::{EngineAdapter, EngineError, WorkspaceRef};
use crate::forge::{Forge, ForgeError};
use crate::store::{PrOwner, Store, StoreError};

/// How long standing approval waits before it tries a head again after a
/// try that ended on its own; doubled for each such try.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The longest it waits between tries of one head.
pub const RETRY_MAX: Duration = Duration::from_secs(15 * 60);
/// From this many tries of one head that all ended on their own, each
/// further one is reported as trouble.
pub const QUIET_TRIES: u32 = 3;
/// How long an automatic merge may wait on a hold (an unanswered message
/// or local commits past the head) before the coordinator is told once
/// what holds it. The merge still waits after that.
pub const HOLD_REPORT_AFTER: Duration = Duration::from_secs(30 * 60);
/// What a wait on a failing base branch says, from a merge try or from
/// the base question alone.
const MAIN_FAILING_TEXT: &str =
    "The base branch is failing. Quark will try again once it passes, or you can merge by hand.";

/// Standing approval's tries of one head.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    /// Tries that ended on their own, with no merge and no lasting refusal.
    unfinished: u32,
    /// When to try again; `None` while a try runs, and once the head merged
    /// or was refused for good.
    again: Option<Instant>,
    /// The last try was refused only because the base branch was failing:
    /// a repeat asks how the base stands before trying again. Kept here
    /// as well as in the stored wait, because a hold (an unanswered
    /// message, unpushed commits) or a requested review replaces or
    /// clears that wait while the head is still refused for the base.
    main_failing: bool,
}

pub struct PrCenter {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    forge: Arc<dyn Forge>,
    /// Standing approval's tries, by `(pull request id, head sha)`.
    attempted: Mutex<HashMap<(String, String), Attempt>>,
    /// A last-try wait a temporary hold overwrote, by `(pull request id,
    /// head sha)`, restored when the hold clears so the reason survives.
    preserved_waits: Mutex<HashMap<(String, String), crate::store::MergeWaitRow>>,
    /// [`RETRY_AFTER`], unless set otherwise.
    retry_after: Duration,
    /// `(pull request id, head sha, problem)` its worker was told of.
    flagged: Mutex<HashSet<(String, String, &'static str)>>,
    /// `(pull request id, head sha)` whose uncommitted changes the
    /// coordinator was already told of.
    mentioned_uncommitted: Mutex<HashSet<(String, String)>>,
    /// `(pull request id, head sha)` whose unanswered messages the
    /// coordinator was told would never be answered.
    told_unanswered: Mutex<HashSet<(String, String)>>,
    /// When leftovers were first seen still unknown, by pull request id:
    /// a merge that cannot be told is let finish after the report limit.
    leftovers_unknown_since: Mutex<HashMap<String, Instant>>,
    /// Pull requests whose unknown leftovers were already reported.
    leftovers_unknown_reported: Mutex<HashSet<String>>,
    /// [`HOLD_REPORT_AFTER`], unless set otherwise.
    hold_report_after: Duration,
    /// When GitHub is limiting requests, for standing approval.
    limiting: Arc<dyn Fn() -> Option<std::time::Instant> + Send + Sync>,
    /// Now, for the merge cooldown's expiry; the real clock unless set.
    now: Arc<dyn Fn() -> time::OffsetDateTime + Send + Sync>,
}

/// How the leftovers of a merged pull request stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftoversState {
    /// Nothing is left: messages answered or unanswerable, commits made.
    Made,
    /// Work is still left and can still be made.
    Still,
    /// A check could not be made (no worktree answer, head unfetchable).
    Unknown,
    /// The worker's host could not be asked and no kept answer exists:
    /// ends at the report limit, like a host-unasked merge hold.
    HostUnasked,
}

/// How a worker's new round stands, for [`PrCenter::unfinished_round`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoundState {
    /// No new round: the newest report is not `working` after a `done`.
    NoRound,
    /// A new round is unfinished and its worker can still answer.
    Still,
    /// A new round is unfinished, but its worker can no longer answer.
    Gone,
    /// The engine no longer knows the task.
    TaskGone,
    /// The round could not be told.
    Unknown,
}

/// What stands between an automatic merge and the merge.
#[derive(Debug, Default)]
struct MergeHolds {
    /// Reasons the merge must wait: unanswered messages, local commits
    /// past the head, or a check that could not be made.
    blocking: Vec<String>,
    /// Uncommitted changes in the worktree: mentioned, not held for,
    /// and never a reason to keep a task open.
    uncommitted: bool,
    /// A check (messages or local work) could not be made.
    unknown: bool,
    /// The worktree check could not be made because the worker's host
    /// could not be asked (asleep, older relay, lost link) and no kept
    /// answer exists. Bounded: held only until `hold_report_after`,
    /// then told and let go, unlike every other hold.
    host_unasked: bool,
    /// Messages the worker has not answered and cannot answer any
    /// more: its worker finished, failed or was replaced.
    unanswerable: Vec<String>,
}

impl MergeHolds {
    /// Every reason, with the host sentence added only here, when the
    /// host could not be asked: `blocking` itself never carries it,
    /// so a hold's kind is decided by `host_unasked` and the count
    /// of other reasons, never by reading text.
    fn reasons(&self) -> Vec<String> {
        let mut out = self.blocking.clone();
        if self.host_unasked {
            out.push(
                "worker host could not be asked whether the worker has unpushed \
                 commits: waiting to check again"
                    .to_string(),
            );
        }
        out
    }

    /// The reasons to name when a merge lands with work left.
    /// Uncommitted changes are left out: they are mentioned once
    /// separately and never keep a task open.
    fn left(&self) -> Vec<String> {
        self.reasons()
    }

    /// Whether the only reason is the host could not be asked.
    fn host_only(&self) -> bool {
        self.host_unasked && self.blocking.is_empty() && !self.unknown
    }
}

impl PrCenter {
    pub fn new(store: Arc<Store>, engine: Arc<dyn EngineAdapter>, forge: Arc<dyn Forge>) -> Self {
        Self {
            store,
            engine,
            forge,
            attempted: Mutex::default(),
            preserved_waits: Mutex::default(),
            retry_after: RETRY_AFTER,
            flagged: Mutex::default(),
            mentioned_uncommitted: Mutex::default(),
            told_unanswered: Mutex::default(),
            leftovers_unknown_since: Mutex::default(),
            leftovers_unknown_reported: Mutex::default(),
            hold_report_after: HOLD_REPORT_AFTER,
            limiting: Arc::new(quark_gh::limiting_until),
            now: Arc::new(time::OffsetDateTime::now_utc),
        }
    }

    /// The clock the merge cooldown reads (tests).
    pub fn now_for_tests(
        mut self,
        now: impl Fn() -> time::OffsetDateTime + Send + Sync + 'static,
    ) -> Self {
        self.now = Arc::new(now);
        self
    }

    /// Report GitHub as limiting until the given instant (tests).
    pub fn limiting_until(mut self, until: Option<std::time::Instant>) -> Self {
        self.limiting = Arc::new(move || until);
        self
    }

    /// Wait `after` (doubled per try, up to [`RETRY_MAX`]) before standing
    /// approval tries a head again.
    pub fn retry_after(mut self, after: Duration) -> Self {
        self.retry_after = after;
        self
    }

    /// Tell the coordinator once a hold has lasted at least `after`.
    pub fn hold_report_after(mut self, after: Duration) -> Self {
        self.hold_report_after = after;
        self
    }

    /// One pass: discover, read from the forge, then merge what standing
    /// approval allows.
    pub async fn refresh(&self) {
        let store = self.store.clone();
        let targets = match tokio::task::spawn_blocking(move || store.ensure_pull_requests()).await
        {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing pull requests failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "pull request listing panicked");
                return;
            }
        };
        for t in targets {
            if let Err(e) = sync(&self.store, self.forge.as_ref(), &t.id, &t.url).await {
                tracing::debug!(pr = %t.url, error = %e, "pull request not refreshed");
            }
            if let Err(e) = self.evidence(&t.id).await {
                tracing::debug!(pr = %t.url, error = %e, "gate evidence not refreshed");
            }
            self.warm_host(&t).await;
        }
        // merged_outside first: a merge that lands with leftovers marks
        // them, so finish_landed does not finish its task; then clear
        // leftovers whose work has been made, before finishing.
        self.merged_outside().await;
        self.clear_leftovers().await;
        self.finish_landed().await;
        self.coordinator_merges().await;
        self.stranded().await;
        self.abandoned().await;
        self.tell_workers().await;
        self.retargets().await;
        self.bases_closed().await;
        self.merge_requests().await;
        self.standing_approval().await;
    }

    /// Tells the engine of each merged pull request it has not heard of
    /// from here, once for every task the merge finishes: its owner and any
    /// task that worked on it (a review, a rebase); and once more when the
    /// rest of that task's pull requests are out of the way. The engine ignores
    /// merges it made or already knows, so this only matters for merges
    /// made outside it; a failed call is retried next pass.
    async fn merged_outside(&self) {
        let store = self.store.clone();
        let merged = match tokio::task::spawn_blocking(move || store.merged_with_task()).await {
            Ok(Ok(m)) => m,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing merged pull requests failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "merged pull request listing panicked");
                return;
            }
        };
        for (task_id, owner, landed) in merged {
            let pr = &owner.pull_request;
            let Ok((ws, task)) = owner_target(&owner) else {
                continue;
            };
            // The store remembers tellings across restarts, so a merge
            // already told (or merged before this was recorded) is not
            // told again. A store error means "not told" to nobody: log
            // it and leave this pass, rather than reporting again.
            let state = match tokio::task::spawn_blocking({
                let store = self.store.clone();
                let pr_id = pr.id.clone();
                let task_id = task_id.clone();
                move || store.merge_tell_state(&pr_id, &task_id, landed)
            })
            .await
            {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    tracing::warn!(pr = %pr.url, error = %e, "merge telling not read");
                    continue;
                }
                Err(e) => {
                    tracing::warn!(pr = %pr.url, error = %e, "merge telling read panicked");
                    continue;
                }
            };
            if state.told || (state.has_open_sibling && state.other.is_some()) {
                continue;
            }
            // The pull request landed anyway (a person merged it, or it
            // merged on the forge): name what the worker still has open,
            // so the coordinator hears of it instead of the work vanishing.
            // A task with another open pull request hears of this merge at
            // once, with no leftovers named or recorded: its messages are
            // about that work, and the engine does not finish the task
            // while the other pull request is open. A merge from before
            // the hold rules is told the same way.
            // Leftovers given up as unknowable (`Unknown` in
            // `clear_leftovers`): the report went out and the
            // leftovers were cleared, but the engine may still owe
            // a clean telling (its telling failed, or this is a
            // task the give-up did not tell). Tell cleanly, without
            // looking at the leftovers again.
            let left = if self.leftovers_unknown_told(&pr.id).await
                || state.has_open_sibling
                || state.pre_feature
            {
                Vec::new()
            } else {
                self.merge_left(&owner).await
            };
            // Recording leftovers moves `landed` back, so a merge told
            // as landed and still left with the same work is not told
            // again; one whose leftovers have been made is told cleanly.
            if state.other == Some(true) && !left.is_empty() {
                continue;
            }
            if !left.is_empty() {
                let store = self.store.clone();
                let id = pr.id.clone();
                let text = left.join("\n");
                match tokio::task::spawn_blocking(move || store.mark_merge_left(&id, &text)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(pr = %pr.url, error = %e, "leftovers not marked")
                    }
                    Err(e) => {
                        tracing::warn!(pr = %pr.url, error = %e, "leftovers marking panicked")
                    }
                }
            }
            match self
                .engine
                .pull_request_merged_with_left(&ws, &task, &pr.url, &left)
                .await
            {
                Ok(()) => {
                    let store = self.store.clone();
                    let pr_id = pr.id.clone();
                    let task_id = task_id.clone();
                    match tokio::task::spawn_blocking(move || {
                        store.mark_merge_told_for_task(&pr_id, &task_id, landed)
                    })
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(pr = %pr.url, error = %e, "merge telling not recorded")
                        }
                        Err(e) => {
                            tracing::warn!(pr = %pr.url, error = %e, "merge telling not recorded")
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(pr = %pr.url, error = %e, "engine not told of a merge")
                }
            }
        }
    }

    /// Whether the coordinator was already told this pull request's
    /// worker host could not be asked. In the store, so a restart
    /// does not tell it again. A read error is treated as "not told
    /// yet" only by the caller logging it: here it is `false`, and
    /// the telling is retried next pass.
    async fn host_unasked_told(&self, pr_id: &str) -> bool {
        let store = self.store.clone();
        let id = pr_id.to_string();
        match tokio::task::spawn_blocking(move || store.host_unasked_told(&id)).await {
            Ok(Ok(told)) => told,
            Ok(Err(e)) => {
                tracing::warn!(pr = %pr_id, error = %e, "host-unasked telling not read");
                false
            }
            Err(e) => {
                tracing::warn!(pr = %pr_id, error = %e, "host-unasked telling read panicked");
                false
            }
        }
    }

    /// What the store knows about `owner`'s pull request telling,
    /// via [`Store::merge_tell_state`]. A read error is `None`, not
    /// a verdict: callers fall through to the telling path, which
    /// still finishes the task after the report limit, so a read
    /// error never keeps a task open for good.
    async fn merge_tell_state(&self, owner: &PrOwner) -> Option<crate::store::MergeTellState> {
        let t = owner.task.as_ref()?;
        let store = self.store.clone();
        let (project_id, engine_id, pr_id) = (
            t.project_id.clone(),
            t.engine_id.clone(),
            owner.pull_request.id.clone(),
        );
        let Ok(Ok(Some(task_id))) =
            tokio::task::spawn_blocking(move || store.task_id_for_engine(&project_id, &engine_id))
                .await
        else {
            return None;
        };
        let store = self.store.clone();
        match tokio::task::spawn_blocking(move || store.merge_tell_state(&pr_id, &task_id, false))
            .await
        {
            Ok(Ok(state)) => Some(state),
            _ => None,
        }
    }

    /// Whether `owner`'s task has another synced open pull request.
    async fn has_open_sibling(&self, owner: &PrOwner) -> bool {
        self.merge_tell_state(owner)
            .await
            .is_some_and(|s| s.has_open_sibling)
    }

    /// Whether this pull request merged before the hold rules.
    async fn is_pre_feature(&self, owner: &PrOwner) -> bool {
        self.merge_tell_state(owner)
            .await
            .is_some_and(|s| s.pre_feature)
    }

    /// Records that the coordinator was told this pull request's
    /// worker host could not be asked.
    async fn mark_host_unasked_told(&self, pr_id: &str) {
        let store = self.store.clone();
        let id = pr_id.to_string();
        match tokio::task::spawn_blocking(move || store.mark_host_unasked_told(&id)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(pr = %pr_id, error = %e, "host-unasked telling not recorded")
            }
            Err(e) => {
                tracing::warn!(pr = %pr_id, error = %e, "host-unasked telling not recorded")
            }
        }
    }

    /// Whether this pull request's leftovers are settled: made, given up
    /// as unknowable, or its task was cancelled. In the store, so a
    /// restart does not look at them again.
    async fn leftovers_unknown_told(&self, pr_id: &str) -> bool {
        let store = self.store.clone();
        let id = pr_id.to_string();
        match tokio::task::spawn_blocking(move || store.leftovers_unknown_told(&id)).await {
            Ok(Ok(told)) => told,
            _ => false,
        }
    }

    /// Records that this pull request's leftovers are settled, never to
    /// be looked at again.
    async fn mark_leftovers_unknown_told(&self, pr_id: &str) {
        let store = self.store.clone();
        let id = pr_id.to_string();
        match tokio::task::spawn_blocking(move || store.mark_leftovers_unknown_told(&id)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(pr = %pr_id, error = %e, "unknown-leftovers telling not recorded")
            }
            Err(e) => {
                tracing::warn!(pr = %pr_id, error = %e, "unknown-leftovers telling not recorded")
            }
        }
    }

    /// Records a clean telling of `owner`'s merge, in the `landed`
    /// state the merge has now that its leftovers are cleared. A
    /// lookup failure records nothing, so `merged_outside` tells
    /// (and records) it instead.
    async fn record_clean_tell(&self, owner: &PrOwner) {
        let Some(t) = owner.task.as_ref() else { return };
        let (project_id, engine_id, pr_id) = (
            t.project_id.clone(),
            t.engine_id.clone(),
            owner.pull_request.id.clone(),
        );
        let store = self.store.clone();
        let Ok(Ok(Some(task_id))) =
            tokio::task::spawn_blocking(move || store.task_id_for_engine(&project_id, &engine_id))
                .await
        else {
            return;
        };
        let store = self.store.clone();
        let tid = task_id.clone();
        let Ok(Ok(landed)) = tokio::task::spawn_blocking(move || store.task_landed(&tid)).await
        else {
            return;
        };
        let store = self.store.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store.mark_merge_told_for_task(&pr_id, &task_id, landed)
        })
        .await;
    }

    /// Ask a worker host about an open or draft pull request's head
    /// while it is connected and the worker's turn is over, so a
    /// trusted answer exists when the host goes to sleep before
    /// checks turn green. The engine (supervisor) decides whether an
    /// ask costs anything; this calls it on every refresh, and a
    /// draft marked ready after its worker stopped is included.
    async fn warm_host(&self, target: &crate::store::PrSyncTarget) {
        if !matches!(
            target.state,
            quark_systems::PullRequestState::Open | quark_systems::PullRequestState::Draft
        ) {
            return;
        }
        let store = self.store.clone();
        let id = target.id.clone();
        let Ok(Ok(owner)) =
            tokio::task::spawn_blocking(move || store.pull_request_owner(&id)).await
        else {
            return;
        };
        let Some(head) = owner.pull_request.head_sha.clone() else {
            return;
        };
        let Ok((ws, task)) = owner_target(&owner) else {
            return;
        };
        let query = self.local_work_query(&owner, &head).await;
        if let Err(e) = self
            .engine
            .warm_host_local_work(&ws, &task, &head, &query)
            .await
        {
            tracing::debug!(pr = %target.url, error = %e, "worker host not asked yet");
        }
    }

    /// What the local-work check already knows about `head` of
    /// `owner`'s pull request: heads Quark rebased from, and its base
    /// branch. A failed read falls back to no knowledge, which is the
    /// conservative check, not an assumed-clean one.
    async fn local_work_query(
        &self,
        owner: &PrOwner,
        head: &str,
    ) -> quark_worktree::checks::LocalWorkQuery {
        let store = self.store.clone();
        let (url, head) = (owner.pull_request.url.clone(), head.to_string());
        let rebased_from = tokio::task::spawn_blocking(move || store.rebased_from(&url, &head))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        quark_worktree::checks::LocalWorkQuery {
            rebased_from,
            base: owner.pull_request.base_ref.clone(),
        }
    }

    /// Tells each Project's coordinator of a merged pull request it opened
    /// itself. No task owns those, so nothing else would wake it, and work
    /// it held for the merge would wait for good. Told once; a failed call is
    /// retried next pass.
    async fn coordinator_merges(&self) {
        let store = self.store.clone();
        let merged =
            match tokio::task::spawn_blocking(move || store.coordinator_merges_untold()).await {
                Ok(Ok(m)) => m,
                Ok(Err(e)) => {
                    tracing::error!(error = %e, "listing coordinator merges failed");
                    return;
                }
                Err(e) => {
                    tracing::error!(error = %e, "coordinator merge listing panicked");
                    return;
                }
            };
        for m in merged {
            let Some(root) = m.workspace_path.as_ref() else {
                continue;
            };
            let ws = WorkspaceRef {
                project_id: m.project_id.clone(),
                root: root.into(),
            };
            if let Err(e) = self
                .engine
                .coordinator_pull_request_merged(&ws, &m.url)
                .await
            {
                tracing::warn!(pr = %m.url, error = %e, "coordinator not told of a merge");
                continue;
            }
            let store = self.store.clone();
            let id = m.id.clone();
            match tokio::task::spawn_blocking(move || store.mark_merge_told(&id)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!(pr = %m.url, error = %e, "merge not marked told"),
                Err(e) => tracing::warn!(pr = %m.url, error = %e, "merge marking panicked"),
            }
        }
    }

    /// Finishes the tasks whose pull request landed since a forge read: one
    /// merged into another branch lands when that branch's pull request
    /// merges later.
    async fn finish_landed(&self) {
        let store = self.store.clone();
        match tokio::task::spawn_blocking(move || store.finish_landed()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!(error = %e, "finishing landed tasks failed"),
            Err(e) => tracing::error!(error = %e, "finishing landed tasks panicked"),
        }
    }

    /// Tells the engine of each merge that missed the default branch, so the
    /// coordinator learns the change never landed instead of starting work
    /// that waited on it. Told once; a failed call is retried next pass.
    async fn stranded(&self) {
        let store = self.store.clone();
        let stranded = match tokio::task::spawn_blocking(move || store.stranded_untold()).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing stranded merges failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "stranded merge listing panicked");
                return;
            }
        };
        for s in stranded {
            let Some(root) = s.workspace_path.as_ref() else {
                continue;
            };
            let ws = WorkspaceRef {
                project_id: s.project_id.clone(),
                root: root.into(),
            };
            tracing::warn!(pr = %s.url, base = %s.base, "merge missed the default branch");
            if let Err(e) = self
                .engine
                .pull_request_stranded(&ws, s.task.as_deref(), &s.url, &s.base, &s.default_branch)
                .await
            {
                tracing::warn!(pr = %s.url, error = %e, "coordinator not told of a stranded merge");
                continue;
            }
            let store = self.store.clone();
            let id = s.id.clone();
            match tokio::task::spawn_blocking(move || store.mark_stranded_told(&id)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!(pr = %s.url, error = %e, "stranded merge not marked"),
                Err(e) => tracing::warn!(pr = %s.url, error = %e, "stranded marking panicked"),
            }
        }
    }

    /// Fails each task in review whose every pull request was closed
    /// unmerged: nothing is left for it to land, so it would otherwise stay
    /// in review for good. Failing it wakes the coordinator. A failed call
    /// is retried next pass; the engine ignores a task already finished.
    async fn abandoned(&self) {
        let store = self.store.clone();
        let tasks = match tokio::task::spawn_blocking(move || store.abandoned_tasks()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing abandoned tasks failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "abandoned task listing panicked");
                return;
            }
        };
        for a in tasks {
            let Some(root) = a.task.workspace_path.as_ref() else {
                continue;
            };
            let ws = WorkspaceRef {
                project_id: a.task.project_id.clone(),
                root: root.into(),
            };
            tracing::info!(task = %a.task.engine_id, "every pull request closed unmerged; failing the task");
            if let Err(e) = self
                .engine
                .pull_requests_closed(&ws, &a.task.engine_id, &a.urls)
                .await
            {
                tracing::warn!(task = %a.task.engine_id, error = %e, "task not failed for its closed pull requests");
            }
        }
    }

    /// Tells each worker whose open pull request sits on a branch whose own
    /// pull request already merged to retarget it, before a merge strands
    /// it. Once per pull request and base.
    async fn retargets(&self) {
        let store = self.store.clone();
        let list = match tokio::task::spawn_blocking(move || store.needing_retarget()).await {
            Ok(Ok(l)) => l,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing pull requests to retarget failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "retarget listing panicked");
                return;
            }
        };
        for r in list {
            let pr = &r.owner.pull_request;
            let key = (pr.id.clone(), r.base.clone(), "retarget");
            if self.flagged.lock().unwrap().contains(&key) {
                continue;
            }
            let Ok((ws, task)) = owner_target(&r.owner) else {
                continue;
            };
            let message = retarget_message(&pr.url, &r.base, &r.default_branch);
            let start_id = crate::generation_recorder::note_quark_start(
                self.store.clone(),
                ws.project_id.clone(),
                task.clone(),
                "pr_center",
                quark_systems::GenerationCause::Wake,
            )
            .await;
            match self
                .engine
                .send_message(&ws, &task, &message, start_id)
                .await
            {
                Ok(()) => {
                    tracing::info!(pr = %pr.url, "told the worker to retarget");
                    self.flagged.lock().unwrap().insert(key);
                }
                Err(e) => tracing::warn!(pr = %pr.url, error = %e, "worker not told to retarget"),
            }
        }
    }

    /// Wakes the coordinator for each open pull request whose base branch's
    /// pull request was closed unmerged. Quark does not retarget it (its
    /// branch still carries the closed one's commits): the coordinator or a
    /// person decides. Once per pull request and base while quarkd runs.
    async fn bases_closed(&self) {
        let store = self.store.clone();
        let list = match tokio::task::spawn_blocking(move || store.base_closed()).await {
            Ok(Ok(l)) => l,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing pull requests on a closed base failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "closed base listing panicked");
                return;
            }
        };
        for b in list {
            let pr = &b.owner.pull_request;
            let key = (pr.id.clone(), b.base.clone(), "base_closed");
            if self.flagged.lock().unwrap().contains(&key) {
                continue;
            }
            let (ws, task) = match owner_target(&b.owner) {
                Ok((ws, task)) => (ws, Some(task)),
                Err(_) => {
                    let store = self.store.clone();
                    let project_id = pr.project_id.clone();
                    let root = tokio::task::spawn_blocking(move || store.get_project(&project_id))
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .and_then(|p| p.workspace_path);
                    let Some(root) = root else { continue };
                    (
                        WorkspaceRef {
                            project_id: pr.project_id.clone(),
                            root: root.into(),
                        },
                        None,
                    )
                }
            };
            match self
                .engine
                .pull_request_base_closed(
                    &ws,
                    task.as_deref(),
                    &pr.url,
                    &b.base,
                    &b.below,
                    &b.default_branch,
                )
                .await
            {
                Ok(()) => {
                    tracing::info!(pr = %pr.url, below = %b.below, "told the coordinator its base was closed");
                    self.flagged.lock().unwrap().insert(key);
                }
                Err(e) => {
                    tracing::warn!(pr = %pr.url, error = %e, "coordinator not told of a closed base")
                }
            }
        }
    }

    /// Reads the owning task's gate results into the pull request.
    async fn evidence(&self, id: &str) -> Result<(), PrError> {
        let store = self.store.clone();
        let pid = id.to_string();
        let owner = tokio::task::spawn_blocking(move || store.pull_request_owner(&pid))
            .await
            .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??;
        let Ok((ws, task)) = owner_target(&owner) else {
            return Ok(());
        };
        let evidence = self.engine.gate_evidence(&ws, &task).await?;
        let store = self.store.clone();
        let pid = id.to_string();
        tokio::task::spawn_blocking(move || store.apply_evidence(&pid, evidence))
            .await
            .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??;
        Ok(())
    }

    /// Sends each pull request's worker what stands in its way. A failed
    /// send is retried next pass.
    async fn tell_workers(&self) {
        let store = self.store.clone();
        let stuck = match tokio::task::spawn_blocking(move || store.needing_worker()).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing stuck pull requests failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "stuck pull request listing panicked");
                return;
            }
        };
        for owner in stuck {
            let pr = &owner.pull_request;
            // A head Quark rebased is new to the worker too: say so in
            // the next message it is already owed, never as its own
            // wake-up, and never over a head it already knows.
            let rebase_note = match &pr.head_sha {
                Some(head) => {
                    let store = self.store.clone();
                    let (url, head) = (pr.url.clone(), head.clone());
                    tokio::task::spawn_blocking(move || store.latest_rebase(&url, &head))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .flatten()
                        .map(|(from, to)| {
                            format!(
                                "\n\nQuark rebased this branch from {from} to {to} and pushed \
                                 the rebased head. Your worktree may still be on the old head. \
                                 Only if `git status` is clean and HEAD is {from}, fetch and \
                                 reset to the rebased head (`git fetch origin {to} && git reset --hard {to}`). \
                                 Otherwise keep your work: commit it, then move it onto the rebased \
                                 head with `git rebase --onto {to} {from}`, and do not push over {to}."
                            )
                        })
                }
                None => None,
            };
            let threaded: std::collections::HashSet<String> = {
                let store = self.store.clone();
                let id = pr.id.clone();
                tokio::task::spawn_blocking(move || store.pull_request_conversation(&id))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|conv| {
                        conv.entries
                            .iter()
                            .filter(|e| !e.threads.is_empty())
                            .filter_map(|e| e.review.as_ref().map(|r| r.id.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let cooldown_on = {
                let store = self.store.clone();
                let project_id = pr.project_id.clone();
                tokio::task::spawn_blocking(move || store.get_project(&project_id))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_some_and(|p| p.merge_cooldown_minutes > 0)
            };
            // A pull request Quark saw as a draft is approved at
            // the head it was marked ready at: what the worker
            // pushes now waits for the coordinator. Say so on a
            // review message, so a real finding is still fixed
            // quickly, knowing the push will not merge by itself.
            let approved_at_head = {
                let store = self.store.clone();
                let id = pr.id.clone();
                tokio::task::spawn_blocking(move || store.approved_head(&id))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .is_some_and(|rec| {
                        rec.seen_draft
                            && !rec.unknown
                            && rec.head_sha.as_deref() == pr.head_sha.as_deref()
                    })
            };
            for (on, problem, message) in worker_problems(pr, &threaded, cooldown_on) {
                let message = if problem == "review" && approved_at_head {
                    format!(
                        "{message}\n\nThis pull request is approved at the head it was marked \
                         ready at. What you push now waits until the coordinator has looked \
                         at it, so it will not merge by itself."
                    )
                } else {
                    message
                };
                // The note goes at the end: `automatic_message` recognises
                // Quark's own messages by how they start, and a note in
                // front would make them look like a person's message.
                let message = match &rebase_note {
                    Some(note) => format!("{message}{note}"),
                    None => message,
                };
                let key = (pr.id.clone(), on, problem);
                if self.flagged.lock().unwrap().contains(&key) {
                    continue;
                }
                let Ok((ws, task)) = owner_target(&owner) else {
                    continue;
                };
                let start_id = crate::generation_recorder::note_quark_start(
                    self.store.clone(),
                    ws.project_id.clone(),
                    task.clone(),
                    "pr_center",
                    quark_systems::GenerationCause::Wake,
                )
                .await;
                match self
                    .engine
                    .send_message(&ws, &task, &message, start_id)
                    .await
                {
                    Ok(()) => {
                        tracing::info!(pr = %pr.url, problem, "told the worker");
                        if problem == "conflict" {
                            let (store, id) = (self.store.clone(), pr.id.clone());
                            let head = pr.head_sha.clone().unwrap_or_default();
                            let marked = tokio::task::spawn_blocking(move || {
                                store.mark_conflict_told(&id, &head)
                            })
                            .await;
                            if !matches!(marked, Ok(Ok(()))) {
                                tracing::warn!(pr = %pr.url, "conflict not marked told");
                            }
                        }
                        self.flagged.lock().unwrap().insert(key);
                    }
                    Err(e) => tracing::warn!(pr = %pr.url, error = %e, "worker not told"),
                }
            }
        }
    }

    async fn standing_approval(&self) {
        // While GitHub is limiting, the syncs above fail and mark these
        // pull requests with a sync error: use the display-only list that
        // includes them, so the rate-limit wait is shown (and existing
        // waits are not swept) instead of the ready list that excludes
        // them. Nothing merges on this pass either way.
        let limiting = (self.limiting)().is_some();
        let store = self.store.clone();
        let ready = match tokio::task::spawn_blocking(move || {
            if limiting {
                store.standing_approval_waiting()
            } else {
                store.standing_approval_ready()
            }
        })
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "reading standing approval failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "standing approval read panicked");
                return;
            }
        };
        // Pull requests that are no longer ready keep no wait: a check
        // failed or was cancelled, a draft, a conflict, a requested
        // review, or a cancelled task. A brought-up-to-date wait
        // survives while its checks run.
        {
            let store = self.store.clone();
            let ids: Vec<String> = ready.iter().map(|o| o.pull_request.id.clone()).collect();
            if let Ok(Ok(cleared)) =
                tokio::task::spawn_blocking(move || store.clear_stale_merge_waits(&ids)).await
            {
                for id in cleared {
                    tracing::debug!(pr = %id, "cleared a stale merge wait");
                }
            }
        }
        // While GitHub is limiting, do not attempt background merges at
        // all: each attempt would spend the allowance the hold is
        // protecting. The next pass after the hold tries again. Say so
        // on each ready pull request, until the limit lifts.
        if let Some(until) = (self.limiting)() {
            tracing::debug!(
                until = ?until,
                "standing approval waits: GitHub is limiting requests"
            );
            let until_text = until_rfc3339(until);
            for owner in &ready {
                let pr = &owner.pull_request;
                // A last-try reason is not overwritten: the pull
                // request would not be tried now anyway, and the
                // reason shows again, with its old start, once the
                // limit lifts.
                if self
                    .current_wait_kind(&pr.id)
                    .await
                    .is_some_and(is_last_try)
                {
                    continue;
                }
                self.set_wait(
                    &pr.id,
                    pr.head_sha.as_deref(),
                    None,
                    MergeWaitKind::RateLimited,
                    "GitHub is limiting requests.",
                    Some(&until_text),
                )
                .await;
            }
            return;
        }
        // The base-branch question, answered once per Project, repo and
        // base branch in this pass: ten heads waiting on one red base
        // cost one question, not ten.
        let mut base_clear: HashMap<(String, String, String), bool> = HashMap::new();
        let requested: HashMap<(String, String), String> = {
            let store = self.store.clone();
            match tokio::task::spawn_blocking(move || store.active_merge_requests()).await {
                Ok(Ok(list)) => list
                    .into_iter()
                    .map(|r| ((r.pull_request_id, r.head_sha), r.requested_at))
                    .collect(),
                Ok(Err(e)) => {
                    tracing::error!(error = %e, "reading merge requests failed");
                    return;
                }
                Err(e) => {
                    tracing::error!(error = %e, "merge request read panicked");
                    return;
                }
            }
        };
        for owner in ready {
            let pr = &owner.pull_request;
            // The user asked for this merge: like their own merge click,
            // none of the holds below apply. Only on the head it covers: an
            // ask whose new head is not judged yet covers nothing.
            let asked = pr
                .head_sha
                .as_ref()
                .and_then(|head| requested.get(&(pr.id.clone(), head.clone())));
            if asked.is_none() && crate::review_loop::holds(&self.store, pr).await {
                self.clear_wait(&pr.id).await;
                continue;
            }
            // The merge cooldown: a pull request out of draft on one
            // head for the Project's minutes, or an early answer from
            // its named reviewer. A person's own merge click never
            // goes through here, so it is not held.
            if asked.is_none() && !self.cooldown_open(&owner).await {
                continue;
            }
            // A pull request Quark saw as a draft merges by itself
            // only at the head it was marked ready at, at a head with
            // the same change (a rebase), or at a head the
            // coordinator released. A person's own merge click never
            // goes through here, so it is not held.
            if asked.is_none() && !self.approved_head_open(&owner).await {
                continue;
            }
            // An automatic merge waits while the worker still has a message
            // from the coordinator or a person unanswered, or local commits
            // past the head. A person's own Merge click never goes through
            // here, so it is not held.
            if asked.is_none() && !self.holds_merge(&owner).await {
                // A hold records itself over a rate-limit wait, keeping
                // the hold's start; clearing first would restart it.
                continue;
            }
            // Only once a hold has let the pull request through is a
            // rate-limit wait cleared, so the try below records what
            // is true now.
            if self.current_wait_kind(&pr.id).await == Some(MergeWaitKind::RateLimited) {
                self.clear_wait(&pr.id).await;
            }
            // Each ask gets its own first try, also of a head that standing
            // approval or an earlier ask was refused on.
            let mut tried = pr.head_sha.clone().unwrap_or_default();
            if let Some(at) = asked {
                tried.push_str(" asked ");
                tried.push_str(at);
            }
            let key = (pr.id.clone(), tried);
            let (tries, was_main_failing) = {
                let mut attempted = self.attempted.lock().unwrap();
                let (tries, main_failing) = match attempted.get(&key) {
                    None => (0, false),
                    Some(a) => match a.again {
                        Some(at) if at <= Instant::now() => (a.unfinished, a.main_failing),
                        _ => continue,
                    },
                };
                attempted.insert(
                    key.clone(),
                    Attempt {
                        unfinished: tries,
                        again: None,
                        main_failing,
                    },
                );
                (tries, main_failing)
            };
            // A new try supersedes any last-try reason a hold preserved.
            self.preserved_waits.lock().unwrap().remove(&key);
            // A repeat of a head refused only because its base branch
            // was failing asks only how the base stands, and runs the
            // merge only when the base is no longer failing or a person
            // overrode the guardrail: a full try (fetch, gates, rebase,
            // push, new CI round) spent only to be refused again is the
            // expensive way to learn the base is still red. A repeat is
            // known from the stored wait for the same head (including
            // after a restart) or from the attempt's own memory, which
            // survives a hold or a requested review replacing or
            // clearing that wait. A first try of a new head is not
            // gated: a change that itself turns the base green must get
            // through while the base is red. An answer that cannot be
            // read counts as still failing.
            if let Some(base) = pr.base_ref.as_deref() {
                let wait = self.current_wait(&pr.id).await;
                let stored_main_failing = wait.as_ref().is_some_and(|w| {
                    w.kind == MergeWaitKind::MainFailing
                        && w.head_sha.as_deref() == pr.head_sha.as_deref()
                });
                if was_main_failing || stored_main_failing {
                    let asked = (pr.project_id.clone(), pr.repo.clone(), base.to_string());
                    let clear = match base_clear.get(&asked) {
                        Some(clear) => *clear,
                        None => {
                            let clear = self
                                .engine
                                .base_clear(&pr.project_id, &pr.repo, base)
                                .await
                                .unwrap_or(false);
                            base_clear.insert(asked, clear);
                            clear
                        }
                    };
                    if !clear {
                        // No stored wait says why it waits (a hold
                        // replaced it, or a review cleared it): record
                        // the base wait again, so the app still says.
                        if !stored_main_failing {
                            self.set_wait(
                                &pr.id,
                                pr.head_sha.as_deref(),
                                None,
                                MergeWaitKind::MainFailing,
                                MAIN_FAILING_TEXT,
                                None,
                            )
                            .await;
                        }
                        let tries = tries + 1;
                        let wait = retry_wait(self.retry_after, tries);
                        self.attempted.lock().unwrap().insert(
                            key,
                            Attempt {
                                unfinished: tries,
                                again: Some(Instant::now() + wait),
                                main_failing: true,
                            },
                        );
                        tracing::info!(
                            pr = %pr.url,
                            retry_in_s = wait.as_secs(),
                            "standing approval waits on the base branch; it will be asked again"
                        );
                        continue;
                    }
                }
            }
            tracing::info!(pr = %pr.url, asked = asked.is_some(), "merging without a click");
            let e = match merge(
                &self.store,
                self.engine.as_ref(),
                self.forge.as_ref(),
                &owner,
                None,
                asked.is_some(),
            )
            .await
            {
                Ok(_) => {
                    self.clear_wait(&pr.id).await;
                    continue;
                }
                Err(e) => e,
            };
            // The last try ended without a merge: say why on the pull
            // request, whether it will be tried again or refused for
            // good. Checks still running and a cancelled check are
            // shown on their own, so they record nothing. The same
            // head is not tried again until `again`.
            match attempt_wait(&e) {
                Some((kind, text, head)) => {
                    let from = (kind == MergeWaitKind::BroughtUpToDate)
                        .then(|| pr.head_sha.clone())
                        .flatten();
                    self.set_wait(
                        &pr.id,
                        head.as_deref().or(pr.head_sha.as_deref()),
                        from.as_deref(),
                        kind,
                        &text,
                        None,
                    )
                    .await;
                }
                None => self.clear_wait(&pr.id).await,
            }
            // A refusal only because the base branch was failing ends
            // with no one acting on the pull request, like a try that
            // ends on its own: schedule the next try on the same
            // backoff, instead of keeping the head refused for good.
            // The merge itself still refuses while the base is red,
            // and only the guard lets a try through once it passes or
            // a person overrode it. The wait keeps its `since` while
            // the base stays red, and goes when the head merges.
            if is_main_failing(&e) {
                let tries = tries + 1;
                let wait = retry_wait(self.retry_after, tries);
                self.attempted.lock().unwrap().insert(
                    key,
                    Attempt {
                        unfinished: tries,
                        again: Some(Instant::now() + wait),
                        main_failing: true,
                    },
                );
                // A long wait for the base is no fault of the merge:
                // repeats are information, however many there are.
                tracing::info!(
                    pr = %pr.url,
                    reason = %e,
                    tries,
                    retry_in_s = wait.as_secs(),
                    "standing approval merge waits on the base branch; it will be tried again"
                );
                continue;
            }
            if !ends_on_its_own(&e) {
                tracing::warn!(pr = %pr.url, error = %e, "standing approval merge refused");
                if asked.is_some() && e.to_string().contains(RESOLVING) {
                    // Its worker is on it: the ask stands, and the next head
                    // is merged or judged a different change.
                    self.tell_request(
                        &owner,
                        &format!(
                            "the merge the user asked for waits: {e}. Leave it to the worker: \
                             once it pushes, Quark merges the same change, or wakes you if the \
                             change is different"
                        ),
                    )
                    .await;
                } else if asked.is_some() {
                    self.end_request(
                        &owner,
                        &format!(
                            "the merge the user asked for did not go through: {e}. Quark will not \
                             try it again by itself: get what it names fixed, or tell the user"
                        ),
                    )
                    .await;
                }
                continue;
            }
            let tries = tries + 1;
            let wait = retry_wait(self.retry_after, tries);
            self.attempted.lock().unwrap().insert(
                key,
                Attempt {
                    unfinished: tries,
                    again: Some(Instant::now() + wait),
                    main_failing: false,
                },
            );
            if tries == QUIET_TRIES && asked.is_some() {
                self.tell_request(
                    &owner,
                    &format!(
                        "the merge the user asked for has not gone through after {tries} tries: \
                         {e}. Quark keeps trying; tell the user what stands in its way"
                    ),
                )
                .await;
            }
            if tries < QUIET_TRIES {
                tracing::info!(
                    pr = %pr.url,
                    reason = %e,
                    retry_in_s = wait.as_secs(),
                    "standing approval merge not done yet; it will be tried again"
                );
            } else {
                tracing::warn!(
                    pr = %pr.url,
                    error = %e,
                    tries,
                    retry_in_s = wait.as_secs(),
                    "standing approval merge keeps ending without a merge"
                );
            }
        }
    }

    /// Checks each merge the user asked for against the pull request as it is
    /// now. A head that is the same change (one Quark brought up to date, or
    /// a clean rebase by its worker) takes the ask over; a different change
    /// ends it, because the user has not seen that change.
    async fn merge_requests(&self) {
        let store = self.store.clone();
        let list = match tokio::task::spawn_blocking(move || {
            store
                .active_merge_requests()?
                .into_iter()
                .map(|r| Ok((store.pull_request_owner(&r.pull_request_id)?, r)))
                .collect::<Result<Vec<_>, StoreError>>()
        })
        .await
        {
            Ok(Ok(l)) => l,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing merge requests failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "merge request listing panicked");
                return;
            }
        };
        for (owner, req) in list {
            let pr = &owner.pull_request;
            if pr.state == PullRequestState::Merged {
                self.drop_request(&pr.id).await;
                continue;
            }
            if pr.state == PullRequestState::Closed {
                self.end_request(
                    &owner,
                    "the user asked to merge it, but it was closed without merging",
                )
                .await;
                continue;
            }
            let Some(head) = pr.head_sha.as_deref() else {
                continue;
            };
            if head == req.head_sha {
                if req.patch_id.is_none() {
                    if let Some(patch) = self.patch_id_for(&pr.url, head).await {
                        self.move_request(&pr.id, head, Some(patch)).await;
                    }
                }
                continue;
            }
            let store = self.store.clone();
            let (url, now) = (pr.url.clone(), head.to_string());
            let chain = tokio::task::spawn_blocking(move || store.rebased_from(&url, &now)).await;
            let Ok(Ok(chain)) = chain else {
                tracing::warn!(pr = %pr.url, "rebase chain not read; the merge waits");
                continue;
            };
            if chain.contains(&req.head_sha) {
                // Brought up to date by Quark; its content id is read anew.
                let patch = self.patch_id_for(&pr.url, head).await;
                self.move_request(&pr.id, head, patch).await;
                continue;
            }
            if req.patch_id.is_some() {
                let (diff, cut) = match self.forge.diff(&pr.url).await {
                    Ok(d) => d,
                    // Not a different change, only unread: ask next pass.
                    Err(e) => {
                        tracing::warn!(pr = %pr.url, error = %e, "diff not read; the merge waits");
                        continue;
                    }
                };
                let patch = (!cut).then(|| crate::review_loop::patch::id(&diff));
                if patch.is_some() && patch == req.patch_id {
                    self.move_request(&pr.id, head, patch).await;
                    continue;
                }
            }
            let (store, id, was) = (self.store.clone(), pr.id.clone(), req.head_sha.clone());
            let told = tokio::task::spawn_blocking(move || store.conflict_told(&id, &was)).await;
            let next = match told {
                Ok(Ok(true)) => changed_by_a_conflict(head),
                Ok(Ok(false)) => ASK_AGAIN.to_string(),
                // Unread, not unasked: say it right next pass.
                _ => continue,
            };
            self.end_request(
                &owner,
                &format!(
                    "the user asked to merge it at {}, and a different change was pushed since, \
                     so Quark has not merged it: it is on {head} now. {next}",
                    req.head_sha
                ),
            )
            .await;
        }
    }

    async fn move_request(&self, id: &str, head: &str, patch: Option<String>) {
        let store = self.store.clone();
        let (id, head) = (id.to_string(), head.to_string());
        let moved = tokio::task::spawn_blocking(move || {
            store.move_merge_request(&id, &head, patch.as_deref())
        })
        .await;
        if !matches!(moved, Ok(Ok(()))) {
            tracing::warn!("merge request not updated");
        }
    }

    async fn drop_request(&self, id: &str) {
        let store = self.store.clone();
        let id = id.to_string();
        let ended = tokio::task::spawn_blocking(move || store.end_merge_request(&id)).await;
        if !matches!(ended, Ok(Ok(_))) {
            tracing::warn!("merge request not ended");
        }
    }

    /// Ends the merge the user asked for and wakes the coordinator with why.
    /// A telling that fails leaves the request, so the next pass tells it.
    async fn end_request(&self, owner: &PrOwner, reason: &str) {
        if self.tell_request(owner, reason).await {
            self.drop_request(&owner.pull_request.id).await;
        }
    }

    /// Wakes the coordinator about a merge the user asked for.
    async fn tell_request(&self, owner: &PrOwner, reason: &str) -> bool {
        let pr = &owner.pull_request;
        let store = self.store.clone();
        let project_id = pr.project_id.clone();
        let root = tokio::task::spawn_blocking(move || store.get_project(&project_id))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|p| p.workspace_path);
        let Some(root) = root else { return false };
        let ws = WorkspaceRef {
            project_id: pr.project_id.clone(),
            root: root.into(),
        };
        let task = owner.task.as_ref().map(|t| t.engine_id.as_str());
        match self.engine.merge_held(&ws, task, &pr.url, reason).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(pr = %pr.url, error = %e, "coordinator not told of an asked merge");
                false
            }
        }
    }

    /// Records a wait on the pull request, for the app to show. A
    /// failure to record is logged and the pass goes on: the wait is
    /// re-recorded next pass.
    async fn set_wait(
        &self,
        id: &str,
        head_sha: Option<&str>,
        from_sha: Option<&str>,
        kind: MergeWaitKind,
        text: &str,
        until: Option<&str>,
    ) -> Option<(quark_systems::MergeWait, bool)> {
        let store = self.store.clone();
        let (id, head_sha, from_sha, text, until) = (
            id.to_string(),
            head_sha.map(str::to_string),
            from_sha.map(str::to_string),
            text.to_string(),
            until.map(str::to_string),
        );
        let id_for_log = id.clone();
        match tokio::task::spawn_blocking(move || {
            store.set_merge_wait(
                &id,
                head_sha.as_deref(),
                from_sha.as_deref(),
                kind,
                &text,
                until.as_deref(),
            )
        })
        .await
        {
            Ok(Ok(v)) => Some(v),
            Ok(Err(e)) => {
                tracing::warn!(pr = %id_for_log, error = %e, "merge wait not recorded");
                None
            }
            Err(e) => {
                tracing::warn!(pr = %id_for_log, error = %e, "merge wait recording panicked");
                None
            }
        }
    }

    async fn current_wait(&self, id: &str) -> Option<quark_systems::MergeWait> {
        let store = self.store.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || store.get_merge_wait(&id))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    async fn current_wait_kind(&self, id: &str) -> Option<MergeWaitKind> {
        let store = self.store.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || store.get_merge_wait(&id))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|w| w.map(|w| w.kind))
    }

    async fn clear_wait(&self, id: &str) {
        let store = self.store.clone();
        let id = id.to_string();
        let id_for_log = id.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store.clear_merge_wait(&id)).await {
            tracing::warn!(pr = %id_for_log, error = %e, "merge wait not cleared");
        }
    }

    async fn clear_hold_wait(&self, id: &str) {
        let store = self.store.clone();
        let id = id.to_string();
        let id_for_log = id.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store.clear_hold_merge_wait(&id)).await
        {
            tracing::warn!(pr = %id_for_log, error = %e, "hold merge wait not cleared");
        }
    }

    /// Clears only the approved-head waits on `id`, so another
    /// hold's `since` (and its report time) is untouched.
    async fn clear_approved_wait(&self, id: &str) {
        let store = self.store.clone();
        let id = id.to_string();
        let id_for_log = id.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store.clear_approved_waits(&id)).await {
            tracing::warn!(pr = %id_for_log, error = %e, "approved-head wait not cleared");
        }
    }

    /// Keep a last-try wait a hold is about to overwrite, whole, so it
    /// can be restored as it was when the hold clears. A wait already
    /// showing is left alone, so a kept reason is not replaced by the
    /// hold's.
    async fn preserve_last_try(&self, id: &str, head: Option<&str>) {
        let Some(head) = head else { return };
        let Some(row) = self.merge_wait_row(id).await else {
            return;
        };
        if is_last_try(row.kind) {
            self.preserved_waits
                .lock()
                .unwrap()
                .insert((id.to_string(), head.to_string()), row);
        }
    }

    async fn restore_preserved(&self, id: &str, head: Option<&str>) {
        let Some(head) = head else { return };
        let Some(row) = self
            .preserved_waits
            .lock()
            .unwrap()
            .remove(&(id.to_string(), head.to_string()))
        else {
            return;
        };
        let store = self.store.clone();
        let id = id.to_string();
        let id_for_log = id.clone();
        if let Err(e) =
            tokio::task::spawn_blocking(move || store.restore_merge_wait(&id, &row)).await
        {
            tracing::warn!(pr = %id_for_log, error = %e, "last-try wait not restored");
        }
    }

    async fn merge_wait_row(&self, id: &str) -> Option<crate::store::MergeWaitRow> {
        let store = self.store.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || store.merge_wait_row(&id))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    /// Records that the cooldown's start is not known yet, so the
    /// merge waits instead of going through at once. The next
    /// refresh records the start.
    async fn wait_for_epoch(&self, id: &str, head: &str) -> bool {
        self.set_wait(
            id,
            Some(head),
            None,
            MergeWaitKind::Cooldown,
            "Quark is recording when this pull request left draft, so the cooldown can run. It merges automatically once that is recorded, or you can merge by hand.",
            None,
        )
        .await;
        false
    }

    /// Whether the merge cooldown lets `owner`'s automatic merge go
    /// ahead. A cooldown wait is recorded (with `until`) while it
    /// holds, and cleared once it passes or the named reviewer
    /// answers early. An unanswered review comment on the current
    /// head holds past the cooldown (see [`Self::unanswered_review`]).
    /// When the epoch is not recorded yet (the setting was just
    /// turned on, or a read failed), the merge waits: the next
    /// refresh records the start.
    async fn cooldown_open(&self, owner: &PrOwner) -> bool {
        let pr = &owner.pull_request;
        let Some(head) = pr.head_sha.as_deref() else {
            return true;
        };
        let store = self.store.clone();
        let project_id = pr.project_id.clone();
        let Ok(Ok(project)) =
            tokio::task::spawn_blocking(move || store.get_project(&project_id)).await
        else {
            self.preserve_last_try(&pr.id, Some(head)).await;
            return self.wait_for_epoch(&pr.id, head).await;
        };
        if project.merge_cooldown_minutes == 0 {
            if self.current_wait_kind(&pr.id).await == Some(MergeWaitKind::Cooldown) {
                self.clear_wait(&pr.id).await;
            }
            return true;
        }
        let store = self.store.clone();
        let id = pr.id.clone();
        let epoch = tokio::task::spawn_blocking(move || store.merge_cooldown(&id))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        let Some(epoch) = epoch else {
            self.preserve_last_try(&pr.id, Some(head)).await;
            return self.wait_for_epoch(&pr.id, head).await;
        };
        if epoch.head_sha.as_deref() != Some(head) {
            self.preserve_last_try(&pr.id, Some(head)).await;
            return self.wait_for_epoch(&pr.id, head).await;
        }
        use time::format_description::well_known::Rfc3339;
        let Ok(since) = time::OffsetDateTime::parse(&epoch.since, &Rfc3339) else {
            self.preserve_last_try(&pr.id, Some(head)).await;
            return self.wait_for_epoch(&pr.id, head).await;
        };
        if self.unanswered_review(owner, pr).await {
            self.preserve_last_try(&pr.id, Some(head)).await;
            self.set_wait(
                &pr.id,
                Some(head),
                None,
                MergeWaitKind::ReviewUnanswered,
                "A review comment on this pull request is still unanswered. It merges once the worker answers, or you can merge by hand.",
                None,
            )
            .await;
            return false;
        }
        if self
            .cooldown_answered_early(&project.merge_cooldown_reviewer, pr, &since)
            .await
        {
            if matches!(
                self.current_wait_kind(&pr.id).await,
                Some(MergeWaitKind::Cooldown) | Some(MergeWaitKind::ReviewUnanswered)
            ) {
                self.clear_wait(&pr.id).await;
            }
            self.restore_preserved(&pr.id, Some(head)).await;
            return true;
        }
        let until_dt = since + time::Duration::minutes(i64::from(project.merge_cooldown_minutes));
        if (self.now)() >= until_dt {
            if matches!(
                self.current_wait_kind(&pr.id).await,
                Some(MergeWaitKind::Cooldown) | Some(MergeWaitKind::ReviewUnanswered)
            ) {
                self.clear_wait(&pr.id).await;
            }
            self.restore_preserved(&pr.id, Some(head)).await;
            return true;
        }
        let until = until_dt.format(&Rfc3339).unwrap_or_default();
        self.preserve_last_try(&pr.id, Some(head)).await;
        self.set_wait(
            &pr.id,
            Some(head),
            None,
            MergeWaitKind::Cooldown,
            &format!(
                "Quark is waiting out the Project's {}-minute cooldown before merging. It merges automatically, or you can merge by hand.",
                project.merge_cooldown_minutes
            ),
            Some(&until),
        )
        .await;
        false
    }

    /// Whether standing approval may merge `owner`'s current head:
    /// the head it was marked ready at, a head with the same
    /// change (a rebase, or a head Quark itself rebased from the
    /// approved head), or a head the coordinator released (which
    /// became the approved head). A pull request Quark never saw
    /// as a draft is not held. A store read error holds, and is
    /// tried again next pass: only a row that is really missing
    /// means "never a draft". A different change, or a head that
    /// cannot be compared, is held: the wait is recorded and the
    /// coordinator is told once for that head, at once and across
    /// restarts. The hold never lets go on its own.
    async fn approved_head_open(&self, owner: &PrOwner) -> bool {
        let pr = &owner.pull_request;
        let Some(head) = pr.head_sha.as_deref() else {
            return true;
        };
        let store = self.store.clone();
        let id = pr.id.clone();
        let rec = match tokio::task::spawn_blocking(move || store.approved_head(&id)).await {
            Ok(Ok(rec)) => rec,
            Ok(Err(e)) => {
                tracing::warn!(pr = %pr.url, error = %e, "approved head not read; holding the merge");
                return false;
            }
            Err(e) => {
                tracing::warn!(pr = %pr.url, error = %e, "approved head read panicked; holding the merge");
                return false;
            }
        };
        let Some(rec) = rec else { return true };
        if !rec.seen_draft {
            return true;
        }
        let tell = rec.told_head_sha.as_deref() != Some(head);
        if rec.unknown {
            return self
                .hold_approved(
                    owner,
                    MergeWaitKind::ApprovedHeadUnknown,
                    "Quark could not tell which head this pull request was marked ready at, \
                     so it will not merge a new head by itself. Ask the coordinator to \
                     release the new head, or merge by hand."
                        .to_string(),
                    format!(
                        "{} was marked ready at a head Quark could not tell (a push landed \
                         between the marking and Quark's first look at the ready pull request), \
                         and {head} is there now. The automatic merge is held until the \
                         coordinator releases it with `release_merge` naming {head}, the pull \
                         request goes back to draft and is marked ready again, or a person \
                         merges by hand.",
                        pr.url
                    ),
                    tell,
                )
                .await;
        }
        let Some(approved) = rec.head_sha.as_deref() else {
            return self
                .hold_approved(
                    owner,
                    MergeWaitKind::ApprovedHeadUnknown,
                    "Quark could not tell which head this pull request was marked ready at, \
                     so it will not merge a new head by itself. Ask the coordinator to \
                     release the new head, or merge by hand."
                        .to_string(),
                    format!(
                        "{} was marked ready at a head Quark could not tell, and {head} is \
                         there now. The automatic merge is held until the coordinator \
                         releases it with `release_merge` naming {head}, the pull request \
                         goes back to draft and is marked ready again, or a person merges \
                         by hand.",
                        pr.url
                    ),
                    tell,
                )
                .await;
        };
        if approved == head {
            if rec.patch_id.is_none() {
                if let Some(patch) = self.patch_id_for(&pr.url, head).await {
                    let store = self.store.clone();
                    let id = pr.id.clone();
                    let head = head.to_string();
                    let _ = tokio::task::spawn_blocking(move || {
                        store.set_approved_patch_id(&id, &head, &patch)
                    })
                    .await;
                }
            }
            return true;
        }
        // A head Quark itself rebased from the approved head is
        // the same change, even when the content id differs
        // because main changed lines next to it.
        let store = self.store.clone();
        let (url, head_owned) = (pr.url.clone(), head.to_string());
        let chain =
            tokio::task::spawn_blocking(move || store.rebased_from(&url, &head_owned)).await;
        match chain {
            Ok(Ok(chain)) if chain.iter().any(|from| from == approved) => {
                self.clear_approved_wait(&pr.id).await;
                return true;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(pr = %pr.url, error = %e, "rebase chain not read; holding the merge");
                return false;
            }
            Err(e) => {
                tracing::warn!(pr = %pr.url, error = %e, "rebase chain read panicked; holding the merge");
                return false;
            }
        }
        // Judged a different change before: ask GitHub nothing
        // again until the approved head or this head changes.
        if rec.judged.as_ref().map(|(a, h)| (a.as_str(), h.as_str())) == Some((approved, head)) {
            // A telling that failed once retries here, with the
            // compare fetched again, so it carries the file list.
            let compare = if tell {
                self.forge
                    .compare(&pr.url, approved, head)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            return self
                .hold_approved(
                    owner,
                    MergeWaitKind::ApprovedHeadChanged,
                    approved_head_changed_text(approved, head),
                    approved_head_changed_reason(&pr.url, approved, head, compare.as_ref(), tell),
                    tell,
                )
                .await;
        }
        let Some(approved_patch) = rec.patch_id.as_deref() else {
            return self
                .hold_approved(
                    owner,
                    MergeWaitKind::ApprovedHeadUnknown,
                    format!(
                        "Quark could not read the change at the head this pull request was \
                         marked ready at ({}) to compare it with the head that is there \
                         now ({}). Ask the coordinator to release the new head, or merge \
                         by hand.",
                        short_sha(approved),
                        short_sha(head)
                    ),
                    format!(
                        "{} was marked ready at {approved} and {head} is there now, but Quark \
                         could not read the approved head's change to compare it. The \
                         automatic merge is held until the coordinator releases it with \
                         `release_merge` naming {head}, the pull request goes back to \
                         draft and is marked ready again, or a person merges by hand.",
                        pr.url
                    ),
                    tell,
                )
                .await;
        };
        let Some(current_patch) = self.patch_id_for(&pr.url, head).await else {
            return self
                .hold_approved(
                    owner,
                    MergeWaitKind::ApprovedHeadUnknown,
                    format!(
                        "Quark could not compare the head this pull request was marked ready at \
                         ({}) with the head that is there now ({}): GitHub did not answer or \
                         the diff was too large. Ask the coordinator to release the new \
                         head, or merge by hand.",
                        short_sha(approved),
                        short_sha(head)
                    ),
                    format!(
                        "{} was marked ready at {approved} and {head} is there now, but Quark \
                         could not read the new head's change to compare it. The automatic \
                         merge is held until the coordinator releases it with \
                         `release_merge` naming {head}, the pull request goes back to \
                         draft and is marked ready again, or a person merges by hand.",
                        pr.url
                    ),
                    tell,
                )
                .await;
        };
        if current_patch == approved_patch {
            // A rebase (or a re-check) of the approved change: the
            // content is the same, so it merges as before.
            self.clear_approved_wait(&pr.id).await;
            return true;
        }
        {
            let store = self.store.clone();
            let id = pr.id.clone();
            let (approved_owned, head_owned) = (approved.to_string(), head.to_string());
            let _ = tokio::task::spawn_blocking(move || {
                store.record_approved_judged(&id, &approved_owned, &head_owned)
            })
            .await;
        }
        // The compare is only for the telling: a head already
        // told needs no file list again.
        let compare = if tell {
            self.forge
                .compare(&pr.url, approved, head)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        self.hold_approved(
            owner,
            MergeWaitKind::ApprovedHeadChanged,
            approved_head_changed_text(approved, head),
            approved_head_changed_reason(&pr.url, approved, head, compare.as_ref(), tell),
            tell,
        )
        .await
    }

    /// Records an approved-head hold and, when `tell`, tells the
    /// coordinator once for this head: the store remembers the
    /// telling by head apart from the other holds, so a later
    /// pass (or a new quarkd) does not tell it again. Never lets
    /// the merge go.
    async fn hold_approved(
        &self,
        owner: &PrOwner,
        kind: MergeWaitKind,
        text: String,
        reason: String,
        tell: bool,
    ) -> bool {
        let pr = &owner.pull_request;
        let Some((ws, task)) = owner_target(owner).ok() else {
            return false;
        };
        let Some(_wait) = self
            .set_wait(&pr.id, pr.head_sha.as_deref(), None, kind, &text, None)
            .await
        else {
            return false;
        };
        if tell {
            match self
                .engine
                .merge_held(&ws, Some(&task), &pr.url, &reason)
                .await
            {
                Ok(()) => {
                    let store = self.store.clone();
                    let id = pr.id.clone();
                    let head = pr.head_sha.clone().unwrap_or_default();
                    let _ =
                        tokio::task::spawn_blocking(move || store.set_approved_told(&id, &head))
                            .await;
                    tracing::info!(pr = %pr.url, "told the coordinator of a held automatic merge");
                }
                Err(e) => {
                    tracing::warn!(pr = %pr.url, error = %e, "coordinator not told of a held merge");
                }
            }
        }
        false
    }

    /// What `head` changes, or `None` when the diff cannot be read
    /// whole or is no longer that head's: the content id the
    /// review rounds already compare (`review_loop::patch::id`).
    async fn patch_id_for(&self, url: &str, head: &str) -> Option<String> {
        patch_id_for(self.forge.as_ref(), url, head).await
    }

    /// Whether a review on the current head still asks for something
    /// the worker has not answered. A new push answers every review
    /// (its commit no longer matches the head). With inline threads,
    /// every thread must be resolved or have a later reply, by
    /// anyone: workers reply from the account that opened the pull
    /// request as often as from another. Without inline threads, the
    /// message Quark sent the worker about the review must be
    /// answered. A later approval on the head by anyone but the
    /// author answers earlier reviews.
    async fn unanswered_review(&self, owner: &PrOwner, pr: &PullRequest) -> bool {
        let Some(head) = pr.head_sha.as_deref() else {
            return false;
        };
        // A later approval on the head answers earlier reviews;
        // one submitted before a review does not answer it.
        use time::format_description::well_known::Rfc3339;
        let parsed = |s: &Option<String>| {
            s.as_deref()
                .and_then(|v| time::OffsetDateTime::parse(v, &Rfc3339).ok())
        };
        let superseded = |r: &Review| {
            pr.reviews.iter().any(|a| {
                a.commit.as_deref() == Some(head)
                    && a.state == ReviewState::Approved
                    && a.author.as_deref() != pr.author.as_deref()
                    && matches!((parsed(&r.submitted_at), parsed(&a.submitted_at)), (Some(before), Some(after)) if after > before)
            })
        };
        let store = self.store.clone();
        let id = pr.id.clone();
        let conversation =
            tokio::task::spawn_blocking(move || store.pull_request_conversation(&id))
                .await
                .ok()
                .and_then(Result::ok);
        let Some(conversation) = conversation else {
            // Threads unknown: hold if any review asks, rather than
            // merge over findings the worker may not have answered.
            let threaded = std::collections::HashSet::new();
            return pr
                .reviews
                .iter()
                .any(|r| asks_worker(pr, r, &threaded, true));
        };
        let threads_of: std::collections::HashMap<String, Vec<quark_systems::PrThread>> =
            conversation
                .entries
                .iter()
                .filter_map(|e| e.review.as_ref().map(|r| (r.id.clone(), e.threads.clone())))
                .collect();
        let threaded: std::collections::HashSet<String> = threads_of
            .iter()
            .filter(|(_, th)| !th.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        let asking: Vec<&Review> = pr
            .reviews
            .iter()
            .filter(|r| asks_worker(pr, r, &threaded, true))
            .collect();
        if asking.is_empty() {
            return false;
        }
        let store = self.store.clone();
        let id = pr.id.clone();
        let resolved = tokio::task::spawn_blocking(move || store.thread_resolved(&id))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        for r in asking {
            if superseded(r) {
                continue;
            }
            match threads_of.get(&r.id) {
                Some(threads) if !threads.is_empty() => {
                    if threads.iter().any(|th| {
                        !resolved.get(&th.id).copied().unwrap_or(false) && th.comments.len() <= 1
                    }) {
                        return true;
                    }
                }
                _ => {
                    if !self.review_message_answered(owner, pr, r).await {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether the worker has answered the message Quark sent it
    /// about review `r`. No such message yet, or a message that is
    /// still unanswered, counts as not answered.
    async fn review_message_answered(&self, owner: &PrOwner, pr: &PullRequest, r: &Review) -> bool {
        let Ok((ws, task)) = owner_target(owner) else {
            return false;
        };
        let who = r.author.as_deref().unwrap_or("A reviewer");
        let what = match r.state {
            ReviewState::ChangesRequested => "requested changes on",
            _ => "commented on",
        };
        let prefix = format!("{who} {what} your pull request {}", pr.url);
        let marker = format!("Review {} on this head.", r.id);
        match self.engine.messages(&ws, &task).await {
            Ok(messages) => messages.iter().any(|m| {
                m.text.starts_with(&prefix)
                    && m.text.contains(&marker)
                    && m.status == TaskMessageStatus::Answered
            }),
            Err(_) => false,
        }
    }

    /// Whether the Project's named reviewer has answered the current
    /// head early: a review left on it, or a thumbs up given after
    /// the cooldown began (the head has not moved since, so that is
    /// after it was pushed). A silent reviewer never answers, and
    /// never blocks beyond the cooldown itself.
    async fn cooldown_answered_early(
        &self,
        reviewer: &Option<String>,
        pr: &PullRequest,
        since: &time::OffsetDateTime,
    ) -> bool {
        let Some(reviewer) = reviewer.as_deref() else {
            return false;
        };
        let Some(head) = pr.head_sha.as_deref() else {
            return false;
        };
        if pr.reviews.iter().any(|r| {
            r.author
                .as_deref()
                .is_some_and(|a| quark_systems::same_login(a, reviewer))
                && r.commit.as_deref() == Some(head)
                && (r.state == ReviewState::Approved
                    || (r.state == ReviewState::Commented && r.body.trim().is_empty()))
        }) {
            return true;
        }
        use time::format_description::well_known::Rfc3339;
        let store = self.store.clone();
        let id = pr.id.clone();
        let Ok(Ok(reactions)) = tokio::task::spawn_blocking(move || store.reactions_for(&id)).await
        else {
            return false;
        };
        reactions.iter().any(|r| {
            quark_systems::same_login(&r.user, reviewer)
                && r.content == "+1"
                && r.created_at
                    .as_deref()
                    .and_then(|c| time::OffsetDateTime::parse(c, &Rfc3339).ok())
                    .is_some_and(|at| at > *since)
        })
    }

    /// Whether `owner`'s automatic merge may go ahead: nothing holds it.
    /// A hold that has lasted [`Self::hold_report_after`] is reported to
    /// the coordinator once; the merge still waits. A check that cannot
    /// be made (reading messages or the worktree failed) also waits.
    /// The wait is recorded on the pull request, with when it started,
    /// so the app can show it and a restart neither loses it nor
    /// reports it again.
    async fn holds_merge(&self, owner: &PrOwner) -> bool {
        let pr = &owner.pull_request;
        let found = self.merge_holds(owner).await;
        let Some((ws, task)) = owner_target(owner).ok() else {
            return true;
        };
        if found.blocking.is_empty() && !found.host_unasked {
            // Only a hold wait goes: a last-try wait stays until a
            // merge, a new head, or a later try that ends differently.
            // One a hold overwrote is restored here; its head has not
            // been tried again (the attempt record still says so).
            self.clear_hold_wait(&pr.id).await;
            self.restore_preserved(&pr.id, pr.head_sha.as_deref()).await;
            // Messages the worker can no longer answer do not hold, but
            // the coordinator hears of them once per head.
            if !found.unanswerable.is_empty() {
                self.tell_unanswered_once(&ws, &task, owner, &found.unanswerable, false)
                    .await;
            }
            // Uncommitted changes do not hold, but the coordinator hears
            // of them once per head.
            if found.uncommitted {
                self.mention_uncommitted(&ws, &task, owner).await;
            }
            return true;
        }
        // A hold that is only "the host could not be asked" ends at
        // the report limit: tell the coordinator once that the check
        // was not made, and let the merge go on. Every other hold
        // (unanswered messages, known commits, an unknown on this
        // machine) still waits after the report.
        if found.host_only() {
            // Told already (before a restart, or by the leftovers
            // check): go on without telling again, and record nothing.
            if self.host_unasked_told(&pr.id).await {
                return true;
            }
            let text = "The worker host could not be asked whether the worker has unpushed commits. Quark will ask again, or you can merge by hand.";
            self.preserve_last_try(&pr.id, pr.head_sha.as_deref()).await;
            let Some((wait, reported)) = self
                .set_wait(
                    &pr.id,
                    pr.head_sha.as_deref(),
                    None,
                    MergeWaitKind::HostUnasked,
                    text,
                    None,
                )
                .await
            else {
                return false;
            };
            if wait_since_elapsed(&wait) < self.hold_report_after && !reported {
                return false;
            }
            if !reported {
                let reason = format!(
                    "automatic merge of {} went on without checking its worker host: \
                     the host could not be asked whether the worker has unpushed commits \
                     after waiting, and no kept answer for this head exists. Check the \
                     worktree by hand if it matters.",
                    pr.url
                );
                match self
                    .engine
                    .merge_held(&ws, Some(&task), &pr.url, &reason)
                    .await
                {
                    Ok(()) => {
                        let store = self.store.clone();
                        let id = pr.id.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            store.mark_merge_wait_reported(&id)
                        })
                        .await;
                        // One report per pull request: the leftovers
                        // check must not tell it again.
                        self.mark_host_unasked_told(&pr.id).await;
                        tracing::info!(pr = %pr.url, "told the coordinator the host check was not made; merging anyway");
                    }
                    // Untold is not merged: wait for the next pass.
                    Err(e) => {
                        tracing::warn!(pr = %pr.url, error = %e, "coordinator not told the host check was not made");
                        return false;
                    }
                }
            }
            return true;
        }
        let (kind, text) = hold_wait(&found);
        self.preserve_last_try(&pr.id, pr.head_sha.as_deref()).await;
        let Some((wait, reported)) = self
            .set_wait(&pr.id, pr.head_sha.as_deref(), None, kind, &text, None)
            .await
        else {
            return false;
        };
        let report = !reported && wait_since_elapsed(&wait) >= self.hold_report_after;
        let reason = format!(
            "automatic merge of {} is held: {}. The hold releases when the worker \
             finishes, crashes or is replaced, or when you merge by hand.",
            pr.url,
            found.reasons().join("; ")
        );
        if report {
            match self
                .engine
                .merge_held(&ws, Some(&task), &pr.url, &reason)
                .await
            {
                Ok(()) => {
                    let store = self.store.clone();
                    let id = pr.id.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || store.mark_merge_wait_reported(&id))
                            .await;
                    tracing::info!(pr = %pr.url, "told the coordinator what holds its automatic merge");
                }
                Err(e) => {
                    tracing::warn!(pr = %pr.url, error = %e, "coordinator not told of a held merge")
                }
            }
        }
        false
    }

    /// Tells the coordinator once per head which messages will never be
    /// answered because the worker is gone.
    async fn tell_unanswered_once(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        owner: &PrOwner,
        unanswered: &[String],
        merged: bool,
    ) {
        let pr = &owner.pull_request;
        let key = (pr.id.clone(), pr.head_sha.clone().unwrap_or_default());
        if self.told_unanswered.lock().unwrap().contains(&key) {
            return;
        }
        let reason = format!(
            "{} {} with messages the worker never answered: {}",
            pr.url,
            if merged {
                "merged"
            } else {
                "is about to merge"
            },
            unanswered.join("; ")
        );
        if self
            .engine
            .merge_held(ws, Some(task), &pr.url, &reason)
            .await
            .is_ok()
        {
            self.told_unanswered.lock().unwrap().insert(key);
        }
    }

    /// Tells the coordinator once per head that the worktree has
    /// uncommitted changes. Returns whether the mention went out (or was
    /// already made); a failed mention is tried again next pass.
    async fn mention_uncommitted(&self, ws: &WorkspaceRef, task: &str, owner: &PrOwner) -> bool {
        let pr = &owner.pull_request;
        let key = (pr.id.clone(), pr.head_sha.clone().unwrap_or_default());
        if self.mentioned_uncommitted.lock().unwrap().contains(&key) {
            return true;
        }
        let reason = format!(
            "{} has uncommitted changes in its worktree; they are not in the pull request. \
             The merge is not held for them, but they do not land with it.",
            pr.url
        );
        match self
            .engine
            .merge_held(ws, Some(task), &pr.url, &reason)
            .await
        {
            Ok(()) => {
                self.mentioned_uncommitted.lock().unwrap().insert(key);
                true
            }
            Err(e) => {
                tracing::warn!(pr = %pr.url, error = %e, "coordinator not told of uncommitted changes");
                false
            }
        }
    }

    /// Clears the leftovers of pull requests whose work is no longer
    /// left: the messages are answered and the commits have landed or
    /// been pushed, or the task was cancelled. Until then the store
    /// keeps the task open, so its issue stays open too.
    async fn clear_leftovers(&self) {
        let store = self.store.clone();
        let ids = match tokio::task::spawn_blocking(move || store.leftovers_ids()).await {
            Ok(Ok(ids)) => ids,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "listing pull requests with leftovers failed");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "leftovers listing panicked");
                return;
            }
        };
        for id in ids {
            let store = self.store.clone();
            let pid = id.clone();
            let owner =
                match tokio::task::spawn_blocking(move || store.pull_request_owner(&pid)).await {
                    Ok(Ok(o)) => o,
                    _ => continue,
                };
            let cancelled = match owner.task.as_ref() {
                Some(t) => self
                    .store
                    .task_id_for_engine(&t.project_id, &t.engine_id)
                    .ok()
                    .flatten()
                    .and_then(|id| self.store.get_task(&id).ok())
                    .is_some_and(|task| task.state == quark_systems::TaskState::Cancelled),
                None => false,
            };
            // Given up as unknowable before (the report went out and
            // the clean telling is owed or done): do not look at the
            // leftovers again; just clear and tell cleanly below.
            let already_given_up = self.leftovers_unknown_told(&id).await;
            // The `Unknown` give-up below reports once, records that
            // durably, then clears and tells the engine cleanly.
            let mut give_up = already_given_up;
            if !cancelled && !already_given_up {
                match self.leftovers_made(&owner).await {
                    LeftoversState::Made => {
                        // Messages the worker never answered still get
                        // told once, as in a held merge.
                        let found = self.merge_holds(&owner).await;
                        if !found.unanswerable.is_empty() {
                            if let Ok((ws, task)) = owner_target(&owner) {
                                self.tell_unanswered_once(
                                    &ws,
                                    &task,
                                    &owner,
                                    &found.unanswerable,
                                    true,
                                )
                                .await;
                            }
                        }
                    }
                    LeftoversState::Still => {
                        self.leftovers_unknown_since.lock().unwrap().remove(&id);
                        self.leftovers_unknown_reported.lock().unwrap().remove(&id);
                        continue;
                    }
                    LeftoversState::HostUnasked => {
                        // The merge already told the coordinator once
                        // (the store remembers, across restarts): let
                        // the task finish at once, with no second
                        // report and no wait. A task with another
                        // synced open pull request keeps waiting, as
                        // the task stays open for it. A merge from
                        // before the hold rules says nothing but goes
                        // on to clear, so the task finishes. Otherwise
                        // the host could not be asked and no kept
                        // answer exists: let the task finish after
                        // the report limit, telling the coordinator
                        // once.
                        if self.has_open_sibling(&owner).await {
                            continue;
                        }
                        if !self.is_pre_feature(&owner).await && !self.host_unasked_told(&id).await
                        {
                            let first_seen = *self
                                .leftovers_unknown_since
                                .lock()
                                .unwrap()
                                .entry(id.clone())
                                .or_insert_with(Instant::now);
                            let report = first_seen.elapsed() >= self.hold_report_after
                                && !self
                                    .leftovers_unknown_reported
                                    .lock()
                                    .unwrap()
                                    .contains(&id);
                            if !report {
                                continue;
                            }
                            if let Ok((ws, task)) = owner_target(&owner) {
                                let reason = format!(
                                    "{} landed but whether anything was left could not be told \
                                     because its worker host could not be asked after waiting; \
                                     letting the task finish. If the host comes back with \
                                     commits that were never pushed, Quark keeps that worktree.",
                                    owner.pull_request.url
                                );
                                match self
                                    .engine
                                    .merge_held(&ws, Some(&task), &owner.pull_request.url, &reason)
                                    .await
                                {
                                    Ok(()) => {
                                        self.mark_host_unasked_told(&id).await;
                                    }
                                    Err(e) => {
                                        tracing::warn!(pr = %owner.pull_request.url, error = %e, "coordinator not told the host check was not made");
                                        continue;
                                    }
                                }
                                self.leftovers_unknown_reported
                                    .lock()
                                    .unwrap()
                                    .insert(id.clone());
                            }
                        }
                        // The host may stay away for good: asking it
                        // again after the clearing would find the same
                        // leftovers, and tell them again, every pass.
                        give_up = true;
                    }
                    LeftoversState::Unknown => {
                        // Nothing can be told, ever again, once the
                        // worktree is gone or the head will not fetch:
                        // let the task finish after the report limit,
                        // telling the coordinator once.
                        let first_seen = *self
                            .leftovers_unknown_since
                            .lock()
                            .unwrap()
                            .entry(id.clone())
                            .or_insert_with(Instant::now);
                        let report = first_seen.elapsed() >= self.hold_report_after
                            && !self
                                .leftovers_unknown_reported
                                .lock()
                                .unwrap()
                                .contains(&id);
                        if !report {
                            continue;
                        }
                        if let Ok((ws, task)) = owner_target(&owner) {
                            let reason = format!(
                                "{} landed but whether anything was left could not be told \
                                 after waiting; letting the task finish. Check the worktree \
                                 by hand if it matters.",
                                owner.pull_request.url
                            );
                            let _ = self
                                .engine
                                .merge_held(&ws, Some(&task), &owner.pull_request.url, &reason)
                                .await;
                            // Even if the telling failed, do not keep
                            // the task open for good.
                            self.leftovers_unknown_reported
                                .lock()
                                .unwrap()
                                .insert(id.clone());
                            give_up = true;
                        }
                    }
                }
            }
            // Durably, and before the clearing: the leftovers are not
            // looked at again, in this pass or after a restart. Looking
            // again would record and tell the same ones each pass while
            // the check cannot be made. Made ones are looked at once
            // more when a pull request still open lands.
            if give_up || cancelled || !self.has_open_sibling(&owner).await {
                self.mark_leftovers_unknown_told(&id).await;
            }
            let store = self.store.clone();
            let pid = id.clone();
            match tokio::task::spawn_blocking(move || store.clear_merge_left(&pid)).await {
                Ok(Ok(())) => {
                    if give_up {
                        // Forget the telling made with leftovers (its
                        // `landed` row may already say the merge
                        // landed), then tell the engine cleanly now.
                        // Only a successful clean telling is recorded,
                        // in the `landed` state after the clearing, so
                        // a failure repeats just this telling next
                        // pass, via `merged_outside`, not the report.
                        let store = self.store.clone();
                        let pid = id.clone();
                        let _ = tokio::task::spawn_blocking(move || store.forget_merge_tells(&pid))
                            .await;
                        if let Ok((ws, task)) = owner_target(&owner) {
                            match self
                                .engine
                                .pull_request_merged_with_left(
                                    &ws,
                                    &task,
                                    &owner.pull_request.url,
                                    &[],
                                )
                                .await
                            {
                                Ok(()) => self.record_clean_tell(&owner).await,
                                Err(e) => tracing::warn!(
                                    pr = %owner.pull_request.url,
                                    error = %e,
                                    "engine not told cleanly of a merge given up as unknowable"
                                ),
                            }
                        }
                        tracing::info!(pr = %id, "leftovers cleared");
                        continue;
                    }
                    // The merge was told with leftovers; tell it again
                    // cleanly now that they are made, so the engine
                    // completes the task instead of staying unfinished.
                    let store = self.store.clone();
                    let pid = id.clone();
                    match tokio::task::spawn_blocking(move || store.forget_merge_tells(&pid)).await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(pr = %id, error = %e, "merge tellings not forgotten")
                        }
                        Err(e) => {
                            tracing::warn!(pr = %id, error = %e, "merge tellings not forgotten")
                        }
                    }
                    tracing::info!(pr = %id, "leftovers cleared");
                }
                _ => tracing::warn!(pr = %id, "leftovers not cleared"),
            }
        }
    }

    /// Whether a new round is still unfinished for `task`: its worker's
    /// newest report is `working` after its `done`, and the worker can
    /// still answer. One check for both [`Self::merge_holds`] and
    /// [`Self::leftovers_made`], so a merge held for an unfinished round
    /// is not cleared as made once a person merges anyway. `Gone` is a
    /// round whose worker can no longer answer; `TaskGone` is a task the
    /// engine no longer knows, which neither holds nor keeps a task
    /// open; `Unknown` is a check that could not be made.
    async fn unfinished_round(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        pr: &PullRequest,
    ) -> RoundState {
        self.unfinished_round_detail(ws, task, pr).await.0
    }

    /// [`Self::unfinished_round`], with the qualifying read
    /// messages when the round is open by reading, so the hold's
    /// reason can name each one. One check for `merge_holds` and
    /// `leftovers_made`. The same automatic-message and
    /// before-merge exclusions `merge_holds` applies to unanswered
    /// messages apply here, so an automatic message or one sent
    /// after the merge neither holds nor keeps the task open.
    async fn unfinished_round_detail(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        pr: &PullRequest,
    ) -> (RoundState, Vec<quark_systems::TaskMessage>) {
        let working = match self.engine.worker_working_after_done(ws, task).await {
            Ok(v) => v,
            Err(crate::engine::EngineError::TaskNotFound(_)) => {
                return (RoundState::TaskGone, Vec::new());
            }
            Err(e) => {
                tracing::debug!(error = %e, "working-after-done not read");
                return (RoundState::Unknown, Vec::new());
            }
        };
        let read = match self.engine.worker_read_unanswered(ws, task).await {
            Ok(v) => v
                .into_iter()
                .filter(|m| !automatic_message(&m.text, &pr.url) && before_merge(m, pr))
                .collect::<Vec<_>>(),
            Err(crate::engine::EngineError::TaskNotFound(_)) => {
                return (RoundState::TaskGone, Vec::new());
            }
            Err(e) => {
                tracing::debug!(error = %e, "read-unanswered not read");
                return (RoundState::Unknown, Vec::new());
            }
        };
        if !working && read.is_empty() {
            return (RoundState::NoRound, Vec::new());
        }
        match self.engine.worker_can_answer(ws, task).await {
            Ok(true) => (RoundState::Still, read),
            Ok(false) => (RoundState::Gone, read),
            Err(crate::engine::EngineError::TaskNotFound(_)) => (RoundState::TaskGone, read),
            Err(e) => {
                tracing::debug!(error = %e, "worker liveness not read");
                (RoundState::Unknown, read)
            }
        }
    }

    /// How the leftovers of a merged pull request stand: every message
    /// answered (or its worker gone), the commits landed or pushed
    /// to a follow-up pull request of the same task (its head counts,
    /// not only the merged pull request's immutable head), and no new
    /// round still unfinished. Uncommitted changes never count: a
    /// stray file must not keep a task open.
    /// `Unknown` when a check could not be made at all.
    async fn leftovers_made(&self, owner: &PrOwner) -> LeftoversState {
        let pr = &owner.pull_request;
        let Ok((ws, task)) = owner_target(owner) else {
            return LeftoversState::Unknown;
        };
        match self.unfinished_round(&ws, &task, pr).await {
            RoundState::Still => return LeftoversState::Still,
            RoundState::Unknown => return LeftoversState::Unknown,
            _ => {}
        }
        let messages = match self.engine.messages(&ws, &task).await {
            Ok(messages) => messages,
            Err(crate::engine::EngineError::TaskNotFound(_)) => Vec::new(),
            Err(_) => return LeftoversState::Unknown,
        };
        if messages.iter().any(|m| {
            m.status != TaskMessageStatus::Answered
                && !automatic_message(&m.text, &pr.url)
                && before_merge(m, pr)
        }) {
            match self.engine.worker_can_answer(&ws, &task).await {
                Ok(true) => return LeftoversState::Still,
                Ok(false) => {}
                Err(_) => return LeftoversState::Unknown,
            }
        }
        let mut heads: Vec<String> = pr.head_sha.iter().cloned().collect();
        if let Some(t) = owner.task.as_ref() {
            if let Ok(Some(task_id)) = self.store.task_id_for_engine(&t.project_id, &t.engine_id) {
                if let Ok(siblings) = self.store.task_pull_requests(&task_id) {
                    for sibling in siblings {
                        if let Some(head) = sibling.head_sha {
                            if !heads.contains(&head) {
                                heads.push(head);
                            }
                        }
                    }
                }
            }
        }
        if heads.is_empty() {
            return LeftoversState::Made;
        }
        let mut unknown = false;
        let mut host_unasked = false;
        for head in &heads {
            let query = self.local_work_query(owner, head).await;
            match self.engine.local_work(&ws, &task, head, &query).await {
                Ok(work) if work.commits.is_empty() && !work.unknown => {
                    return LeftoversState::Made;
                }
                Ok(work) if work.unknown => unknown = true,
                Err(crate::engine::EngineError::TaskNotFound(_)) => {
                    return LeftoversState::Made;
                }
                Err(crate::engine::EngineError::HostUnasked(_)) => host_unasked = true,
                Err(_) => unknown = true,
                _ => {}
            }
        }
        if host_unasked && !unknown {
            LeftoversState::HostUnasked
        } else if unknown {
            LeftoversState::Unknown
        } else {
            LeftoversState::Still
        }
    }

    /// What a merge that landed anyway left: as [`Self::merge_holds`],
    /// except commits clean against a sibling pull request of the same
    /// task count as made, since a follow-up push carries them.
    async fn merge_left(&self, owner: &PrOwner) -> Vec<String> {
        let mut found = self.merge_holds(owner).await;
        if found
            .blocking
            .iter()
            .any(|b| b.starts_with("a local commit not on the pull request's head"))
        {
            let Ok((ws, task)) = owner_target(owner) else {
                return found.left();
            };
            if let Some(t) = owner.task.as_ref() {
                if let Ok(Some(task_id)) =
                    self.store.task_id_for_engine(&t.project_id, &t.engine_id)
                {
                    if let Ok(siblings) = self.store.task_pull_requests(&task_id) {
                        for sibling in siblings {
                            let Some(head) = sibling.head_sha else {
                                continue;
                            };
                            if Some(head.as_str()) == owner.pull_request.head_sha.as_deref() {
                                continue;
                            }
                            let query = self.local_work_query(owner, &head).await;
                            if matches!(
                                self.engine.local_work(&ws, &task, &head, &query).await,
                                Ok(work)
                                    if work.commits.is_empty()
                                        && !work.unknown
                                        && !work.uncommitted
                            ) {
                                found.blocking.retain(|b| {
                                    !b.starts_with("a local commit not on the pull request's head")
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }
        found.left()
    }

    /// What would be lost by merging `owner`'s pull request now: messages
    /// from the coordinator or a person the worker has not answered, and
    /// local commits past the pull request's head. Quark's own automatic
    /// messages about checks, conflicts or review comments do not count
    /// once the head is green and mergeable, as a ready pull request is.
    /// A message a replaced worker left unanswered is handed over to the
    /// new generation, which shows it as delivered again: it holds the
    /// merge until the new worker answers it, and only then clears. An
    /// unanswered message holds only while its worker can still answer:
    /// once the task finished or its worktree was given back,
    /// `worker_can_answer` is false and the merge may go ahead. A check
    /// that fails for any other reason sets `unknown`, which holds too.
    async fn merge_holds(&self, owner: &PrOwner) -> MergeHolds {
        let pr = &owner.pull_request;
        let Ok((ws, task)) = owner_target(owner) else {
            return MergeHolds::default();
        };
        let mut found = MergeHolds::default();
        let mut already_named: HashSet<String> = HashSet::new();
        match self.engine.messages(&ws, &task).await {
            Ok(messages) => {
                let unanswered: Vec<String> = messages
                    .iter()
                    .filter(|m| {
                        m.status != TaskMessageStatus::Answered
                            && !automatic_message(&m.text, &pr.url)
                            && before_merge(m, pr)
                    })
                    .map(|m| {
                        already_named.insert(m.id.clone());
                        format!(
                            "a message the worker has not answered: {}",
                            first_line(&m.text)
                        )
                    })
                    .collect();
                if !unanswered.is_empty() {
                    match self.engine.worker_can_answer(&ws, &task).await {
                        Ok(true) => found.blocking.extend(unanswered),
                        Ok(false) => found.unanswerable.extend(unanswered),
                        Err(e) => {
                            tracing::debug!(pr = %pr.url, error = %e, "worker liveness not read");
                            found.unknown = true;
                        }
                    }
                }
            }
            Err(crate::engine::EngineError::TaskNotFound(_)) => {
                // No worker at all: nothing can answer.
            }
            Err(e) => {
                tracing::debug!(pr = %pr.url, error = %e, "messages not read");
                found.unknown = true;
            }
        }
        // An open question (a form, a permission, a worker question)
        // holds the merge: the worker is waiting on the coordinator,
        // and merging now could land work the answer would change.
        match self.engine.open_decisions(&ws, &task).await {
            Ok(open) if !open.is_empty() => {
                // A worker may finish with its question open, so an
                // open decision can outlive the worker: hold only
                // while a worker can answer it.
                match self.engine.worker_can_answer(&ws, &task).await {
                    Ok(true) => found.blocking.push(format!(
                        "an open question is waiting for an answer: {}",
                        open.join(", ")
                    )),
                    Ok(false) => found.unanswerable.push(format!(
                        "an open question is waiting for an answer: {}",
                        open.join(", ")
                    )),
                    Err(e) => {
                        tracing::debug!(pr = %pr.url, error = %e, "worker liveness not read");
                        found.unknown = true;
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(pr = %pr.url, error = %e, "open decisions not read");
                found.unknown = true;
            }
        }
        // A `working` report after the worker's `done` started a new
        // round (a review comment) and marked the message that started
        // it as answered, but the round is not finished: merging now
        // could land the old commit without its changes. Hold while
        // that report is newest, as an unanswered message does: only
        // while a worker can answer, so a worker gone for good does
        // not hold a merge for ever.
        match self.unfinished_round_detail(&ws, &task, pr).await {
            (RoundState::Still, read) => {
                let had_read = !read.is_empty();
                let read: Vec<_> = read
                    .into_iter()
                    .filter(|m| !already_named.contains(&m.id))
                    .collect();
                for m in &read {
                    found.blocking.push(format!(
                        "the worker read a message and has not reported done or asked about it: {}",
                        first_line(&m.text)
                    ));
                }
                if !had_read {
                    found.blocking.push(
                        "the worker reported working after its last done, and its new round \
                         has not reported done yet"
                            .to_string(),
                    );
                }
            }
            (RoundState::Gone, read) => {
                let had_read = !read.is_empty();
                let read: Vec<_> = read
                    .into_iter()
                    .filter(|m| !already_named.contains(&m.id))
                    .collect();
                for m in &read {
                    found.unanswerable.push(format!(
                        "the worker read a message and has not reported done or asked about it: {}",
                        first_line(&m.text)
                    ));
                }
                if !had_read {
                    found.unanswerable.push(
                        "the worker reported working after its last done, and its new round \
                         has not reported done yet"
                            .to_string(),
                    );
                }
            }
            (RoundState::Unknown, _) => found.unknown = true,
            (RoundState::NoRound, _) | (RoundState::TaskGone, _) => {}
        }
        if let Some(head) = pr.head_sha.as_deref() {
            let query = self.local_work_query(owner, head).await;
            match self.engine.local_work(&ws, &task, head, &query).await {
                Ok(work) => {
                    for c in work.commits {
                        found.blocking.push(format!(
                            "a local commit not on the pull request's head: {c}"
                        ));
                    }
                    found.uncommitted = work.uncommitted;
                    found.unknown |= work.unknown;
                }
                Err(crate::engine::EngineError::TaskNotFound(_)) => {}
                Err(crate::engine::EngineError::HostUnasked(_)) => {
                    found.host_unasked = true;
                }
                Err(e) => {
                    tracing::debug!(pr = %pr.url, error = %e, "local work not read");
                    found.unknown = true;
                }
            }
        }
        if found.unknown {
            found.blocking.push(
                "whether the worker has unanswered messages or unpushed commits could not \
                 be told: waiting to check again"
                    .to_string(),
            );
        }
        found
    }

    /// Refreshes on start and every `interval` until the task is dropped.
    pub async fn run(self, interval: Duration) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            self.refresh().await;
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PrError {
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Forge(#[from] crate::forge::ForgeError),
    #[error("{0}")]
    Engine(#[from] crate::engine::EngineError),
    /// The pull request has no task, or the task's Project no workspace.
    #[error("{0}")]
    NoOwner(&'static str),
    /// The pull request targets a branch other than the default, so merging
    /// it would not land its change.
    #[error("{0}")]
    OffDefault(String),
    /// The pull request is stacked on another that is still open: the
    /// stack merges from the bottom up.
    #[error("{0}")]
    Stacked(String),
}

/// How long standing approval waits after a head's `tries`th try that ended
/// on its own: `after`, doubled per try, up to [`RETRY_MAX`].
fn retry_wait(after: Duration, tries: u32) -> Duration {
    after
        .saturating_mul(1 << tries.saturating_sub(1).min(16))
        .min(RETRY_MAX)
}

/// The first line of `text`, cut to a readable length for a hold reason.
fn first_line(text: &str) -> String {
    let line: String = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(120)
        .collect();
    match line.len() {
        n if n < text.lines().next().unwrap_or("").trim().len() => format!("{line}…"),
        _ => line,
    }
}

/// Whether `m` was sent before `pr` merged. A message sent after the
/// merge is about work after it, never left behind by it; a message with
/// no recorded time cannot be shown to be later, so it still counts.
fn before_merge(m: &quark_systems::TaskMessage, pr: &PullRequest) -> bool {
    let (Some(merged), Some(sent)) = (&pr.merged_at, &m.sent_at) else {
        return true;
    };
    use time::format_description::well_known::Rfc3339;
    match (
        time::OffsetDateTime::parse(merged, &Rfc3339),
        time::OffsetDateTime::parse(sent, &Rfc3339),
    ) {
        (Ok(merged), Ok(sent)) => sent < merged,
        _ => true,
    }
}

/// Whether `text` is one of Quark's own automatic messages to the worker
/// about `url` — a conflict, failed checks, a retarget, a review-loop
/// round or a relayed review comment — rather than a message from the
/// coordinator or a person. On a green, mergeable head such a message is
/// resolved or superseded, so it must not hold an automatic merge.
fn automatic_message(text: &str, url: &str) -> bool {
    text.starts_with(&format!("Your pull request {url} has merge conflicts"))
        || text.starts_with(&format!("Checks failed on your pull request {url}"))
        || text.contains(&format!(
            "cancelled on your pull request {url} before it finished"
        ))
        || text.starts_with(&format!("Your pull request {url} targets"))
        || text.contains("of Quark's review loop failed on your pull request")
        || text.contains(&format!("requested changes on your pull request {url}"))
        || text.contains(&format!("commented on your pull request {url}"))
}

/// Whether `kind` is a last-try reason: what the last attempt ended
/// with, worth keeping through a temporary hold or a rate limit.
/// Hold kinds, rate limits and cooldowns are not last-try reasons:
/// a rate limit's time may already have passed by the time a hold
/// clears, and a cooldown's too.
fn is_last_try(kind: MergeWaitKind) -> bool {
    matches!(
        kind,
        MergeWaitKind::Refused
            | MergeWaitKind::MainFailing
            | MergeWaitKind::GithubUnavailable
            | MergeWaitKind::BroughtUpToDate
            | MergeWaitKind::MergeError
    )
}

/// The wait to show for a hold found by `merge_holds`, in plain
/// words, with what the person can do. The first reason decides the
/// kind; `unknown` (a check that could not be made) is named by its
/// own sentence, which `merge_holds` puts in `blocking`.
fn hold_wait(found: &MergeHolds) -> (MergeWaitKind, String) {
    let first = found.blocking.first().map(String::as_str).unwrap_or("");
    if first.starts_with("an open question is waiting for an answer") {
        (
            MergeWaitKind::UnansweredMessage,
            "A question from the worker is still open. It merges once the question is answered or closed, or you can merge by hand."
                .to_string(),
        )
    } else if first.starts_with("the worker reported working after its last done") {
        (
            MergeWaitKind::UnansweredMessage,
            "The worker started a new round after its last done and has not reported done yet. It merges once the worker reports done, or you can merge by hand."
                .to_string(),
        )
    } else if first.starts_with("a message the worker has not answered") {
        (
            MergeWaitKind::UnansweredMessage,
            "A message to the worker is still unanswered. It merges once the worker answers, or you can merge by hand."
                .to_string(),
        )
    } else if first.starts_with("a local commit not on the pull request's head") {
        (
            MergeWaitKind::UnpushedCommits,
            "The worker has commits that are not pushed yet. It merges once the worker pushes them, or you can merge by hand."
                .to_string(),
        )
    } else if found.host_unasked {
        (
            MergeWaitKind::HostUnasked,
            "The worker host could not be asked whether the worker has unpushed commits. Quark will ask again, or you can merge by hand."
                .to_string(),
        )
    } else {
        (
            MergeWaitKind::CheckUnknown,
            "Quark could not check whether the worker has unanswered messages or unpushed commits. Quark will check again, or you can merge by hand."
                .to_string(),
        )
    }
}

/// The wait to show after a merge try ended without a merge, from
/// the try's typed cause. `None` when the try only ended on checks
/// still running or a cancelled check: those are shown on their
/// own. A brought-up-to-date wait carries the new head, so it
/// survives the sync that reads it.
fn attempt_wait(e: &PrError) -> Option<(MergeWaitKind, String, Option<String>)> {
    use quark_verify::RefusalCause;
    let (reason, cause) = match e {
        PrError::Engine(EngineError::MergeRefused { reason, cause, .. }) => {
            (Some(reason.as_str()), Some(cause))
        }
        PrError::Forge(_) => {
            return Some((
                MergeWaitKind::GithubUnavailable,
                "GitHub did not answer, so Quark could not try. It will try again.".to_string(),
                None,
            ));
        }
        // A read or write failed before anything was decided: not
        // GitHub's fault in particular, and tried again.
        PrError::Engine(EngineError::Unreachable(_) | EngineError::HostUnasked(_))
        | PrError::Engine(EngineError::Command(_) | EngineError::Parse(_) | EngineError::Io(_))
        | PrError::Store(_) => {
            return Some((
                MergeWaitKind::MergeError,
                "Something went wrong while merging. Quark will try again.".to_string(),
                None,
            ));
        }
        PrError::NoOwner(r) => return Some((MergeWaitKind::Refused, refused_text(r), None)),
        PrError::OffDefault(ref r) | PrError::Stacked(ref r) => {
            return Some((MergeWaitKind::Refused, refused_text(r), None));
        }
        PrError::Engine(EngineError::Invalid(r)) => {
            return Some((MergeWaitKind::Refused, refused_text(r), None));
        }
        _ => return None,
    };
    match cause? {
        RefusalCause::ChecksRunning | RefusalCause::CheckCancelled => None,
        RefusalCause::RebasedWaiting(head) => Some((
            MergeWaitKind::BroughtUpToDate,
            "Quark brought this up to date and is checking the updated version. It merges once those checks pass."
                .to_string(),
            Some(head.clone()),
        )),
        RefusalCause::RebasedGatesFailed(names) => Some((
            MergeWaitKind::Refused,
            format!(
                "Quark brought this up to date, but the checks it ran on the updated version did not pass: {}. It won't try the same commits again \u{2014} push a fix, or merge by hand.",
                name_list(names)
            ),
            None,
        )),
        RefusalCause::Conflict => Some((
            MergeWaitKind::Refused,
            "The change does not merge cleanly into the base branch. Quark won't try the same commits again \u{2014} fix the conflicts and push, or merge by hand."
                .to_string(),
            None,
        )),
        RefusalCause::ChecksFailed(names) => Some((
            MergeWaitKind::Refused,
            if names.len() == 1 {
                format!(
                    "The check {} failed. Quark won't try the same commits again \u{2014} fix it and push, or merge by hand.",
                    names[0]
                )
            } else {
                format!(
                    "The checks {} failed. Quark won't try the same commits again \u{2014} fix them and push, or merge by hand.",
                    name_list(names)
                )
            },
            None,
        )),
        RefusalCause::GatesFailed(names) => Some((
            MergeWaitKind::Refused,
            format!(
                "The checks Quark ran did not pass: {}. Quark won't try the same commits again \u{2014} push a fix, or merge by hand.",
                name_list(names)
            ),
            None,
        )),
        RefusalCause::MethodNotAllowed => Some((
            MergeWaitKind::Refused,
            "The repository does not allow the merge method Quark would use. Quark won't try the same commits again \u{2014} merge by hand."
                .to_string(),
            None,
        )),
        RefusalCause::MainFailing => Some((
            MergeWaitKind::MainFailing,
            MAIN_FAILING_TEXT.to_string(),
            None,
        )),
        RefusalCause::MainMoved => Some((
            MergeWaitKind::GithubUnavailable,
            "The base branch changed while Quark was checking. It will try again.".to_string(),
            None,
        )),
        // The head moved: the next pass decides on the new head,
        // so no wait is recorded for the old one.
        RefusalCause::HeadMoved => None,
        RefusalCause::ForgeUnavailable => Some((
            MergeWaitKind::GithubUnavailable,
            "GitHub did not answer, so Quark could not try. It will try again."
                .to_string(),
            None,
        )),
        RefusalCause::Refused => Some((
            MergeWaitKind::Refused,
            refused_text(reason.unwrap_or("")),
            None,
        )),
    }
}

/// Names up to three, then how many more: "a, b and 2 more".
fn name_list(names: &[String]) -> String {
    if names.is_empty() {
        return "some checks".to_string();
    }
    let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let mut out = shown.join(", ");
    if names.len() > 3 {
        out.push_str(&format!(", and {} more", names.len() - 3));
    }
    out
}

/// A refusal with its own reason, in plain words and without commit
/// ids: the reason first (capital first), then what the person can
/// do. The page title and row lead already say Quark can't merge
/// this by itself, so the text does not repeat it.
fn refused_text(reason: &str) -> String {
    let clean = clean_reason(reason);
    if clean.is_empty() {
        "It won't try the same commits again \u{2014} merge by hand.".to_string()
    } else {
        let mut chars = clean.chars();
        let first = chars
            .next()
            .unwrap_or_default()
            .to_uppercase()
            .collect::<String>();
        format!(
            "{first}{}. It won't try the same commits again \u{2014} fix what it names and push, or merge by hand.",
            chars.as_str()
        )
    }
}

/// Drop commit ids (long hex tokens) from a reason.
fn clean_reason(reason: &str) -> String {
    reason
        .split_whitespace()
        .filter(|w| {
            let token = w.trim_matches(|c: char| c == ',' || c == '.' || c == ':' || c == ';');
            !(token.len() >= 7 && token.chars().all(|c| c.is_ascii_hexdigit()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How long a stored wait has lasted, from its recorded start.
fn wait_since_elapsed(wait: &quark_systems::MergeWait) -> Duration {
    use time::format_description::well_known::Rfc3339;
    let Some(since) = wait
        .since
        .as_deref()
        .and_then(|s| time::OffsetDateTime::parse(s, &Rfc3339).ok())
    else {
        return Duration::ZERO;
    };
    let d = time::OffsetDateTime::now_utc() - since;
    Duration::from_secs(d.whole_seconds().max(0) as u64)
}

/// When `until` falls, in RFC 3339, for showing a rate limit.
fn until_rfc3339(until: std::time::Instant) -> String {
    let secs = until
        .saturating_duration_since(std::time::Instant::now())
        .as_secs();
    (time::OffsetDateTime::now_utc() + time::Duration::seconds(secs as i64))
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formatting never fails for UTC")
}

/// Whether `e` refused a merge only because its base branch was failing.
/// Such a refusal is not final for the head: standing approval tries the
/// head again once the base passes or a person overrode the guardrail.
fn is_main_failing(e: &PrError) -> bool {
    matches!(
        e,
        PrError::Engine(EngineError::MergeRefused {
            cause: quark_verify::RefusalCause::MainFailing,
            ..
        })
    )
}

/// Whether a merge that failed with `e` can go through later with no one
/// acting on the pull request, so standing approval tries it again.
fn ends_on_its_own(e: &PrError) -> bool {
    match e {
        PrError::Engine(EngineError::MergeRefused { retry, .. }) => *retry,
        // The request is wrong, and stays wrong until someone changes it.
        PrError::Engine(
            EngineError::Invalid(_)
            | EngineError::TaskNotFound(_)
            | EngineError::Queued(_)
            | EngineError::WorkspaceNotFound(_),
        )
        | PrError::NoOwner(_)
        | PrError::OffDefault(_)
        | PrError::Stacked(_) => false,
        // A read or write failed before anything was decided.
        PrError::Engine(
            EngineError::Command(_)
            | EngineError::Unreachable(_)
            | EngineError::HostUnasked(_)
            | EngineError::Parse(_)
            | EngineError::Io(_),
        )
        | PrError::Store(_)
        | PrError::Forge(_) => true,
    }
}

/// Everything `pr`'s worker should be told, each once: what it is about
/// (the head commit for a conflict or failed checks, the review's id for a
/// review), what kind, and the message.
fn worker_problems(
    pr: &PullRequest,
    threaded: &std::collections::HashSet<String>,
    cooldown_on: bool,
) -> Vec<(String, &'static str, String)> {
    let mut out = Vec::new();
    if let Some((problem, message)) = worker_problem(pr) {
        out.push((pr.head_sha.clone().unwrap_or_default(), problem, message));
    }
    for r in pr
        .reviews
        .iter()
        .filter(|r| asks_worker(pr, r, threaded, cooldown_on))
    {
        out.push((r.id.clone(), "review", review_message(pr, r)));
    }
    out
}

/// Longest review text quoted to a worker; it reads the rest itself.
const REVIEW_QUOTE: usize = 4000;

/// Whether review `r` asks `pr`'s worker for something: changes requested,
/// or a comment with something to say from a person, on the head as it is
/// now (a push answers the reviews before it). The author's own reviews,
/// and bots' comments, are left out.
fn asks_worker(
    pr: &PullRequest,
    r: &Review,
    threaded: &std::collections::HashSet<String>,
    cooldown_on: bool,
) -> bool {
    if r.commit.is_none() || r.commit != pr.head_sha {
        return false;
    }
    if r.author.is_some() && r.author == pr.author {
        return false;
    }
    // The review loop tells the worker itself.
    if crate::review_loop::report::is_ours(&r.body) {
        return false;
    }
    match r.state {
        ReviewState::ChangesRequested => true,
        ReviewState::Commented => {
            // A person's comment asks; a bot's plain comment does not.
            // A bot review that started inline threads (Codex's
            // findings, even with no summary body) asks only while
            // the cooldown is on: sending it otherwise would change
            // every Project, and an unanswered message holds a merge.
            (cooldown_on && threaded.contains(&r.id))
                || (!r.body.trim().is_empty() && !r.author.as_deref().is_some_and(is_bot))
        }
        _ => false,
    }
}

fn is_bot(login: &str) -> bool {
    login.ends_with("[bot]") || login == "github-actions"
}

/// What a worker is told about review `r` on its pull request.
pub fn review_message(pr: &PullRequest, r: &Review) -> String {
    let url = &pr.url;
    let who = r.author.as_deref().unwrap_or("A reviewer");
    let what = match r.state {
        ReviewState::ChangesRequested => "requested changes on",
        _ => "commented on",
    };
    let mut body = r.body.trim().to_string();
    if body.len() > REVIEW_QUOTE {
        let mut end = REVIEW_QUOTE;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
        body.push_str("\n[...]");
    }
    let quoted = match body.is_empty() {
        true => String::new(),
        false => format!(":\n\n{body}"),
    };
    format!(
        "{who} {what} your pull request {url}{quoted}\n\nRead every comment on it, inline ones \
         too (`gh pr view {url} --comments`, and `gh api repos/{}/pulls/{}/comments`). Make \
         the changes it asks for on the same branch and push, then reply on each thread with \
         what you did or why not.\n\nReview {} on this head.",
        pr.repo, pr.number, r.id
    )
}

/// What a refused merge says when its worker is resolving the conflict.
const RESOLVING: &str = "Its worker was asked to resolve the conflicts and push";

/// What a worker is told to do about its pull request's conflicts. It merges
/// the base in rather than rebasing: many workers may not force-push (on Quark
/// Cloud, Kiro's rules deny it), and a branch that merged its base in is
/// brought up to date by a merge from then on.
fn conflict_message(url: &str, base: &str) -> String {
    format!(
        "Your pull request {url} has merge conflicts with {base}. Fetch the latest \
         {base} from the remote that hosts the pull request, merge it into your branch, \
         resolve the conflicts, commit and push the same branch. Do not rebase or force-push."
    )
}

/// Asks the pull request's worker to resolve the conflict a merge of its
/// current head was refused for, once per head, and says what happens next.
/// The forge may call that head mergeable, so nothing else would ask.
async fn ask_to_resolve(
    store: &Arc<Store>,
    engine: &dyn EngineAdapter,
    pr: &PullRequest,
    target: Option<(WorkspaceRef, String)>,
) -> &'static str {
    const NOBODY: &str = "No worker could be asked to resolve it: ask the coordinator to start \
                          a task that rebases it and resolves the conflicts";
    let (Some((ws, task)), Some(head)) = (target, pr.head_sha.clone()) else {
        return NOBODY;
    };
    let told = {
        let (store, id, head) = (store.clone(), pr.id.clone(), head.clone());
        tokio::task::spawn_blocking(move || store.conflict_told(&id, &head)).await
    };
    if matches!(told, Ok(Ok(true))) {
        return RESOLVING;
    }
    let message = conflict_message(&pr.url, pr.base_ref.as_deref().unwrap_or("its base branch"));
    let start_id = crate::generation_recorder::note_quark_start(
        store.clone(),
        ws.project_id.clone(),
        task.clone(),
        "pr_center",
        quark_systems::GenerationCause::Wake,
    )
    .await;
    if let Err(e) = engine.send_message(&ws, &task, &message, start_id).await {
        tracing::warn!(pr = %pr.url, error = %e, "worker not asked to resolve a conflict");
        return NOBODY;
    }
    let (store, id) = (store.clone(), pr.id.clone());
    let marked = tokio::task::spawn_blocking(move || store.mark_conflict_told(&id, &head)).await;
    if !matches!(marked, Ok(Ok(()))) {
        tracing::warn!(pr = %pr.url, "conflict not marked told");
    }
    RESOLVING
}

/// What stands in `pr`'s way, and the steering message that says so. A
/// conflict comes first: checks do not run on a conflicted head.
fn worker_problem(pr: &PullRequest) -> Option<(&'static str, String)> {
    let url = &pr.url;
    let base = pr.base_ref.as_deref().unwrap_or("its base branch");
    if pr.mergeable == Mergeability::Conflicting {
        return Some(("conflict", conflict_message(url, base)));
    }
    if pr.checks_state == ChecksState::Failing {
        return Some((
            "checks",
            format!(
                "Checks failed on your pull request {url}. Read the failures, fix them on the \
                 same branch and push."
            ),
        ));
    }
    if pr.checks_state == ChecksState::Cancelled {
        let cancelled: Vec<&quark_systems::Check> = pr
            .checks
            .iter()
            .filter(|c| c.status == quark_systems::CheckStatus::Cancelled)
            .collect();
        let (subject, verb) = match cancelled.len() {
            0 => ("A check".to_string(), "was"),
            1 => (cancelled[0].name.clone(), "was"),
            _ => {
                let names: Vec<&str> = cancelled.iter().map(|c| c.name.as_str()).collect();
                let list = format!(
                    "{} and {}",
                    names[..names.len() - 1].join(", "),
                    names[names.len() - 1]
                );
                (list, "were")
            }
        };
        let rerun = match cancelled.first().and_then(|c| c.details_url.as_deref()) {
            Some(link) => format!(
                "Rerun just that job once: from its link ({link}) take the run id, then \
                 `gh run view <run-id> --json jobs --jq '.jobs[] | {{name, databaseId}}'` \
                 to find the job's databaseId, and `gh run rerun <run-id> --job <databaseId>`. \
                 The number in the job's link is not the databaseId."
            ),
            None => "Rerun just that job once from its link on the pull request.".to_string(),
        };
        return Some((
            "cancelled",
            format!(
                "{subject} {verb} cancelled on your pull request {url} before it finished. \
                 A cancelled check says nothing about your change: do not change anything \
                 for it, and make no new commit for it. {rerun} If it is cancelled again, \
                 leave it and say so in your report."
            ),
        ));
    }
    None
}

/// What a worker is told when its pull request's base branch already
/// merged into `default_branch`.
pub fn retarget_message(url: &str, base: &str, default_branch: &str) -> String {
    format!(
        "Your pull request {url} targets {base}, whose own pull request has already merged. \
         Merged as it is, its change lands on {base} and never reaches {default_branch}. \
         Merge the latest {default_branch} into it, resolve any conflicts, push the same branch \
         (no force-push is needed), \
         and change its base to {default_branch} (gh pr edit {url} --base {default_branch})."
    )
}

/// Why a pull request whose base is no merge target is not merged.
pub fn off_target_message(url: &str, base: &str, default_branch: &str) -> String {
    format!(
        "{url} targets {base}, not {default_branch}: merged now, its change would not reach \
         {default_branch}. Change its base to {default_branch} first, or let its repo merge \
         into other branches in the Project's settings."
    )
}

/// Reads one pull request from its forge and projects it. A failed read is
/// recorded on the pull request and returned.
pub async fn sync(
    store: &Arc<Store>,
    forge: &dyn Forge,
    id: &str,
    url: &str,
) -> Result<PullRequest, PrError> {
    // Reactions and thread resolution are read only for a Project
    // with the cooldown on (and a named reviewer, for reactions);
    // the forge keeps the flags until the next sync of this pull
    // request, and a failed read leaves the last ones in place.
    {
        let pid = id.to_string();
        let store1 = store.clone();
        if let Ok(Ok(owner)) =
            tokio::task::spawn_blocking(move || store1.pull_request_owner(&pid)).await
        {
            let project_id = owner.pull_request.project_id.clone();
            let store = store.clone();
            if let Ok(Ok(project)) =
                tokio::task::spawn_blocking(move || store.get_project(&project_id)).await
            {
                forge.watch_cooldown(
                    url,
                    project.merge_cooldown_minutes > 0,
                    project.merge_cooldown_minutes > 0 && project.merge_cooldown_reviewer.is_some(),
                );
            }
        }
    }
    let mut read = forge.pull_request(url).await;
    // A failed read of the default branch keeps the one recorded.
    if let Ok(pr) = read.as_mut() {
        match forge.default_branch(url).await {
            Ok(b) => pr.default_branch = b,
            Err(e) => tracing::debug!(pr = url, error = %e, "default branch not read"),
        }
    }
    // A thread resolved on GitHub may not move `updatedAt`, so a
    // pull request waiting on a review re-reads its thread
    // resolution at most every five minutes (throttled in the
    // forge), only while it waits that way.
    {
        let pid = id.to_string();
        let store1 = store.clone();
        let waiting = tokio::task::spawn_blocking(move || {
            store1
                .get_merge_wait(&pid)
                .ok()
                .flatten()
                .is_some_and(|w| w.kind == MergeWaitKind::ReviewUnanswered)
        })
        .await
        .unwrap_or(false);
        if waiting {
            if let Some(resolved) = forge.thread_resolution_now(url).await {
                if let Ok(pr) = read.as_mut() {
                    pr.thread_resolved = Some(resolved);
                }
            }
        }
    }
    // The state before this read, so a draft becoming ready is
    // known to be a marking, and which head it was on.
    let (old_state, old_head) = {
        let pid = id.to_string();
        let store1 = store.clone();
        tokio::task::spawn_blocking(move || {
            store1
                .get_pull_request(&pid)
                .ok()
                .map(|p| (p.state, p.head_sha))
                .unwrap_or((PullRequestState::Closed, None))
        })
        .await
        .unwrap_or((PullRequestState::Closed, None))
    };
    let store = store.clone();
    let id = id.to_string();
    let apply_store = store.clone();
    let apply_id = id.clone();
    let res = tokio::task::spawn_blocking(move || match read {
        Ok(pr) => apply_store
            .apply_forge_pr(&apply_id, &pr)
            .map_err(PrError::from),
        Err(e) => {
            match &e {
                ForgeError::NotFound(_) => apply_store.set_pr_missing(&apply_id, &e.to_string())?,
                _ => apply_store.set_pr_sync_error(&apply_id, &e.to_string())?,
            }
            Err(PrError::from(e))
        }
    })
    .await
    .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))?;
    let transition = match &res {
        Ok(new)
            if old_state == PullRequestState::Draft
                && new.state == PullRequestState::Open
                && new.head_sha.is_some() =>
        {
            Some(new.head_sha.clone().unwrap())
        }
        _ => None,
    };
    if let Some(head) = transition {
        if Some(head.as_str()) == old_head.as_deref() {
            // Marked ready at the head Quark last saw: that
            // head was approved. Read its content id now,
            // while the pull request sits on it.
            let store = store.clone();
            let id = id.clone();
            if let Some(patch) = patch_id_for(forge, url, &head).await {
                let head = head.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.set_approved_patch_id(&id, &head, &patch)
                })
                .await;
            }
        } else {
            // The head moved while it was a draft, or between
            // the marking and this first look at the ready
            // pull request. The store already wrote the row
            // unknown; only an answer that this head was pushed
            // before the marking turns it into an approval, and
            // only while the row is still in that state for this
            // head. Anything else — a push after the marking, no
            // answer, an error — leaves it unknown and held.
            if matches!(forge.ready_head_approved(url, &head).await, Ok(Some(true))) {
                let patch = patch_id_for(forge, url, &head).await;
                let store = store.clone();
                let id = id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.resolve_approved_unknown(&id, &head, &head, patch.as_deref())
                })
                .await;
            }
        }
    }
    res
}

/// The content id of `head`'s diff, or `None` when the diff cannot
/// be read whole or is no longer that head's.
async fn patch_id_for(forge: &dyn Forge, url: &str, head: &str) -> Option<String> {
    let (diff, cut) = forge.diff(url).await.ok()?;
    let now = forge.pull_request_head(url).await.ok()?;
    (!cut && now.sha.as_deref() == Some(head)).then(|| crate::review_loop::patch::id(&diff))
}

/// A head id as a person reads it: eight characters.
fn short_sha(head: &str) -> &str {
    head.get(..8).unwrap_or(head)
}

/// The wait text for a head that differs from the approved head.
fn approved_head_changed_text(approved: &str, head: &str) -> String {
    format!(
        "This pull request was marked ready at {} and a different change was pushed as {}. \
         Quark will not merge it by itself: ask the coordinator to release it, or merge \
         by hand.",
        short_sha(approved),
        short_sha(head)
    )
}

/// The coordinator's reason for a changed head, with the full
/// ids. `compare` is present only on the telling pass; when it
/// was not fetched (already told) or could not be read, the
/// reason says so instead of inventing a file list.
fn approved_head_changed_reason(
    url: &str,
    approved: &str,
    head: &str,
    compare: Option<&crate::forge::Compare>,
    tell: bool,
) -> String {
    let what = match (tell, compare) {
        (true, Some(compare)) => {
            let shown: Vec<String> = compare
                .files
                .iter()
                .take(20)
                .map(|f| format!("{} +{} -{}", f.filename, f.additions, f.deletions))
                .collect();
            let more = compare.files.len().saturating_sub(shown.len());
            format!(
                "{} commit{} between {approved} and {head}, from the common commit: \
                 files changed in the new head since the common commit: {}{}",
                compare.commits,
                if compare.commits == 1 { "" } else { "s" },
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )
        }
        (true, None) => "the compare could not be read, so no file list follows".to_string(),
        (false, _) => "already told of this head".to_string(),
    };
    format!(
        "{url} was marked ready at {approved} and a different change was pushed as {head} \
         ({what}). The automatic merge is held until the coordinator releases it with \
         `release_merge` naming {head}, the pull request goes back to draft and is marked \
         ready again, or a person merges by hand."
    )
}

/// Takes a pull request out of the PR center and off every task that names
/// it, in the engine first so its next snapshot does not bring it back.
/// Nothing changes on the forge. A task in review that has no other
/// completes; one whose others all landed completes on the next refresh.
pub async fn remove(
    store: &Arc<Store>,
    engine: &dyn EngineAdapter,
    id: &str,
) -> Result<PullRequest, PrError> {
    let join = |e: tokio::task::JoinError| PrError::Store(StoreError::Invalid(e.to_string()));
    let (s, pid) = (store.clone(), id.to_string());
    let (pr, tasks) = tokio::task::spawn_blocking(move || s.pull_request_tasks(&pid))
        .await
        .map_err(join)??;
    for t in tasks {
        let Some(root) = t.workspace_path else {
            continue;
        };
        let ws = WorkspaceRef {
            project_id: t.project_id,
            root: root.into(),
        };
        engine
            .remove_pull_request(&ws, &t.engine_id, &pr.url)
            .await?;
    }
    let (s, pid) = (store.clone(), id.to_string());
    tokio::task::spawn_blocking(move || s.remove_pull_request(&pid))
        .await
        .map_err(join)??;
    Ok(pr)
}

/// The engine workspace and task that own a pull request.
pub fn owner_target(owner: &PrOwner) -> Result<(WorkspaceRef, String), PrError> {
    let task = owner
        .task
        .as_ref()
        .ok_or(PrError::NoOwner("no task owns this pull request"))?;
    let root = task.workspace_path.as_ref().ok_or(PrError::NoOwner(
        "the pull request's Project has no workspace attached",
    ))?;
    Ok((
        WorkspaceRef {
            project_id: task.project_id.clone(),
            root: root.into(),
        },
        task.engine_id.clone(),
    ))
}

/// Closes the pull request on its forge without merging it, then reads it
/// back. Any pull request can be closed, whatever its task's state, so none
/// is left with no way out. A task whose pull requests all end closed fails
/// on the next pass (see [`PrCenter::refresh`]).
pub async fn close(
    store: &Arc<Store>,
    forge: &dyn Forge,
    pr: &PullRequest,
) -> Result<PullRequest, PrError> {
    forge.close(&pr.url).await?;
    sync(store, forge, &pr.id, &pr.url).await
}

/// Where a merge goes: the owning task, or the Project's workspace for a
/// pull request no task owns.
enum Target {
    Task(WorkspaceRef, String),
    Untasked(WorkspaceRef),
}

/// What the coordinator does about a change the user has not seen.
const ASK_AGAIN: &str = "Look at what changed, then ask the user with `ask_user`, naming the \
                         pull request, whether to merge the new version, and quote their answer \
                         to `merge_pull_request`";

/// What the coordinator does about a change made to resolve a conflict: it
/// checks the change and finishes the merge the user asked for.
fn changed_by_a_conflict(head: &str) -> String {
    format!(
        "It had a conflict to resolve, so look at what changed: if it only resolves that and is \
         still the change the user asked for, call `merge_pull_request` with `head` {head} to \
         go on. If it does more, ask the user with `ask_user`, naming the pull request, first"
    )
}

/// Takes the user's ask, passed on by the coordinator, to merge `pr`. `said`
/// is the user's own words; without a message or answer of theirs that holds
/// them, nothing is merged. An ask covers one change, with one exception: when
/// the change had to be reworked to resolve a conflict, the coordinator looks
/// at the result and goes on with the same ask by naming the head it looked at
/// (`reviewed`). What to tell the coordinator, or why not.
pub fn request_merge(
    store: &Store,
    pr: &PullRequest,
    said: &str,
    reviewed: Option<&str>,
) -> Result<Result<String, String>, StoreError> {
    let url = &pr.url;
    match pr.state {
        PullRequestState::Open => {}
        PullRequestState::Draft => {
            return Ok(Err(format!(
                "{url} is still a draft: have its worker mark it ready for review first"
            )))
        }
        s => return Ok(Err(format!("{url} is already {}", s.as_str()))),
    }
    let Some(head) = pr.head_sha.as_deref() else {
        return Ok(Err(format!(
            "Quark has not read {url} yet: try again in a minute"
        )));
    };
    let before = store.merge_request(&pr.id)?;
    let (ask, said) = if let Some(reviewed) = reviewed {
        if reviewed != head {
            return Ok(Err(format!(
                "{url} is on {head}, not {reviewed}: look at the head it is on now"
            )));
        }
        let Some(before) = before.filter(|b| !b.cancelled) else {
            return Ok(Err(format!(
                "the user has no ask to merge {url} to go on with: quote theirs in `said`"
            )));
        };
        if before.head_sha != head && !store.conflict_told(&pr.id, &before.head_sha)? {
            return Ok(Err(format!(
                "the user asked to merge {url} at {}, and it did not change to resolve a \
                 conflict: ask them with `ask_user`, naming the pull request, whether to merge \
                 the new version",
                before.head_sha
            )));
        }
        (before.ask_id, before.said)
    } else {
        let Some(ask) = store.user_asked(&pr.project_id, said, url, pr.number)? else {
            return Ok(Err(format!(
                "the user has not asked for this in the last day in those words: `said` must \
                 quote, word for word, their message to you, or their answer to a decision that \
                 names the pull request. If they did not ask, or wrote it somewhere Quark cannot \
                 see (the terminal), ask them with `ask_user`, naming {url}"
            )));
        };
        if let Some(before) = before.filter(|b| b.ask_id == ask && b.head_sha != head) {
            if !store.rebased_from(url, head)?.contains(&before.head_sha) {
                let next = if !before.cancelled && store.conflict_told(&pr.id, &before.head_sha)? {
                    changed_by_a_conflict(head)
                } else {
                    ASK_AGAIN.to_string()
                };
                return Ok(Err(format!(
                    "that ask was for {url} at {}, and a different change is there now ({head}). \
                     {next}",
                    before.head_sha
                )));
            }
        }
        (ask, said.to_string())
    };
    store.request_merge(&pr.id, head, &ask, &said)?;
    let now = if pr.mergeable == Mergeability::Conflicting {
        "It conflicts with its base branch now, so its worker is asked to resolve that first."
    } else {
        match pr.checks_state {
            ChecksState::Failing => {
                "Its checks are failing now, so its worker has to fix them first."
            }
            ChecksState::Pending => "Its checks are still running, so it waits for them.",
            ChecksState::Cancelled => "A check was cancelled, so it waits until that runs again.",
            ChecksState::Passing | ChecksState::None => "It starts within a minute or so.",
        }
    };
    Ok(Ok(format!(
        "Quark will merge {url} at {head}, bringing it up to date first if needed. {now} You are \
         woken when it has merged, or if it cannot merge or its change is replaced; do not check \
         on it."
    )))
}

/// Merges through the engine, making a draft the review loop holds ready first, then reads the result back from the forge.
/// A person's own merge (`by_hand`) records the decided head as
/// approved before the guarded merge starts, so a head the merge
/// rebases from it is not held again; standing approval does not.
pub async fn merge(
    store: &Arc<Store>,
    engine: &dyn EngineAdapter,
    forge: &dyn Forge,
    owner: &PrOwner,
    method: Option<quark_systems::MergeMethod>,
    by_hand: bool,
) -> Result<PullRequest, PrError> {
    let pr = &owner.pull_request;
    let target = match owner_target(owner) {
        Ok((ws, task)) => Target::Task(ws, task),
        // No task owns it (the coordinator opened it itself): it merges
        // through the same guarded merge from its Project's workspace.
        Err(_) if owner.task.is_none() => {
            let store = store.clone();
            let project_id = pr.project_id.clone();
            let project = tokio::task::spawn_blocking(move || store.get_project(&project_id))
                .await
                .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??;
            let root = project.workspace_path.ok_or(PrError::NoOwner(
                "the pull request's Project has no workspace attached",
            ))?;
            Target::Untasked(WorkspaceRef {
                project_id: pr.project_id.clone(),
                root: root.into(),
            })
        }
        Err(e) => return Err(e),
    };
    let below = {
        let store = store.clone();
        let id = pr.id.clone();
        tokio::task::spawn_blocking(move || store.stacked_on(&id))
            .await
            .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??
    };
    if let Some((below, base, default_branch)) = below {
        return Err(PrError::Stacked(format!(
            "{} is stacked on {below}, which is still open: merge {below} first. Once it \
             has merged, this one moves onto {default_branch} and merges from there \
             (its base is {base} until then).",
            pr.url
        )));
    }
    let closed_below = {
        let store = store.clone();
        let id = pr.id.clone();
        tokio::task::spawn_blocking(move || store.closed_below(&id))
            .await
            .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??
    };
    if let Some((below, base, default_branch)) = closed_below {
        return Err(PrError::OffDefault(format!(
            "{} is stacked on {base}, whose pull request {below} was closed without merging. \
             Its branch still carries {below}'s commits: rebase it onto {default_branch} \
             without them and change its base to {default_branch}, retarget it to \
             {default_branch} as it is to keep them, or close it.",
            pr.url
        )));
    }
    let off = {
        let store = store.clone();
        let id = pr.id.clone();
        tokio::task::spawn_blocking(move || store.off_default(&id))
            .await
            .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??
    };
    if let Some((base, default_branch)) = off {
        return Err(PrError::OffDefault(off_target_message(
            &pr.url,
            &base,
            &default_branch,
        )));
    }
    // Do not merge on a state that cannot be read: a fresh read, going
    // first during a rate-limit hold, must succeed, and
    // a still-open pull request must read mergeable; or the merge waits
    // (a forge error ends on its own, so standing approval tries again).
    // The stored record may be stale after a rate limit. An already-final
    // state is left for the engine to refuse as before.
    let fresh = match forge.pull_request_now(&pr.url).await {
        Ok(f) => f,
        Err(ForgeError::RateLimited(m)) => {
            return Err(PrError::Forge(ForgeError::RateLimited(m)));
        }
        Err(e) => return Err(PrError::Forge(e)),
    };
    if !fresh.state.is_final() && !matches!(fresh.mergeable, Mergeability::Mergeable) {
        return Err(PrError::Forge(ForgeError::Command(format!(
            "pull request state could not be confirmed as mergeable (state {:?}, mergeable {:?}): try again shortly",
            fresh.state, fresh.mergeable
        ))));
    }
    // The decision was for `pr`'s head: pass it down as the
    // expected head, so the guarded merge waits instead of
    // verifying and merging a push that arrived since. (The
    // fresh read above only confirms mergeability; it is the
    // expected head that pins the merge to the decided head.)
    let expected_head = pr.head_sha.clone();
    crate::review_loop::ready_to_merge(forge, pr).await?;
    // The Project's re-check setting, read fresh for each merge: two
    // finished pull requests in a row are each compared against main's
    // newest commit, and a setting changed between them takes effect.
    let (recheck, exempt) = {
        let store = store.clone();
        let project_id = pr.project_id.clone();
        match tokio::task::spawn_blocking(move || store.get_project(&project_id)).await {
            Ok(Ok(project)) => (project.merge_recheck, project.merge_recheck_exempt),
            _ => (
                quark_systems::MergeRecheck::Always,
                quark_systems::default_merge_recheck_exempt(),
            ),
        }
    };
    // A person's merge is a release of the head it was decided
    // on: record it before the guarded merge starts, so a head
    // the merge rebases from it is approved too. Only when the
    // fresh read still shows that head: a head that moved gets
    // the 409 below, and is not released. A pull request with
    // no approved-head row (never a draft) stays as it is.
    if by_hand {
        if let (Some(was), Some(now)) = (pr.head_sha.as_deref(), fresh.head_sha.as_deref()) {
            if was == now {
                let store = store.clone();
                let id = pr.id.clone();
                let was = was.to_string();
                let _ = tokio::task::spawn_blocking(move || store.release_approved_head(&id, &was))
                    .await;
            }
        }
    }
    let untasked = matches!(target, Target::Untasked(..));
    let resolver = match &target {
        Target::Task(ws, task) => Some((ws.clone(), task.clone())),
        Target::Untasked(_) => None,
    };
    let merged = match target {
        Target::Task(ws, task) => {
            engine
                .merge_pull_request_with_recheck_expected(
                    &ws,
                    &task,
                    &pr.url,
                    method,
                    recheck,
                    &exempt,
                    expected_head.as_deref(),
                )
                .await
        }
        Target::Untasked(ws) => {
            engine
                .merge_untasked_pull_request_with_recheck_expected(
                    &ws,
                    &pr.url,
                    method,
                    recheck,
                    &exempt,
                    expected_head.as_deref(),
                )
                .await
        }
    };
    if let Err(EngineError::MergeRefused {
        cause: quark_verify::RefusalCause::HeadMoved,
        ..
    }) = &merged
    {
        // A new commit was pushed after the decision: read the
        // pull request again so the app shows the new head, then
        // refuse clearly. Standing approval re-decides next pass.
        let _ = sync(store, forge, &pr.id, &pr.url).await;
        return Err(EngineError::MergeRefused {
            reason: "a new commit was pushed; look at it and merge again".to_string(),
            retry: true,
            cause: quark_verify::RefusalCause::HeadMoved,
        }
        .into());
    }
    if let Err(EngineError::MergeRefused {
        reason,
        retry,
        cause: quark_verify::RefusalCause::Conflict,
    }) = &merged
    {
        // Not when the clone lacks the base's tip: no worker can fix that.
        if reason.contains(quark_verify::REPLAY_CONFLICT) {
            let next = ask_to_resolve(store, engine, pr, resolver).await;
            return Err(EngineError::MergeRefused {
                reason: format!("{reason}. {next}"),
                retry: *retry,
                cause: quark_verify::RefusalCause::Conflict,
            }
            .into());
        }
    }
    merged?;
    if untasked {
        // The merge is recorded with no task, which already wakes the
        // coordinator: the PR center need not tell it again.
        let store = store.clone();
        let id = pr.id.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || store.mark_merge_told(&id))
            .await
            .map_err(|e| StoreError::Invalid(e.to_string()))
            .and_then(|r| r)
        {
            tracing::warn!(pr = %pr.url, error = %e, "merge not marked told");
        }
    }
    match sync(store, forge, &pr.id, &pr.url).await {
        Ok(pr) => Ok(pr),
        // Merged, but the read-back failed: report the last known state.
        Err(_) => {
            let store = store.clone();
            let id = pr.id.clone();
            Ok(
                tokio::task::spawn_blocking(move || store.get_pull_request(&id))
                    .await
                    .map_err(|e| PrError::Store(StoreError::Invalid(e.to_string())))??,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reviewed(reviews: Vec<Review>) -> PullRequest {
        let mut pr: PullRequest = serde_json::from_value(serde_json::json!({
            "id": "pr_1", "project_id": "p", "task_id": "t", "url": "https://github.com/o/r/pull/7",
            "provider": "github", "repo": "o/r", "number": 7, "title": null, "body": null,
            "author": "quark-bot", "state": "open", "head_ref": "b", "base_ref": "main",
            "head_sha": "h2", "mergeable": "mergeable", "checks_state": "passing",
            "review_decision": "changes_requested", "additions": null, "deletions": null,
            "changed_files": null, "checks": [], "reviews": [], "evidence": null,
            "opened_at": null, "updated_at": null, "merged_at": null, "closed_at": null,
            "synced_at": null, "sync_error": null
        }))
        .unwrap();
        pr.reviews = reviews;
        pr
    }

    fn review(id: &str, author: &str, state: ReviewState, body: &str, commit: &str) -> Review {
        Review {
            id: id.into(),
            author: Some(author.into()),
            state,
            body: body.into(),
            submitted_at: None,
            commit: Some(commit.into()),
        }
    }

    #[test]
    fn a_changed_head_telling_is_one_line_without_backslashes() {
        let compare = crate::forge::Compare {
            commits: 1,
            files: vec![crate::forge::CompareFile {
                filename: "a.rs".into(),
                additions: 1,
                deletions: 1,
            }],
        };
        let reason = approved_head_changed_reason(
            "https://github.com/o/r/pull/7",
            "abc123",
            "def456",
            Some(&compare),
            true,
        );
        assert_eq!(
            reason,
            "https://github.com/o/r/pull/7 was marked ready at abc123 and a different change \
             was pushed as def456 (1 commit between abc123 and def456, from the common commit: \
             files changed in the new head since the common commit: a.rs +1 -1). The automatic \
             merge is held until the coordinator releases it with `release_merge` naming \
             def456, the pull request goes back to draft and is marked ready again, or a \
             person merges by hand."
        );
        assert!(!reason.contains("\\\\"), "{reason}");
        assert!(!reason.contains('\n'), "{reason}");
    }

    #[test]
    fn an_open_question_holds_the_merge() {
        let mut found = MergeHolds::default();
        found
            .blocking
            .push("an open question is waiting for an answer: form:frm_1".to_string());
        let (kind, wait) = hold_wait(&found);
        assert_eq!(kind, MergeWaitKind::UnansweredMessage);
        assert!(wait.contains("still open"), "{wait}");
    }

    #[test]
    fn an_unreadable_forge_state_ends_on_its_own_so_merge_retries() {
        // merge() reads the forge fresh and refuses on any read failure,
        // so a rate limit does not merge on stale state; the error is
        // retried, not refused for good.
        assert!(ends_on_its_own(&PrError::Forge(ForgeError::Command(
            "HTTP 403: API rate limit exceeded".into()
        ))));
    }

    #[test]
    fn a_cancelled_check_tells_the_worker_without_asking_for_a_push() {
        let mut pr = reviewed(vec![]);
        pr.checks_state = ChecksState::Cancelled;
        pr.checks = vec![quark_systems::Check {
            name: "CI / desktop-app".into(),
            status: quark_systems::CheckStatus::Cancelled,
            conclusion: Some("cancelled".into()),
            details_url: None,
            started_at: None,
            completed_at: None,
        }];
        let problems = worker_problems(&pr, &std::collections::HashSet::new(), false);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].1, "cancelled");
        assert!(
            problems[0].2.contains("cancelled on your pull request"),
            "{}",
            problems[0].2
        );
        assert!(
            problems[0].2.contains("says nothing about your change"),
            "{}",
            problems[0].2
        );
        assert!(
            problems[0].2.contains("CI / desktop-app was cancelled"),
            "{}",
            problems[0].2
        );
        assert!(
            problems[0].2.contains("make no new commit"),
            "{}",
            problems[0].2
        );
        assert!(
            problems[0].2.contains("cancelled again, leave it"),
            "{}",
            problems[0].2
        );
        assert!(automatic_message(&problems[0].2, &pr.url));
    }

    #[test]
    fn several_cancelled_checks_use_the_plural_and_give_the_rerun_form() {
        let mut pr = reviewed(vec![]);
        pr.checks_state = ChecksState::Cancelled;
        let check = |name: &str, url: Option<&str>| quark_systems::Check {
            name: name.into(),
            status: quark_systems::CheckStatus::Cancelled,
            conclusion: Some("cancelled".into()),
            details_url: url.map(str::to_string),
            started_at: None,
            completed_at: None,
        };
        pr.checks = vec![
            check(
                "CI / rust",
                Some("https://github.com/o/r/actions/runs/42/jobs/99"),
            ),
            check("CI / desktop-app", None),
        ];
        let problems = worker_problems(&pr, &std::collections::HashSet::new(), false);
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0]
                .2
                .contains("CI / rust and CI / desktop-app were cancelled"),
            "{}",
            problems[0].2
        );
        assert!(
            problems[0]
                .2
                .contains("gh run rerun <run-id> --job <databaseId>"),
            "{}",
            problems[0].2
        );
        assert!(automatic_message(&problems[0].2, &pr.url));
    }

    #[test]
    fn reviews_on_the_head_asking_for_something_reach_the_worker() {
        let pr = reviewed(vec![
            review(
                "r1",
                "matt",
                ReviewState::ChangesRequested,
                "Rename it.",
                "h2",
            ),
            // Answered by the push since.
            review(
                "r2",
                "matt",
                ReviewState::ChangesRequested,
                "Old ask.",
                "h1",
            ),
            review("r3", "matt", ReviewState::Approved, "", "h2"),
            review(
                "r4",
                "matt",
                ReviewState::Commented,
                "Why a loop here?",
                "h2",
            ),
            review("r5", "matt", ReviewState::Commented, "  ", "h2"),
            review("r6", "ci[bot]", ReviewState::Commented, "Summary...", "h2"),
            // The worker's own account.
            review("r7", "quark-bot", ReviewState::Commented, "Self note", "h2"),
        ]);
        let told: Vec<(String, &str)> =
            worker_problems(&pr, &std::collections::HashSet::new(), false)
                .into_iter()
                .map(|(on, kind, _)| (on, kind))
                .collect();
        assert_eq!(
            told,
            [("r1".to_string(), "review"), ("r4".to_string(), "review")]
        );
        let (_, _, message) = &worker_problems(&pr, &std::collections::HashSet::new(), false)[0];
        assert!(
            message.starts_with(
                "matt requested changes on your pull request https://github.com/o/r/pull/7:\n\nRename it."
            ),
            "{message}"
        );
        assert!(
            message.contains("gh api repos/o/r/pulls/7/comments"),
            "{message}"
        );
    }

    #[test]
    fn a_rebase_note_at_the_end_keeps_every_automatic_message_automatic() {
        const URL: &str = "https://github.com/o/r/pull/7";
        let note = "\n\nQuark rebased this branch from aaaa to bbbb and pushed the rebased head.";
        for text in [
            format!("Your pull request {URL} has merge conflicts with main. Fix them.{note}"),
            format!("Checks failed on your pull request {URL}. Read the failures.{note}"),
            format!("CI / desktop-app was cancelled on your pull request {URL} before it finished. A cancelled check says nothing about your change.{note}"),
            format!(
                "Your pull request {URL} targets main, whose own pull request has merged.{note}"
            ),
            format!("matt requested changes on your pull request {URL}:\n\nRename it.{note}"),
            format!("matt commented on your pull request {URL}:\n\nWhy a loop here?{note}"),
            format!("One of Quark's review loop failed on your pull request {URL}.{note}"),
            // Without the note they are automatic too, and a person's
            // message is not, even when it mentions the pull request.
            format!("Your pull request {URL} has merge conflicts with main. Fix them."),
            format!("Checks failed on your pull request {URL}. Read the failures."),
            "Please look again at the pull request.".to_string(),
        ] {
            assert_eq!(
                automatic_message(&text, URL),
                !text.starts_with("Please look"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_wait_doubles_per_try_up_to_the_longest() {
        let secs = |tries| retry_wait(RETRY_AFTER, tries).as_secs();
        assert_eq!(
            (1..=6).map(secs).collect::<Vec<_>>(),
            vec![60, 120, 240, 480, 900, 900]
        );
        assert_eq!(retry_wait(RETRY_AFTER, u32::MAX), RETRY_MAX);
        assert_eq!(retry_wait(Duration::ZERO, 9), Duration::ZERO);
    }

    #[test]
    fn only_a_refusal_that_ends_on_its_own_or_a_failed_read_is_tried_again() {
        let refused = |retry| {
            PrError::Engine(EngineError::MergeRefused {
                reason: "r".into(),
                retry,
                cause: quark_verify::RefusalCause::Refused,
            })
        };
        assert!(ends_on_its_own(&refused(true)));
        assert!(!ends_on_its_own(&refused(false)));
        // A forge or git command that failed on the way.
        assert!(ends_on_its_own(&PrError::Engine(EngineError::Command(
            "gh api repos/o/r/pulls/1: HTTP 502".into()
        ))));
        assert!(!ends_on_its_own(&PrError::Engine(EngineError::Invalid(
            "task t is failed".into()
        ))));
        assert!(!ends_on_its_own(&PrError::NoOwner("no task")));
        assert!(!ends_on_its_own(&PrError::OffDefault("off".into())));
    }

    #[test]
    fn attempt_waits_name_each_kind() {
        use quark_verify::RefusalCause;
        let refused = |cause: RefusalCause| {
            PrError::Engine(EngineError::MergeRefused {
                reason: "r".into(),
                retry: !matches!(
                    cause,
                    RefusalCause::Refused
                        | RefusalCause::MainFailing
                        | RefusalCause::RebasedGatesFailed(_)
                ),
                cause,
            })
        };
        assert_eq!(
            attempt_wait(&refused(RefusalCause::RebasedWaiting("def".into()))),
            Some((
                MergeWaitKind::BroughtUpToDate,
                "Quark brought this up to date and is checking the updated version. It merges once those checks pass."
                    .to_string(),
                Some("def".into())
            ))
        );
        assert_eq!(
            attempt_wait(&refused(RefusalCause::MainFailing)).unwrap().0,
            MergeWaitKind::MainFailing
        );
        assert_eq!(
            attempt_wait(&PrError::Forge(ForgeError::Command("gh: HTTP 502".into())))
                .unwrap()
                .0,
            MergeWaitKind::GithubUnavailable
        );
        assert_eq!(
            attempt_wait(&refused(RefusalCause::Refused)).unwrap().0,
            MergeWaitKind::Refused
        );
        assert_eq!(
            attempt_wait(&refused(RefusalCause::RebasedGatesFailed(vec![
                "test".into()
            ])))
            .unwrap()
            .0,
            MergeWaitKind::Refused
        );
        // Checks still running and a cancelled check show as themselves.
        assert_eq!(attempt_wait(&refused(RefusalCause::ChecksRunning)), None);
        assert_eq!(attempt_wait(&refused(RefusalCause::CheckCancelled)), None);
        // The frequent refusals name their cause in plain words.
        for (cause, want) in [
            (RefusalCause::Conflict, "does not merge cleanly"),
            (
                RefusalCause::ChecksFailed(vec!["CI / rust".into(), "CI / desktop-app".into()]),
                "The checks CI / rust, CI / desktop-app failed",
            ),
            (
                RefusalCause::MethodNotAllowed,
                "does not allow the merge method",
            ),
            (
                RefusalCause::GatesFailed(vec!["test".into()]),
                "The checks Quark ran did not pass: test",
            ),
        ] {
            let (_, text, _) = attempt_wait(&refused(cause)).unwrap();
            assert!(text.contains(want), "{text}");
        }
        // More than three names are capped, with how many more.
        let (_, text, _) = attempt_wait(&refused(RefusalCause::ChecksFailed(vec![
            "a".into(),
            "b".into(),
            "c".into(),
            "d".into(),
            "e".into(),
        ])))
        .unwrap();
        assert!(text.contains("a, b, c, and 2 more"), "{text}");
        // The base branch moved is not GitHub not answering.
        assert!(attempt_wait(&refused(RefusalCause::MainMoved))
            .unwrap()
            .1
            .contains("The base branch changed while Quark was checking"));
        // A command failure is not GitHub either.
        assert_eq!(
            attempt_wait(&PrError::Engine(EngineError::Command("gh: boom".into())))
                .unwrap()
                .0,
            MergeWaitKind::MergeError
        );
        // A refusal with no typed cause shows its reason, without commit ids.
        let (_, text, _) = attempt_wait(&PrError::OffDefault(
            "abc12345 targets dev, not main: merged now it would not reach main".into(),
        ))
        .unwrap();
        assert!(text.contains("Targets dev"), "{text}");
        assert!(!text.contains("abc12345"), "{text}");
    }

    #[test]
    fn hold_waits_name_the_first_reason() {
        let found = MergeHolds {
            blocking: vec!["a message the worker has not answered: look again".into()],
            ..Default::default()
        };
        assert_eq!(hold_wait(&found).0, MergeWaitKind::UnansweredMessage);
        let found = MergeHolds {
            blocking: vec!["a local commit not on the pull request's head: abc".into()],
            ..Default::default()
        };
        assert_eq!(hold_wait(&found).0, MergeWaitKind::UnpushedCommits);
        let found = MergeHolds {
            host_unasked: true,
            ..Default::default()
        };
        assert_eq!(hold_wait(&found).0, MergeWaitKind::HostUnasked);
        let found = MergeHolds {
            unknown: true,
            blocking: vec![
                "whether the worker has unanswered messages or unpushed commits could not be told"
                    .into(),
            ],
            ..Default::default()
        };
        assert_eq!(hold_wait(&found).0, MergeWaitKind::CheckUnknown);
    }

    #[test]
    fn only_last_try_kinds_are_kept_through_a_hold() {
        for kind in [
            MergeWaitKind::Refused,
            MergeWaitKind::MainFailing,
            MergeWaitKind::GithubUnavailable,
            MergeWaitKind::BroughtUpToDate,
            MergeWaitKind::MergeError,
        ] {
            assert!(is_last_try(kind), "{kind:?}");
        }
        for kind in [
            MergeWaitKind::UnansweredMessage,
            MergeWaitKind::UnpushedCommits,
            MergeWaitKind::CheckUnknown,
            MergeWaitKind::HostUnasked,
            MergeWaitKind::RateLimited,
            MergeWaitKind::Cooldown,
            MergeWaitKind::ReviewUnanswered,
        ] {
            assert!(!is_last_try(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_verify_check_read_rate_limited_is_retried() {
        // quark-verify's forge reports a rate limit only as text, as a
        // command failure; standing approval still tries again.
        assert!(ends_on_its_own(&PrError::Engine(EngineError::Command(
            "gh api repos/o/r/commits/abc/check-runs: gh: HTTP 403: API rate limit exceeded for user ID 1".into()
        ))));
    }
}
