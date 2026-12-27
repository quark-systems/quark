//! `quark-relay worktree`: on a worker host, what a task's worktree holds
//! that is not pushed, as [`quark_worktree::checks`] reads it on quarkd's
//! own machine. Reads a [`Request`] as JSON on stdin and prints an
//! [`Answer`].
//!
//! The request names only the task's worktree and, for the merge hold, a
//! head to compare by content: never a git argument, never a second path.
//! The answer is read-only and time-bounded (each git call, and the whole
//! command in the caller), and only a checkout root a task may hold work
//! in is checked: a linked worktree, or a standalone clone as a worker
//! host's task directory is. So a caller cannot point it at an arbitrary
//! directory. An older relay
//! does not know the command and prints usage, which the caller reads as
//! "not asked", not as "nothing there".

use std::path::PathBuf;

use quark_worktree::checks::{self, LocalWork, LocalWorkQuery};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The task's worktree, as quarkd recorded it on this host.
    pub worktree: PathBuf,
    /// The pull request's head, a full commit id; when present the answer
    /// also says what the worktree holds past it, by content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// Heads Quark rebased from and the base branch, so a worktree on
    /// an old head or on the base is not read as unpushed work. An
    /// older relay ignores these fields and answers as before.
    #[serde(default, skip_serializing_if = "query_is_empty")]
    pub query: LocalWorkQuery,
}

fn query_is_empty(query: &LocalWorkQuery) -> bool {
    query.rebased_from.is_empty() && query.base.is_none()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// Commits on no remote, or `None` when git could not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpushed_commits: Option<u32>,
    /// What the worktree holds past the request's head, when one was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_work: Option<LocalWork>,
    /// Why the check could not be made at all (not a checkout root a task
    /// may hold work in, a malformed head). The caller must not read this
    /// as "nothing there".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer `req` from the worktree it names. A failed validation answers
/// with `error` set and no counts, never with a made-up zero.
pub async fn run(req: &Request) -> Answer {
    if let Some(head) = &req.head_sha {
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Answer {
                error: Some(format!("malformed head: {head:?}")),
                ..Default::default()
            };
        }
    }
    if let Err(e) = checks::assert_task_checkout(&req.worktree).await {
        return Answer {
            error: Some(e.to_string()),
            ..Default::default()
        };
    }
    let unpushed_commits = checks::unpushed_commits_in(&req.worktree, None).await;
    let local_work = match &req.head_sha {
        Some(head) => Some(checks::local_work_with(&req.worktree, head, &req.query).await),
        None => None,
    };
    Answer {
        unpushed_commits,
        local_work,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &std::path::Path, cmd: &str) {
        let ok = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    fn feat_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b main && git config user.email t@example.com && git config user.name T \
             && printf base > base.txt && git add . && git commit -qm base",
        );
        let wt = dir.path().join("wt");
        sh(
            dir.path(),
            &format!("git worktree add -q -b feat {}", wt.display()),
        );
        std::fs::write(wt.join("a.txt"), "a\n").unwrap();
        sh(&wt, "git add a.txt && git commit -qm 'add a'");
        (dir, wt)
    }

    #[tokio::test]
    async fn answers_unpushed_and_local_work_for_a_linked_worktree() {
        let (_dir, wt) = feat_repo();
        let head = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["-C", wt.to_str().unwrap(), "rev-parse", "HEAD~1"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        let got = run(&Request {
            worktree: wt.clone(),
            head_sha: Some(head),
            query: LocalWorkQuery::default(),
        })
        .await;
        assert_eq!(got.unpushed_commits, Some(1), "{got:?}");
        let work = got.local_work.unwrap();
        assert_eq!(work.commits, vec!["add a".to_string()]);
        assert!(got.error.is_none());
        // Without a head, only the unpushed count is asked.
        let got = run(&Request {
            worktree: wt,
            head_sha: None,
            query: LocalWorkQuery::default(),
        })
        .await;
        assert_eq!(got.unpushed_commits, Some(1));
        assert!(got.local_work.is_none());
    }

    #[tokio::test]
    async fn answers_for_a_standalone_clone_as_on_a_worker_host() {
        let (dir, _wt) = feat_repo();
        let clone = dir.path().join("clone");
        sh(
            dir.path(),
            &format!("git clone -q {} {}", dir.path().display(), clone.display()),
        );
        // The clone's HEAD is the base; a commit there is unpushed.
        sh(
            &clone,
            "printf c > c.txt && git add . && git -c user.email=t@example.com -c user.name=T commit -qm 'clone work'",
        );
        let got = run(&Request {
            worktree: clone,
            head_sha: None,
            query: LocalWorkQuery::default(),
        })
        .await;
        assert!(got.error.is_none(), "{got:?}");
        assert_eq!(got.unpushed_commits, Some(1), "{got:?}");
    }

    #[tokio::test]
    async fn answers_with_a_query_for_a_rebased_old_head() {
        let (dir, wt) = feat_repo();
        let old = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["-C", wt.to_str().unwrap(), "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        sh(
            dir.path(),
            "git checkout -q main && printf m > main.txt && git add . && git commit -qm main",
        );
        sh(&wt, "git rebase -q main");
        let new = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["-C", wt.to_str().unwrap(), "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        assert_ne!(old, new);
        sh(&wt, &format!("git checkout -q -d {old}"));
        let got = run(&Request {
            worktree: wt.clone(),
            head_sha: Some(new),
            query: LocalWorkQuery {
                rebased_from: vec![old],
                base: None,
            },
        })
        .await;
        assert!(got.error.is_none(), "{got:?}");
        assert_eq!(got.local_work.unwrap(), LocalWork::default());
    }

    #[tokio::test]
    async fn a_subdirectory_or_a_bad_head_is_an_error_not_zero() {
        let (dir, _wt) = feat_repo();
        // A subdirectory of a checkout is not a checkout root, even
        // though its primary checkout is (a standalone clone answers).
        let got = run(&Request {
            worktree: dir.path().join("base.txt"),
            head_sha: None,
            query: LocalWorkQuery::default(),
        })
        .await;
        assert!(got.error.is_some() && got.unpushed_commits.is_none());
        let got = run(&Request {
            worktree: _wt,
            head_sha: Some("HEAD".into()),
            query: LocalWorkQuery::default(),
        })
        .await;
        assert!(got.error.is_some() && got.local_work.is_none());
    }
}
