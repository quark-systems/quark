//! Reading a commit's checks: is the default branch green, and which checks
//! has a pull request's head passed.
//!
//! The rules match firstmate's `fm_main_health_read` (bin/fm-main-health-lib.sh)
//! so shadow mode compares like with like:
//!
//! - Only the newest run of each check name counts, so a green re-run
//!   supersedes a failure, and a run a newer push or a newer run of the
//!   same check overtook (its conclusion is `cancelled`) counts for
//!   nothing: the newest run decides, however it ended.
//! - A completed run concluding `failure`, `timed_out`, `startup_failure` or
//!   `action_required`, or a status in `failure` or `error`, makes the commit
//!   red. `cancelled` is its own state, not red and not green: the check
//!   stopped before it finished, so it says nothing about the commit.
//!   `neutral` and `skipped` are not evidence that anything is broken,
//!   but a skipped check is not a pass either: it never counts as
//!   fixing a check that fails on main (see [`green_checks`]).
//! - Dependabot's own jobs don't count: a failed update is not a broken
//!   main, and no pull request could turn it green.
//! - Quark's own `quark/review` and `quark/verify` statuses don't count.
//! - Otherwise anything still running makes it pending, a cancelled check
//!   with nothing still running makes it `cancelled`, any checks at all
//!   make it green, and a commit with no checks is `none`, which counts as
//!   green.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// One check run as GitHub's `commits/{sha}/check-runs` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub name: Option<String>,
    /// `queued`, `in_progress`, `completed`, ...
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub conclusion: Option<String>,
    /// The GitHub App that created the run.
    #[serde(default)]
    pub app: Option<CheckApp>,
}

/// A check run's `app`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckApp {
    #[serde(default)]
    pub slug: Option<String>,
}

impl CheckRun {
    /// A Dependabot job (its version updates run as `Dependabot` or
    /// `Dependabot (<n>)` on the default branch's tip). Its failure means an
    /// update couldn't be opened, not that main is broken, and no pull
    /// request can ever turn it green.
    pub fn is_dependabot(&self) -> bool {
        self.app.as_ref().and_then(|a| a.slug.as_deref()) == Some("dependabot")
            || self
                .name
                .as_deref()
                .is_some_and(|n| n == "Dependabot" || n.starts_with("Dependabot ("))
    }

    pub fn new(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> Self {
        Self {
            id,
            name: Some(name.into()),
            status: Some(status.into()),
            conclusion: conclusion.map(str::to_string),
            app: None,
        }
    }
}

/// One commit status as GitHub's combined `commits/{sha}/status` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    #[serde(default)]
    pub context: Option<String>,
    /// `success`, `pending`, `failure` or `error`.
    #[serde(default)]
    pub state: Option<String>,
}

impl CommitStatus {
    pub fn new(context: &str, state: &str) -> Self {
        Self {
            context: Some(context.into()),
            state: Some(state.into()),
        }
    }
}

/// A commit's overall check state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Green,
    Red,
    Pending,
    /// The newest run of at least one check was cancelled before it
    /// finished, and nothing is failing or still running. Says nothing
    /// about the commit: not red, not green, and it does not merge.
    Cancelled,
    /// No checks at all; counts as green.
    None,
}

impl HealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthState::Green => "green",
            HealthState::Red => "red",
            HealthState::Pending => "pending",
            HealthState::Cancelled => "cancelled",
            HealthState::None => "none",
        }
    }

    /// Parse firstmate's spelling; `None` for anything else, including the
    /// empty string firstmate records for an unreadable tip.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "green" => Some(HealthState::Green),
            "red" => Some(HealthState::Red),
            "pending" => Some(HealthState::Pending),
            "cancelled" => Some(HealthState::Cancelled),
            "none" => Some(HealthState::None),
            _ => None,
        }
    }

    /// Green or no checks: nothing reports the commit broken.
    pub fn is_clear(self) -> bool {
        matches!(self, HealthState::Green | HealthState::None)
    }
}

