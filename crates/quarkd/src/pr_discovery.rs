//! Finds a worker's pull requests on the forge, whatever the worker says.
//!
//! Workers name their pull requests in status lines and tools
//! (`quark_worker::file`), but one that never does (it forgot, wrote the
//! number somewhere Quark does not read, or was replaced before `done`)
//! left its pull request untracked: the PR center never saw it, and the
//! task never went to review. Tempo lost several that way.
//!
//! Every [`INTERVAL`], for each task whose worker is at work or in review
//! on this machine, the sweep lists the branches its worktree had checked
//! out since the task took it (the worktree's own `HEAD` reflog, plus the
//! branch it was cut on), asks the forge for pull requests whose head is
//! one of them, and records any the task does not have yet
//! ([`Supervisor::record_pull_request`]). The default branch is never
//! asked about. A branch is asked about at most once in [`RECHECK`].
//!
//! The sweep is the fallback. A number in a message (`done: PR 100`) is
//! looked up as it is reported, by [`PrLookup`].
//!
//! `QUARK_PR_DISCOVERY_SECS` changes the interval; 0 turns it off.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use quark_core::{CoreError, ProjectId, Result, TaskId};
use quark_supervisor::{Claimed, PullRequestLookup, Supervisor, TaskWork};
use quark_systems::TaskState;
use tokio::process::Command;

use crate::forge::{Forge, ForgeError};

/// How often the sweep runs.
pub const INTERVAL: Duration = Duration::from_secs(2 * 60);
/// Most one forge read per task and branch in this long.
pub const RECHECK: Duration = Duration::from_secs(10 * 60);
/// Most branches asked about per task and sweep.
const MAX_BRANCHES: usize = 8;

/// [`INTERVAL`], or `QUARK_PR_DISCOVERY_SECS` when set; `None` (off) when
/// that is 0.
pub fn interval_from_env() -> Option<Duration> {
    let secs = std::env::var("QUARK_PR_DISCOVERY_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    match secs {
        Some(0) => None,
        Some(s) => Some(Duration::from_secs(s)),
        None => Some(INTERVAL),
    }
}

type Key = (ProjectId, TaskId, String);

pub struct PrDiscovery {
    supervisor: Arc<Supervisor>,
    forge: Arc<dyn Forge>,
    asked: Mutex<HashMap<Key, Instant>>,
    recheck: Duration,
}

impl PrDiscovery {
    pub fn new(supervisor: Arc<Supervisor>, forge: Arc<dyn Forge>) -> Self {
        Self {
            supervisor,
            forge,
            asked: Mutex::new(HashMap::new()),
            recheck: RECHECK,
        }
    }

    /// As [`PrDiscovery::new`], asking about a branch again after `recheck`.
    pub fn with_recheck(mut self, recheck: Duration) -> Self {
        self.recheck = recheck;
        self
    }

    pub async fn run(self, every: Duration) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let found = self.sweep().await;
            if found > 0 {
                tracing::info!(found, "found worker pull requests on the forge");
            }
        }
    }

    /// One pass; the number of pull requests recorded.
    pub async fn sweep(&self) -> usize {
        let mut found = 0;
        let states = |p: &ProjectId, t: &TaskId| self.supervisor.task(p, t);
        let workers = self.supervisor.fleet().all();
        let live: std::collections::HashSet<(ProjectId, TaskId)> = workers
            .iter()
            .map(|w| (w.project.clone(), w.task.clone()))
            .collect();
        self.asked
            .lock()
            .unwrap()
            .retain(|(p, t, _), _| live.contains(&(p.clone(), t.clone())));
        for w in workers {
            // A worker host's worktree is not on this machine.
            // A review task's branch starts at the pull request it reads.
            if w.assignment.host.is_some() || w.is_released() || w.task.is_review() {
                continue;
            }
            let Some(wt) = w.worktree.as_ref() else {
                continue;
            };
            let Some((record, _)) = states(&w.project, &w.task) else {
                continue;
            };
            if !matches!(
                record.state,
                TaskState::Running
                    | TaskState::NeedsDecision
                    | TaskState::Blocked
                    | TaskState::Paused
                    | TaskState::InReview
            ) {
                continue;
            }
            let Some(repo) = origin_web_url(&wt.repo).await else {
                continue;
            };
            let branches = task_branches(&wt.branch, Some(&wt.path), w.worktree_at).await;
            for branch in branches {
                let key = (w.project.clone(), w.task.clone(), branch.clone());
                {
                    let mut asked = self.asked.lock().unwrap();
                    if asked
                        .get(&key)
                        .is_some_and(|at| at.elapsed() < self.recheck)
                    {
                        continue;
                    }
                    asked.insert(key, Instant::now());
                }
                let urls = match self.forge.pull_requests_for_branch(&repo, &branch).await {
                    Ok(u) => u,
                    Err(e) => {
                        tracing::debug!(task = %w.task, %branch, error = %e, "branch pull requests not read");
                        continue;
                    }
                };
                for url in urls {
                    if record.pull_requests.contains(&url) {
                        continue;
                    }
                    match self
                        .supervisor
                        .record_pull_request(&w.project, &w.task, &url)
                        .await
                    {
                        Ok(true) => {
                            tracing::info!(task = %w.task, %branch, pr = %url, "found the task's pull request by its branch");
                            found += 1;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(task = %w.task, pr = %url, error = %e, "pull request found by branch not recorded")
                        }
                    }
                }
            }
        }
        found
    }
}

