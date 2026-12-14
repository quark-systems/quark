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
//! `QUARK_PR_DISCOVERY_SECS` changes the interval; 0 turns it off.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use quark_core::{ProjectId, TaskId};
use quark_supervisor::Supervisor;
use quark_systems::TaskState;
use tokio::process::Command;

use crate::forge::Forge;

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
            if w.assignment.host.is_some() || w.is_released() {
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
            let default = default_branch(&wt.path).await;
            let mut branches = vec![wt.branch.clone()];
            for b in branches_since(&wt.path, w.worktree_at).await {
                if !branches.contains(&b) {
                    branches.push(b);
                }
            }
            branches.retain(|b| Some(b) != default.as_ref() && !is_default_name(b));
            branches.truncate(MAX_BRANCHES);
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
    let since = since
        .and_then(|s| s.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().saturating_sub(60));
    let Some(log) = git(
        worktree,
        &[
            "reflog",
            "show",
            "--date=unix",
            "--format=%gd%x09%gs",
            "HEAD",
            "--",
        ],
    )
    .await
    else {
        return out;
    };
    for b in reflog_branches(&log, since) {
        if !out.contains(&b) {
            out.push(b);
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
        let at = sel
            .rsplit_once('{')
            .and_then(|(_, t)| t.strip_suffix('}'))
            .and_then(|t| t.parse::<u64>().ok());
        if let (Some(since), Some(at)) = (since, at) {
            if at < since {
                break;
            }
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
}