/// One read of a branch tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthRead {
    pub tip: String,
    pub state: HealthState,
    /// The failing checks, sorted and unique; empty unless `state` is red.
    pub red: Vec<String>,
    /// The cancelled checks, sorted and unique; empty unless `state` is
    /// cancelled.
    #[serde(default)]
    pub cancelled: Vec<String>,
}

/// The status Quark's review loop sets on a pull request's head for its review.
pub const REVIEW_STATUS: &str = "quark/review";
/// The status it sets for its verification.
pub const VERIFY_STATUS: &str = "quark/verify";

/// Whether a check is one of Quark's own statuses. They are Quark's verdict
/// on the commit, not one of the repository's checks: the loop that set them
/// tells the worker and holds the merge itself.
pub fn is_own_status(name: &str) -> bool {
    matches!(name, REVIEW_STATUS | VERIFY_STATUS)
}

/// What one check's newest run or status says, read the same way
/// everywhere a check conclusion is judged: [`classify`],
/// [`green_checks`], [`ran_checks`] and the daemon's rollup of a pull
/// request's checks all go through this, so a conclusion cannot mean
/// "failed" in one place and "fine" in another.
///
/// A run a newer push or a newer run of the same check overtook arrives
/// here only if it is the newest run of its name; older runs are dropped
/// before classification (see [`newest_runs`]), so an overtaken run
/// never reaches this at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Not finished yet (`queued`, `in_progress`, a `pending` status).
    Running,
    /// Finished as `success`.
    Passed,
    /// Finished as `neutral`: ran, and deliberately neither passed
    /// nor failed.
    Neutral,
    /// Finished as `skipped`: did not run. Not a pass, and never proof
    /// that a check failing on main is fixed.
    Skipped,
    /// Finished as `cancelled`: stopped before it finished, for any
    /// reason. Says nothing about the change.
    Cancelled,
    /// Finished as `failure`, `timed_out`, `startup_failure` or
    /// `action_required`, or a status in `failure` or `error`.
    Failed,
    /// Finished with a conclusion this does not know: not a pass, not
    /// a failure.
    Other,
}

impl CheckOutcome {
    /// A pass that proves a check works: `success` or `neutral`.
    /// Skipped is not one.
    pub fn is_fixing_pass(self) -> bool {
        matches!(self, CheckOutcome::Passed | CheckOutcome::Neutral)
    }

    /// Finished, and not failed or cancelled: the check is done with
    /// this commit, whatever it concluded.
    pub fn is_finished(self) -> bool {
        !matches!(self, CheckOutcome::Running)
    }

    /// Done with this commit for the RedOffPulls question: it passed,
    /// was neutral, or was skipped. A skipped check did not run here
    /// (CI skips a job for changes that cannot affect it), so its own
    /// checks are settled even though it proves nothing about a check
    /// failing on main; cancelled, running and failed are not settled.
    pub fn is_settled(self) -> bool {
        matches!(
            self,
            CheckOutcome::Passed | CheckOutcome::Neutral | CheckOutcome::Skipped
        )
    }
}

/// Classify a check run by its forge `status` (`completed`, `in_progress`,
/// `queued`, any case) and `conclusion` (`success`, `failure`, `skipped`,
/// `cancelled`, any case). An unfinished run is [`CheckOutcome::Running`]
/// whatever its conclusion field holds.
pub fn check_outcome(status: &str, conclusion: Option<&str>) -> CheckOutcome {
    if !status.eq_ignore_ascii_case("completed") {
        return CheckOutcome::Running;
    }
    match conclusion.map(str::to_ascii_lowercase).as_deref() {
        Some("success") => CheckOutcome::Passed,
        Some("neutral") => CheckOutcome::Neutral,
        Some("skipped") => CheckOutcome::Skipped,
        // Stale: GitHub sets it on a check that never finished.
        Some("cancelled") | Some("canceled") | Some("stale") => CheckOutcome::Cancelled,
        Some("failure") | Some("timed_out") | Some("startup_failure") | Some("action_required") => {
            CheckOutcome::Failed
        }
        _ => CheckOutcome::Other,
    }
}