/// Confirms pull requests workers give by number, as they report them
/// (`quark_supervisor::pull_requests`), rather than at the next sweep.
pub struct PrLookup {
    forge: Arc<dyn Forge>,
}

impl PrLookup {
    pub fn new(forge: Arc<dyn Forge>) -> Self {
        Self { forge }
    }
}

#[async_trait]
impl PullRequestLookup for PrLookup {
    async fn claimed(&self, work: &TaskWork, url: &str) -> Result<Claimed> {
        let head = match self.forge.pull_request_head(url).await {
            Ok(h) => h,
            Err(ForgeError::NotFound(_)) => return Ok(Claimed::Missing),
            Err(e) => return Err(CoreError::Backend(e.to_string())),
        };
        let worktree = work.worktree.as_deref();
        let branches = task_branches(&work.branch, worktree, work.since).await;
        if head.branch.is_some_and(|b| branches.contains(&b)) {
            return Ok(Claimed::Own);
        }
        // Pushed under another name than the local branch's.
        if let (Some(sha), Some(wt)) = (head.sha, worktree) {
            if commits_since(wt, work.since).await.contains(&sha) {
                return Ok(Claimed::Own);
            }
        }
        Ok(Claimed::Other)
    }

    async fn by_branch(&self, work: &TaskWork) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for b in task_branches(&work.branch, work.worktree.as_deref(), work.since).await {
            let urls = self
                .forge
                .pull_requests_for_branch(&work.repo, &b)
                .await
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            for u in urls {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
        Ok(out)
    }
}

/// The branches a task's pull requests may come from: the one its worktree
/// was cut on, then those it had checked out since. Never the default one.
async fn task_branches(
    cut_on: &str,
    worktree: Option<&Path>,
    since: Option<SystemTime>,
) -> Vec<String> {
    let mut branches = vec![cut_on.to_string()];
    let mut default = None;
    if let Some(wt) = worktree {
        default = default_branch(wt).await;
        for b in branches_since(wt, since).await {
            if !branches.contains(&b) {
                branches.push(b);
            }
        }
    }
    branches.retain(|b| Some(b) != default.as_ref() && !is_default_name(b));
    branches.truncate(MAX_BRANCHES);
    branches
}

fn is_default_name(b: &str) -> bool {
    matches!(b, "main" | "master" | "HEAD")
}

async fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The web URL of `repo`'s `origin`, such as `https://github.com/o/r`.
async fn origin_web_url(repo: &Path) -> Option<String> {
    quark_worker::repo_web_url(&git(repo, &["remote", "get-url", "origin"]).await?)
}

/// The remote's default branch, from `origin/HEAD`.
async fn default_branch(worktree: &Path) -> Option<String> {
    let r = git(
        worktree,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await?;
    Some(r.trim().strip_prefix("origin/")?.to_string())
}

/// The local branches the worktree had checked out since `since`, newest
/// first: its current branch and every `checkout: moving from A to B` in
/// its own `HEAD` reflog. Pool slots are reused, so older entries belong
/// to an earlier task.
async fn branches_since(worktree: &Path, since: Option<SystemTime>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(b) = git(worktree, &["branch", "--show-current"]).await {
        let b = b.trim();
        if !b.is_empty() {
            out.push(b.to_string());
        }
    }
    let Some(log) = reflog(worktree, "%gd%x09%gs").await else {
        return out;
    };
    for b in reflog_branches(&log, unix(since)) {
        if !out.contains(&b) {
            out.push(b);
        }
    }
    out
}

/// The commits made in the worktree since `since`: committed, amended,
/// picked or rebased there. One only checked out, such as the head of
/// someone else's pull request, is not among them.
async fn commits_since(worktree: &Path, since: Option<SystemTime>) -> Vec<String> {
    match reflog(worktree, "%gd%x09%gs%x09%H").await {
        Some(log) => reflog_commits(&log, unix(since)),
        None => Vec::new(),
    }
}

/// `since` in seconds, a minute earlier.
fn unix(since: Option<SystemTime>) -> Option<u64> {
    since
        .and_then(|s| s.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().saturating_sub(60))
}

/// The worktree's own `HEAD` reflog, newest first, dates in seconds.
async fn reflog(worktree: &Path, format: &str) -> Option<String> {
    let format = format!("--format={format}");
    let args = ["reflog", "show", "--date=unix", &format, "HEAD", "--"];
    git(worktree, &args).await
}

/// Whether the reflog entry `sel` (`HEAD@{<seconds>}`) is before `since`.
fn before(sel: &str, since: Option<u64>) -> bool {
    let at = sel
        .rsplit_once('{')
        .and_then(|(_, t)| t.strip_suffix('}'))
        .and_then(|t| t.parse::<u64>().ok());
    matches!((since, at), (Some(since), Some(at)) if at < since)
}

/// The commits `reflog show --date=unix --format=%gd%x09%gs%x09%H` lines
/// made, from entries at or after `since` (seconds).
pub fn reflog_commits(log: &str, since: Option<u64>) -> Vec<String> {
    let mut out = Vec::new();
    for line in log.lines() {
        let Some((sel, rest)) = line.split_once('\t') else {
            continue;
        };
        if before(sel, since) {
            break;
        }
        let Some((subject, sha)) = rest.rsplit_once('\t') else {
            continue;
        };
        let action = subject.split(':').next().unwrap_or("");
        let made = action.starts_with("commit")
            || action.starts_with("cherry-pick")
            || (action.starts_with("rebase")
                && !action.contains("start")
                && !action.contains("finish"));
        if made {
            out.push(sha.trim().to_string());
        }
    }
    out
}

/// The branches `reflog show --date=unix --format=%gd%x09%gs` lines moved
/// to, newest first, from entries at or after `since` (seconds).
pub fn reflog_branches(log: &str, since: Option<u64>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines() {
        let Some((sel, subject)) = line.split_once('\t') else {
            continue;
        };
        if before(sel, since) {
            break;
        }
        let Some(rest) = subject.strip_prefix("checkout: moving from ") else {
            continue;
        };
        let Some((_, to)) = rest.rsplit_once(" to ") else {
            continue;
        };
        let to = to.trim();
        // A detached checkout moves to a commit, not a branch.
        let sha = to.len() >= 7 && to.bytes().all(|b| b.is_ascii_hexdigit());
        if to.is_empty() || sha || to.contains(' ') {
            continue;
        }
        if !out.iter().any(|b| b == to) {
            out.push(to.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_branches_a_worktree_moved_to_since_the_task_took_it() {
        let log = "HEAD@{1700000300}\tcheckout: moving from quark/a to quark/b\n\
                   HEAD@{1700000200}\tcommit: fix the policy size\n\
                   HEAD@{1700000150}\tcheckout: moving from main to 3930427f\n\
                   HEAD@{1700000100}\tcheckout: moving from quark/b to quark/a\n\
                   HEAD@{1699990000}\tcheckout: moving from main to old/earlier-task\n";
        assert_eq!(
            reflog_branches(log, Some(1700000000)),
            vec!["quark/b".to_string(), "quark/a".to_string()]
        );
        assert_eq!(reflog_branches(log, None).len(), 3);
    }
    #[test]
    fn only_commits_made_in_the_worktree_are_the_tasks() {
        let log = "HEAD@{1700000700}\trebase (finish): returning to refs/heads/quark/a\tf1\n\
                   HEAD@{1700000600}\trebase (pick): fix the parser\te1\n\
                   HEAD@{1700000500}\trebase (start): checkout origin/main\td1\n\
                   HEAD@{1700000400}\tcommit (amend): fix the parser\tc1\n\
                   HEAD@{1700000300}\tcommit: fix: the\tparser\tb1\n\
                   HEAD@{1700000200}\tcheckout: moving from main to someone/pr-226\ta1\n\
                   HEAD@{1699990000}\tcommit: an earlier task\t01\n";
        assert_eq!(reflog_commits(log, Some(1700000000)), ["e1", "c1", "b1"]);
    }
}
