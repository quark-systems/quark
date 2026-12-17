//! Work-in-progress checkpoints: every few minutes each worker's worktree,
//! committed or not, goes to its origin as `refs/quark/wip/<task>`.
//!
//! A worker host can be lost with everything on it: a Quark Cluster's
//! sandbox keeps its files in memory until it sleeps, so a crash takes all
//! work since. A checkpoint bounds that loss to [`EVERY`]. It is a commit
//! on top of the worktree's `HEAD` holding every tracked and untracked file
//! `.gitignore` doesn't exclude, made with a scratch index so the worker's
//! own index, branch and stash are never touched. Hidden refs don't show as
//! branches on GitHub. A checkpoint that would match the last one pushed is
//! skipped.

use std::path::PathBuf;
use std::time::Duration;

use quark_core::{HostId, TaskId};
use quark_runtime::{Cmd, Exec};

/// How often a worker host's worktrees are checkpointed.
pub const EVERY: Duration = Duration::from_secs(5 * 60);

/// The ref a task's checkpoint is pushed to on its origin.
pub fn wip_ref(task: &TaskId) -> String {
    format!("refs/quark/wip/{task}")
}

/// `$1` the worktree, `$2` the task. Prints `pushed <sha>`, `same`, `none` or `missing`.
const SCRIPT: &str = r#"set -e
[ -d "$1" ] || { echo missing; exit 0; }
cd "$1"
git rev-parse -q --verify HEAD >/dev/null || { echo none; exit 0; }
git remote get-url origin >/dev/null 2>&1 || { echo none; exit 0; }
ref="refs/quark/wip/$2"
mine="refs/quark/wip-pushed/$2"
idx="$(git rev-parse --git-dir)/quark-wip-index"
trap 'rm -f "$idx"' EXIT
rm -f "$idx"
GIT_INDEX_FILE="$idx" git read-tree HEAD
GIT_INDEX_FILE="$idx" git add -A .
tree=$(GIT_INDEX_FILE="$idx" git write-tree)
head=$(git rev-parse HEAD)
if [ "$(git rev-parse -q --verify "$mine^{tree}" 2>/dev/null)" = "$tree" ] &&
   [ "$(git rev-parse -q --verify "$mine^1" 2>/dev/null)" = "$head" ]; then
  echo same; exit 0
fi
git config user.email >/dev/null 2>&1 || export GIT_AUTHOR_NAME=Quark GIT_AUTHOR_EMAIL=quark@localhost \
  GIT_COMMITTER_NAME=Quark GIT_COMMITTER_EMAIL=quark@localhost
c=$(git commit-tree "$tree" -p "$head" -m "Quark checkpoint of $2")
git push -q --no-verify -f origin "$c:$ref"
git update-ref "$mine" "$c"
echo "pushed $c""#;

/// What one checkpoint did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pushed(String),
    /// Nothing changed since the last one.
    Same,
    /// No commit or no origin to checkpoint to.
    Nothing,
    /// The worktree is not on the host (lost with it): the task's last
    /// checkpoint on origin stays as it is, for recovery to restore.
    Missing,
}

/// Checkpoint one worktree.
pub async fn checkpoint(
    rt: &dyn Exec,
    path: &std::path::Path,
    task: &TaskId,
) -> anyhow::Result<Outcome> {
    let out = rt
        .run(
            &Cmd::sh(SCRIPT, [path.display().to_string(), task.to_string()])
                .timeout(Duration::from_secs(120)),
        )
        .await?
        .check("checkpointing the worktree")?;
    let text = out.stdout_str();
    let last = text.lines().last().unwrap_or("").trim();
    Ok(match last.split_once(' ') {
        Some(("pushed", sha)) => Outcome::Pushed(sha.to_string()),
        _ if last == "same" => Outcome::Same,
        _ if last == "missing" => Outcome::Missing,
        _ => Outcome::Nothing,
    })
}

/// Checkpoint every worktree on a host, one at a time; failures are logged.
pub async fn all(rt: &dyn Exec, host: &HostId, worktrees: Vec<(TaskId, PathBuf)>) {
    for (task, path) in worktrees {
        match checkpoint(rt, &path, &task).await {
            Ok(Outcome::Pushed(sha)) => {
                tracing::info!(host = %host, task = %task, commit = %sha, "checkpointed the worker's work")
            }
            Ok(Outcome::Missing) => {
                tracing::debug!(host = %host, task = %task, path = %path.display(), "no worktree to checkpoint")
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(host = %host, task = %task, error = %format!("{e:#}"), "could not checkpoint the worker's work")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_runtime::LocalRuntime;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn pushes_uncommitted_work_to_a_hidden_ref_without_touching_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let wt = tmp.path().join("wt");
        git(
            tmp.path(),
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        git(&wt, &["config", "user.email", "dev@example.com"]);
        git(&wt, &["config", "user.name", "Dev"]);
        std::fs::write(wt.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(wt.join("a.txt"), "one\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-qm", "first"]);
        // Work in progress: a change, a new file, something staged, and build output.
        std::fs::write(wt.join("a.txt"), "two\n").unwrap();
        std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        std::fs::create_dir(wt.join("target")).unwrap();
        std::fs::write(wt.join("target/big.bin"), "x").unwrap();
        std::fs::write(wt.join("staged.txt"), "s\n").unwrap();
        git(&wt, &["add", "staged.txt"]);
        let status = git(&wt, &["status", "--porcelain"]);

        let rt = LocalRuntime::new("local".into());
        let task: TaskId = "t-1".into();
        let Outcome::Pushed(sha) = checkpoint(&rt, &wt, &task).await.unwrap() else {
            panic!("expected a push")
        };
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), sha);
        assert_eq!(git(&origin, &["show", &format!("{sha}:a.txt")]), "two");
        assert_eq!(git(&origin, &["show", &format!("{sha}:new.txt")]), "new");
        assert!(git(&origin, &["ls-tree", "-r", "--name-only", &sha])
            .lines()
            .all(|l| !l.starts_with("target/")));
        // Its parent is the worker's HEAD, and the worker's index and files are as they were.
        assert_eq!(
            git(&origin, &["rev-parse", &format!("{sha}^")]),
            git(&wt, &["rev-parse", "HEAD"])
        );
        assert_eq!(git(&wt, &["status", "--porcelain"]), status);
        assert_eq!(
            git(&wt, &["branch", "--format=%(refname:short)"])
                .lines()
                .count(),
            1
        );

        // Nothing new: nothing pushed. A change: a new checkpoint.
        assert_eq!(checkpoint(&rt, &wt, &task).await.unwrap(), Outcome::Same);
        std::fs::write(wt.join("new.txt"), "newer\n").unwrap();
        assert!(matches!(
            checkpoint(&rt, &wt, &task).await.unwrap(),
            Outcome::Pushed(_)
        ));

        // A worktree lost with its host leaves its checkpoint alone.
        let pushed = git(&origin, &["rev-parse", "refs/quark/wip/t-1"]);
        let gone = tmp.path().join("gone");
        assert_eq!(
            checkpoint(&rt, &gone, &task).await.unwrap(),
            Outcome::Missing
        );
        assert_eq!(git(&origin, &["rev-parse", "refs/quark/wip/t-1"]), pushed);
    }
}