/// Classify a commit status by its `state` (`success`, `failure`,
/// `error`, `pending`).
pub fn status_outcome(state: &str) -> CheckOutcome {
    match state.to_ascii_lowercase().as_str() {
        "success" => CheckOutcome::Passed,
        "failure" | "error" => CheckOutcome::Failed,
        "pending" => CheckOutcome::Running,
        "neutral" => CheckOutcome::Neutral,
        "skipped" => CheckOutcome::Skipped,
        // Stale: the check never finished.
        "cancelled" | "canceled" | "stale" => CheckOutcome::Cancelled,
        _ => CheckOutcome::Other,
    }
}

/// The newest run of each check name.
pub fn newest_runs(runs: &[CheckRun]) -> Vec<&CheckRun> {
    let mut by_name: BTreeMap<&str, &CheckRun> = BTreeMap::new();
    for run in runs {
        let key = run.name.as_deref().unwrap_or("");
        match by_name.get(key) {
            Some(seen) if seen.id >= run.id => {}
            _ => {
                by_name.insert(key, run);
            }
        }
    }
    by_name.into_values().collect()
}

/// What every newest run and status of one cleaned name says on a
/// commit, together: [`classify`] and [`outcome_for_name`] both read
/// this, so a name cannot mean one thing to the tip read and another
/// to a history walk.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct NameState {
    failed: bool,
    pending: bool,
    cancelled: bool,
    passed: bool,
}

fn add_name_state(states: &mut BTreeMap<String, NameState>, name: String, outcome: CheckOutcome) {
    let state = states.entry(name).or_default();
    match outcome {
        CheckOutcome::Failed => state.failed = true,
        CheckOutcome::Running => state.pending = true,
        CheckOutcome::Cancelled => state.cancelled = true,
        CheckOutcome::Passed => state.passed = true,
        _ => {}
    }
}

fn name_states(runs: &[CheckRun], statuses: &[CommitStatus]) -> BTreeMap<String, NameState> {
    let mut states: BTreeMap<String, NameState> = BTreeMap::new();
    for run in newest_runs(runs) {
        if run.is_dependabot() {
            continue;
        }
        add_name_state(
            &mut states,
            clean(run.name.as_deref().unwrap_or("(unnamed check)")),
            check_outcome(
                run.status.as_deref().unwrap_or(""),
                run.conclusion.as_deref(),
            ),
        );
    }
    for status in statuses {
        if status.context.as_deref().is_some_and(is_own_status) {
            continue;
        }
        add_name_state(
            &mut states,
            clean(status.context.as_deref().unwrap_or("(unnamed status)")),
            status_outcome(status.state.as_deref().unwrap_or("")),
        );
    }
    states
}

/// The one judgment of `check` on one commit: every newest run and
/// every status whose cleaned name is `check` counts together.
/// Any failure makes it [`CheckOutcome::Failed`]; else a running or
/// pending entry, or a cancelled one, says nothing yet; else a pass
/// makes it [`CheckOutcome::Passed`]; else `None`.
pub fn outcome_for_name(
    runs: &[CheckRun],
    statuses: &[CommitStatus],
    check: &str,
) -> Option<CheckOutcome> {
    let states = name_states(runs, statuses);
    let state = states.get(check)?;
    if state.failed {
        Some(CheckOutcome::Failed)
    } else if state.pending {
        Some(CheckOutcome::Running)
    } else if state.cancelled {
        Some(CheckOutcome::Cancelled)
    } else if state.passed {
        Some(CheckOutcome::Passed)
    } else {
        None
    }
}

/// Classify the checks on `tip`.
pub fn classify(tip: &str, runs: &[CheckRun], statuses: &[CommitStatus]) -> HealthRead {
    let states = name_states(runs, statuses);
    let mut red = BTreeSet::new();
    let mut cancelled = BTreeSet::new();
    let mut pending = false;
    let any = !states.is_empty();
    for (name, state) in &states {
        if state.failed {
            red.insert(name.clone());
        }
        if state.cancelled {
            cancelled.insert(name.clone());
        }
        if state.pending {
            pending = true;
        }
    }
    let state = if !red.is_empty() {
        HealthState::Red
    } else if pending {
        HealthState::Pending
    } else if !cancelled.is_empty() {
        HealthState::Cancelled
    } else if any {
        HealthState::Green
    } else {
        HealthState::None
    };
    HealthRead {
        tip: tip.to_string(),
        state,
        red: red.into_iter().collect(),
        cancelled: cancelled.into_iter().collect(),
    }
}

/// The check names a commit actually passed: the newest run of each name
/// completed as success or neutral, and every successful status. A
/// skipped check is not in here: it did not run, so it proves nothing
/// about the check. A pull request turns a red main green only when this
/// covers every check failing on main.
pub fn green_checks(runs: &[CheckRun], statuses: &[CommitStatus]) -> BTreeSet<String> {
    let mut green = BTreeSet::new();
    for run in newest_runs(runs) {
        if check_outcome(
            run.status.as_deref().unwrap_or(""),
            run.conclusion.as_deref(),
        )
        .is_fixing_pass()
        {
            if let Some(name) = &run.name {
                green.insert(name.clone());
            }
        }
    }
    for status in statuses {
        if status_outcome(status.state.as_deref().unwrap_or("")).is_fixing_pass() {
            if let Some(context) = &status.context {
                green.insert(context.clone());
            }
        }
    }
    green
}

/// The check names whose newest run on a commit was skipped, so the
/// caller can say a failing check was skipped here rather than failed.
pub fn skipped_checks(runs: &[CheckRun], statuses: &[CommitStatus]) -> BTreeSet<String> {
    let mut skipped = BTreeSet::new();
    for run in newest_runs(runs) {
        if check_outcome(
            run.status.as_deref().unwrap_or(""),
            run.conclusion.as_deref(),
        ) == CheckOutcome::Skipped
        {
            if let Some(name) = &run.name {
                skipped.insert(name.clone());
            }
        }
    }
    for status in statuses {
        if status_outcome(status.state.as_deref().unwrap_or("")) == CheckOutcome::Skipped {
            if let Some(context) = &status.context {
                skipped.insert(context.clone());
            }
        }
    }
    skipped
}

/// Every check name with a run on a commit, and whether the commit has checks
/// and all of them are settled (newest run of each name; statuses too): a
/// check that passed, was neutral or was skipped. A cancelled or
/// still-running check is not settled, and neither is a failed one.
pub fn ran_checks(runs: &[CheckRun], statuses: &[CommitStatus]) -> (BTreeSet<String>, bool) {
    let mut ran = BTreeSet::new();
    let mut settled = true;
    for run in newest_runs(runs) {
        if let Some(name) = &run.name {
            ran.insert(name.clone());
        }
        if !check_outcome(
            run.status.as_deref().unwrap_or(""),
            run.conclusion.as_deref(),
        )
        .is_settled()
        {
            settled = false;
        }
    }
    for status in statuses {
        if status.context.as_deref().is_some_and(is_own_status) {
            continue;
        }
        if let Some(context) = &status.context {
            ran.insert(context.clone());
        }
        if !status_outcome(status.state.as_deref().unwrap_or("")).is_settled() {
            settled = false;
        }
    }
    let settled = settled && !ran.is_empty();
    (ran, settled)
}

fn clean(name: &str) -> String {
    name.replace(['\n', '\r'], " ")
}

/// A check name as [`classify`] records it, so a recorded name and a
/// raw run name compare equal.
pub fn clean_name(name: &str) -> String {
    clean(name)
}

/// Whether a commit's checks may be remembered for history walks: the
/// list is not empty, every newest run has finished, and none failed
/// or was cancelled. A failed or cancelled run can be re-run on the
/// same commit, and an empty list usually means no checks existed yet,
/// so those commits are read again every time.
pub fn checks_are_cacheable(runs: &[CheckRun], statuses: &[CommitStatus]) -> bool {
    if runs.is_empty() && statuses.is_empty() {
        return false;
    }
    let run_ok = newest_runs(runs).iter().all(|run| {
        let outcome = check_outcome(
            run.status.as_deref().unwrap_or(""),
            run.conclusion.as_deref(),
        );
        outcome.is_finished() && !matches!(outcome, CheckOutcome::Failed | CheckOutcome::Cancelled)
    });
    run_ok
        && statuses.iter().all(|s| {
            let outcome = status_outcome(s.state.as_deref().unwrap_or(""));
            outcome.is_finished()
                && !matches!(outcome, CheckOutcome::Failed | CheckOutcome::Cancelled)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
        CheckRun::new(id, name, status, conclusion)
    }

    #[test]
    fn dependabot_jobs_never_make_main_red() {
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "Dependabot", "completed", Some("failure")),
                run(3, "Dependabot (409)", "completed", Some("failure")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Green);
        let mut by_app = run(4, "update npm", "completed", Some("failure"));
        by_app.app = Some(CheckApp {
            slug: Some("dependabot".into()),
        });
        assert_eq!(classify("t", &[by_app], &[]).state, HealthState::None);
        // A user's check that merely mentions it still counts.
        let r = classify(
            "t",
            &[run(
                1,
                "Dependabot auto-merge",
                "completed",
                Some("failure"),
            )],
            &[],
        );
        assert_eq!(r.state, HealthState::Red);
    }

    #[test]
    fn quarks_own_statuses_do_not_count() {
        let own = CommitStatus::new(REVIEW_STATUS, "failure");
        assert_eq!(classify("t", &[], &[own]).state, HealthState::None);
    }

    #[test]
    fn ran_checks_and_settled() {
        assert_eq!(ran_checks(&[], &[]), (BTreeSet::new(), false));
        let (ran, settled) = ran_checks(
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "lint", "completed", Some("skipped")),
            ],
            &[CommitStatus::new("ext", "success")],
        );
        assert_eq!(ran.len(), 3);
        // A skipped check counts as settled: CI skipped it for this
        // change, so it is done with this head.
        assert!(settled);
        let (_, settled) = ran_checks(&[run(1, "ci", "in_progress", None)], &[]);
        assert!(!settled);
        let (_, settled) = ran_checks(&[run(1, "ci", "completed", Some("failure"))], &[]);
        assert!(!settled);
        let (_, settled) = ran_checks(&[run(1, "ci", "completed", Some("cancelled"))], &[]);
        assert!(!settled);
        let (_, settled) = ran_checks(&[run(1, "ci", "completed", Some("success"))], &[]);
        assert!(settled);
    }

    #[test]
    fn classifies_like_firstmate() {
        assert_eq!(classify("t", &[], &[]).state, HealthState::None);
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "lint", "completed", Some("skipped")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Green);
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "lint", "in_progress", None),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Pending);
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("failure")),
                run(2, "lint", "completed", Some("timed_out")),
                run(3, "deploy", "completed", Some("cancelled")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Red);
        assert_eq!(r.red, vec!["ci", "lint"]);
        // A cancelled check alone is its own state, not red and not green.
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "deploy", "completed", Some("cancelled")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Cancelled);
        assert_eq!(r.cancelled, vec!["deploy"]);
        // A newer run of the same check decides: a cancelled run overtaken
        // by a newer success (or failure) counts for nothing.
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("cancelled")),
                run(2, "ci", "completed", Some("success")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Green);
        let r = classify(
            "t",
            &[
                run(2, "ci", "completed", Some("success")),
                run(1, "ci", "completed", Some("cancelled")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Green);
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("success")),
                run(2, "ci", "completed", Some("cancelled")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Cancelled);
        // Pending outranks cancelled: something is still deciding.
        let r = classify(
            "t",
            &[
                run(1, "ci", "in_progress", None),
                run(2, "deploy", "completed", Some("cancelled")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Pending);
        // The newest run of a name decides it.
        let r = classify(
            "t",
            &[
                run(1, "ci", "completed", Some("failure")),
                run(2, "ci", "completed", Some("success")),
            ],
            &[],
        );
        assert_eq!(r.state, HealthState::Green);
        let r = classify("t", &[], &[CommitStatus::new("ext/ci", "error")]);
        assert_eq!(r.state, HealthState::Red);
        assert_eq!(r.red, vec!["ext/ci"]);
        let r = classify("t", &[], &[CommitStatus::new("ext/ci", "pending")]);
        assert_eq!(r.state, HealthState::Pending);
    }

    #[test]
    fn stale_is_cancelled_not_a_pass() {
        assert_eq!(
            check_outcome("completed", Some("stale")),
            CheckOutcome::Cancelled
        );
        assert_eq!(status_outcome("stale"), CheckOutcome::Cancelled);
        assert_eq!(
            classify("t", &[run(1, "ci", "completed", Some("stale"))], &[]).state,
            HealthState::Cancelled
        );
        assert!(green_checks(&[run(1, "ci", "completed", Some("stale"))], &[]).is_empty());
    }

    #[test]
    fn skipped_is_not_a_fixing_pass() {
        let g = green_checks(
            &[
                run(1, "ci", "completed", Some("skipped")),
                run(2, "lint", "completed", Some("neutral")),
                run(3, "build", "completed", Some("success")),
            ],
            &[CommitStatus::new("ext", "success")],
        );
        assert_eq!(
            g.into_iter().collect::<Vec<_>>(),
            vec!["build".to_string(), "ext".to_string(), "lint".to_string()]
        );
        assert_eq!(
            skipped_checks(&[run(1, "ci", "completed", Some("skipped"))], &[]),
            ["ci".to_string()].into_iter().collect()
        );
        assert_eq!(
            skipped_checks(&[run(1, "ci", "completed", Some("success"))], &[]),
            BTreeSet::new()
        );
    }

    #[test]
    fn green_checks_take_the_newest_run() {
        let g = green_checks(
            &[
                run(1, "build", "completed", Some("success")),
                run(2, "build", "completed", Some("failure")),
                run(3, "ci", "completed", Some("neutral")),
                run(4, "e2e", "in_progress", None),
            ],
            &[
                CommitStatus::new("ext", "success"),
                CommitStatus::new("other", "failure"),
            ],
        );
        assert_eq!(
            g.into_iter().collect::<Vec<_>>(),
            vec!["ci".to_string(), "ext".to_string()]
        );
    }

    #[test]
    fn one_name_judgment_agrees_with_classify_when_red() {
        // Every run conclusion against every status state for one name:
        // when classify calls the commit red for that name, the
        // one-name judgment must say Failed, and never Passed.
        let run_states = [
            ("completed", Some("success")),
            ("completed", Some("failure")),
            ("completed", Some("skipped")),
            ("completed", Some("neutral")),
            ("completed", Some("cancelled")),
            ("in_progress", None),
            ("queued", None),
        ];
        let status_states = [
            "success",
            "failure",
            "pending",
            "neutral",
            "skipped",
            "cancelled",
        ];
        for (status, conclusion) in run_states {
            for state in status_states {
                let runs = vec![run(1, "x", status, conclusion)];
                let statuses = vec![CommitStatus::new("x", state)];
                let r = classify("t", &runs, &statuses);
                let outcome = outcome_for_name(&runs, &statuses, "x");
                if r.red.contains(&"x".to_string()) {
                    assert_eq!(
                        outcome,
                        Some(CheckOutcome::Failed),
                        "run {status}/{conclusion:?} status {state}: {r:?}"
                    );
                    assert_ne!(
                        outcome,
                        Some(CheckOutcome::Passed),
                        "run {status}/{conclusion:?} status {state} while red: {r:?}"
                    );
                }
            }
        }
        // A pass in one source and a failure in the other is Failed.
        assert_eq!(
            outcome_for_name(
                &[run(1, "x", "completed", Some("success"))],
                &[CommitStatus::new("x", "failure")],
                "x"
            ),
            Some(CheckOutcome::Failed)
        );
        assert_eq!(
            outcome_for_name(
                &[run(1, "x", "completed", Some("failure"))],
                &[CommitStatus::new("x", "success")],
                "x"
            ),
            Some(CheckOutcome::Failed)
        );
        // Pending outranks a pass: says nothing yet.
        assert_eq!(
            outcome_for_name(
                &[run(1, "x", "completed", Some("success"))],
                &[CommitStatus::new("x", "pending")],
                "x"
            ),
            Some(CheckOutcome::Running)
        );
    }
}
