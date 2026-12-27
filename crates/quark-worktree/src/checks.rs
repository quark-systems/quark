//! The safety checks every handout and return goes through, independent of
//! which pool backs the provider.
//!
//! - [`assert_primary`]: the repo a worktree is cut from is a primary
//!   checkout, not a linked worktree.
//! - [`assert_isolated`]: what the pool handed out is a linked worktree root
//!   of that repo, not the primary checkout, and not tangled (its git dir
//!   points back at itself, not at another worktree).
//! - [`primary_tangle`]: the primary checkout sits on a feature branch,
//!   which is how a worker that branched in the wrong place shows up.
//! - [`landed_work`]: uncommitted changes and commits that are on no remote
//!   and not on the default branch, checked before a worktree is returned.

use std::path::{Path, PathBuf};
use std::time::Duration;

use quark_core::worktree::LandedWork;
use quark_core::{CoreError, Result};
use serde::{Deserialize, Serialize};

use crate::git;

/// Where a checkout's working tree and git directories are, all canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    /// Root of the working tree.
    pub top: PathBuf,
    /// This checkout's own git dir (`.git` for a primary checkout,
    /// `.git/worktrees/<name>` for a linked worktree).
    pub git_dir: PathBuf,
    /// The repository's shared git dir.
    pub common_dir: PathBuf,
}

impl Checkout {
    /// A primary checkout's git dir is the repository's common dir.
    pub fn is_primary(&self) -> bool {
        self.git_dir == self.common_dir
    }
}

async fn canonical(path: &Path) -> Result<PathBuf> {
    tokio::fs::canonicalize(path).await.map_err(|e| {
        CoreError::Refused(format!(
            "{} is not a readable directory: {e}",
            path.display()
        ))
    })
}

/// Read the checkout `path` is in.
pub async fn checkout(path: &Path) -> Result<Checkout> {
    let dir = canonical(path).await?;
    let out = git::run(
        &dir,
        [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ],
    )
    .await?;
    let lines: Vec<&str> = out.stdout.lines().collect();
    if !out.ok || lines.len() != 3 {
        return Err(CoreError::Refused(format!(
            "{} is not inside a git working tree",
            path.display()
        )));
    }
    Ok(Checkout {
        top: canonical(Path::new(lines[0])).await?,
        git_dir: canonical(Path::new(lines[1])).await?,
        common_dir: canonical(Path::new(lines[2])).await?,
    })
}

/// `repo` must be the root of a primary checkout: worktrees are cut from it
/// and it is never handed out itself.
pub async fn assert_primary(repo: &Path) -> Result<Checkout> {
    let dir = canonical(repo).await?;
    let c = checkout(&dir).await?;
    if c.top != dir {
        return Err(CoreError::Refused(format!(
            "{} is a subdirectory of {}, not a repository root",
            repo.display(),
            c.top.display()
        )));
    }
    if !c.is_primary() {
        return Err(CoreError::Refused(format!(
            "{} is a linked worktree, not the repository's primary checkout",
            repo.display()
        )));
    }
    Ok(c)
}

/// `path` must be the root of a linked worktree of `primary`'s repository,
/// distinct from the primary checkout, whose git dir belongs to it alone.
pub async fn assert_isolated(path: &Path, primary: &Checkout) -> Result<Checkout> {
    let dir = canonical(path).await?;
    let c = checkout(&dir).await?;
    if c.top != dir {
        return Err(CoreError::Refused(format!(
            "{} is a subdirectory of worktree {}, not a worktree root",
            path.display(),
            c.top.display()
        )));
    }
    if c.top == primary.top || c.git_dir == primary.common_dir {
        return Err(CoreError::Refused(format!(
            "{} is the repository's primary checkout",
            path.display()
        )));
    }
    if c.common_dir != primary.common_dir {
        return Err(CoreError::Refused(format!(
            "{} belongs to another repository ({}), not {}",
            path.display(),
            c.common_dir.display(),
            primary.top.display()
        )));
    }
    // A linked worktree's git dir is <common>/worktrees/<name>, and its
    // `gitdir` file names this worktree's own `.git`. Anything else means two
    // checkouts share one git dir: work in one would move the other.
    let owner = tokio::fs::read_to_string(c.git_dir.join("gitdir"))
        .await
        .ok()
        .map(|s| PathBuf::from(s.trim()));
    let owner_top = match owner.as_deref().and_then(Path::parent) {
        Some(p) => canonical(p).await.ok(),
        None => None,
    };
    if c.git_dir.parent() != Some(primary.common_dir.join("worktrees").as_path())
        || owner_top.as_deref() != Some(c.top.as_path())
    {
        return Err(CoreError::Refused(format!(
            "{} is tangled: its git dir {} belongs to another worktree",
            path.display(),
            c.git_dir.display()
        )));
    }
    Ok(c)
}

/// The repository's default branch: `origin/HEAD`, else a local `main` or
/// `master`.
pub async fn default_branch(path: &Path) -> Result<Option<String>> {
    if let Some(r) = git::try_read(
        path,
        [
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await?
    {
        if let Some(name) = r.strip_prefix("origin/") {
            return Ok(Some(name.to_string()));
        }
    }
    for name in ["main", "master"] {
        let r = format!("refs/heads/{name}");
        if git::run(path, ["show-ref", "--verify", "--quiet", &r])
            .await?
            .ok
        {
            return Ok(Some(name.to_string()));
        }
    }
    Ok(None)
}

/// The feature branch a primary checkout is stranded on, if any.
///
/// `None` for every healthy state: the default branch, a detached HEAD, or
/// no known default. A named non-default branch in the primary checkout is
/// how a worker that branched outside its worktree shows up; the commits are
/// safe on that branch, but the checkout needs restoring.
pub async fn primary_tangle(repo: &Path) -> Result<Option<String>> {
    let c = assert_primary(repo).await?;
    let Some(current) =
        git::try_read(&c.top, ["symbolic-ref", "--quiet", "--short", "HEAD"]).await?
    else {
        return Ok(None);
    };
    let Some(default) = default_branch(&c.top).await? else {
        return Ok(None);
    };
    Ok((current != default).then_some(current))
}

/// What would be lost if the worktree at `path` were cleaned.
///
/// Uncommitted means any tracked change or untracked file (ignored files do
/// not count). Unpushed commits are those reachable from `HEAD` but from no
/// remote-tracking branch and not from the default branch; when the
/// branch's content is already in the default branch (a squash merge), they
/// count as landed.
pub async fn landed_work(path: &Path) -> Result<LandedWork> {
    let status = git::read(
        path,
        [
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?;
    let uncommitted = !status.is_empty();

    if git::try_read(path, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .await?
        .is_none()
    {
        return Ok(LandedWork {
            uncommitted,
            unpushed_commits: 0,
        });
    }

    let default_ref = match default_branch(path).await? {
        Some(name) => {
            let mut found = None;
            for r in [
                format!("refs/remotes/origin/{name}"),
                format!("refs/heads/{name}"),
            ] {
                if git::run(path, ["show-ref", "--verify", "--quiet", &r])
                    .await?
                    .ok
                {
                    found = Some(r);
                    break;
                }
            }
            found
        }
        None => None,
    };

    let mut args = vec![
        "rev-list".to_string(),
        "--count".into(),
        "HEAD".into(),
        "--not".into(),
        "--remotes".into(),
    ];
    args.extend(default_ref.clone());
    let count: u32 = git::read(path, &args)
        .await?
        .parse()
        .map_err(|e| CoreError::Backend(format!("git rev-list --count: {e}")))?;

    let unpushed_commits = match (&default_ref, count) {
        (Some(r), n) if n > 0 && content_in(path, r).await? => 0,
        (_, n) => n,
    };
    Ok(LandedWork {
        uncommitted,
        unpushed_commits,
    })
}

/// How long one git call for [`unpushed_commits_in`] or [`local_work_in`]
/// may run.
const CHECK_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Run `git -C path args` with a time limit; `None` on spawn failure,
/// timeout or a non-zero exit. Only fixed argument lists are ever passed:
/// refs come from the caller's validated head or from git itself.
async fn git_timed(path: &Path, args: &[&str]) -> Option<std::process::Output> {
    let out = tokio::time::timeout(
        CHECK_GIT_TIMEOUT,
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    out.status.success().then_some(out)
}

fn timed_text(out: Option<std::process::Output>) -> Option<String> {
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `path` is a checkout root a task may hold work in: a linked worktree
/// root, or a standalone clone (a primary checkout of its own repository,
/// as a worker host's task directory is). Not a subdirectory, and not a
/// tangled linked worktree. The relay's worktree question is answered
/// only for these, so a caller cannot point it at an arbitrary directory.
pub async fn assert_task_checkout(path: &Path) -> Result<()> {
    let dir = canonical(path).await?;
    let c = checkout(&dir).await?;
    if c.top != dir {
        return Err(CoreError::Refused(format!(
            "{} is a subdirectory of {}, not a checkout root",
            path.display(),
            c.top.display()
        )));
    }
    if c.is_primary() {
        return Ok(());
    }
    if c.git_dir.parent() != Some(c.common_dir.join("worktrees").as_path()) {
        return Err(CoreError::Refused(format!(
            "{} is not a linked worktree root",
            path.display()
        )));
    }
    Ok(())
}

/// `path` is a linked worktree root, not a primary checkout, a subdirectory
/// or another checkout's git dir: the only kind of checkout a task's work
/// may be checked in. The relay's worktree question is answered only for
/// these, so a caller cannot point it at an arbitrary directory.
pub async fn assert_linked_worktree(path: &Path) -> Result<()> {
    let dir = canonical(path).await?;
    let c = checkout(&dir).await?;
    if c.top != dir || c.is_primary() {
        return Err(CoreError::Refused(format!(
            "{} is not a linked worktree root",
            path.display()
        )));
    }
    if c.git_dir.parent() != Some(c.common_dir.join("worktrees").as_path()) {
        return Err(CoreError::Refused(format!(
            "{} is not a linked worktree root",
            path.display()
        )));
    }
    Ok(())
}

/// Commits in the worktree at `path` that are on no remote: ahead of its
/// upstream when it has one, else ahead of the merge base with the
/// repository's default branch (read from `repo`, the primary checkout,
/// where `branch --show-current` names the default, not the task's own
/// branch). `None` when git cannot say. The same check on this machine
/// and on a worker host, through [`crate::checks`] and the relay.
async fn count_ahead(path: &Path, base: &str) -> Option<u32> {
    timed_text(git_timed(path, &["rev-list", "--count", &format!("{base}..HEAD")]).await)?
        .parse()
        .ok()
}

pub async fn unpushed_commits_in(path: &Path, repo: Option<&Path>) -> Option<u32> {
    if let Some(upstream) = timed_text(
        git_timed(
            path,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
        .await,
    )
    .filter(|u| !u.is_empty() && u != "@{upstream}")
    {
        return count_ahead(path, &upstream).await;
    }
    let current = timed_text(git_timed(path, &["symbolic-ref", "--short", "HEAD"]).await);
    // The default branch comes from the primary checkout when it is
    // known (its current branch is the default, not the task's own);
    // from the worktree alone, `origin/HEAD` or a `main`/`master` ref
    // (shared with the primary checkout) names it.
    let origin_head = timed_text(
        git_timed(
            repo.unwrap_or(path),
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        )
        .await,
    )
    .and_then(|s| s.strip_prefix("origin/").map(str::to_string))
    .filter(|d| !d.is_empty() && Some(d.as_str()) != current.as_deref());
    let default = match (origin_head, repo) {
        (Some(d), _) => d,
        (_, Some(repo)) => match timed_text(git_timed(repo, &["branch", "--show-current"]).await) {
            Some(d) if !d.is_empty() && Some(d.as_str()) != current.as_deref() => d,
            _ => return None,
        },
        (_, None) => {
            let mut found = None;
            for name in ["main", "master"] {
                if git_timed(
                    path,
                    &[
                        "show-ref",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{name}"),
                    ],
                )
                .await
                .is_some()
                {
                    found = Some(name.to_string());
                    break;
                }
            }
            match found.filter(|d| Some(d.as_str()) != current.as_deref()) {
                Some(d) => d,
                None => return None,
            }
        }
    };
    let base = timed_text(git_timed(path, &["merge-base", "HEAD", &default]).await)?;
    count_ahead(path, &base).await
}

/// What a worktree holds past a pull request's `head_sha`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalWork {
    /// Subjects of local commits whose content is not on the head,
    /// oldest first. A rebase that only rewrote commit ids counts as
    /// nothing: comparison is by patch, not by id.
    pub commits: Vec<String>,
    /// Uncommitted or untracked changes in the worktree. Mentioned to
    /// the coordinator, never a reason to hold a merge.
    pub uncommitted: bool,
    /// Whether the commits or the tree could not be told: the head was
    /// not fetched and could not be, or git failed. A hold must wait
    /// and say so rather than assume nothing is there.
    pub unknown: bool,
}

/// Context Quark already knows about a pull request's head, so a worktree
/// holding an earlier shape of it is not mistaken for unpushed work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalWorkQuery {
    /// Heads Quark rebased from, oldest first, whose rebased form is the
    /// head being checked (or a later rebase of it). A worktree at one of
    /// these, or at an ancestor of one, holds nothing past the new head.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebased_from: Vec<String>,
    /// The pull request's base branch, by name. Only its remote-tracking
    /// ref (`origin/<base>`, last fetched from the forge) exempts commits:
    /// a local branch of the same name does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// What `path` holds past `head_sha`, by content. Quark itself rebases a
/// worker's branch and force-pushes it, so commit ids in the worktree may
/// be old while the content is exactly the head's: `log --cherry-pick
/// --right-only` drops commits whose patch-id matches one on the head,
/// so a pure rebase (and a squash merge) counts as nothing, while a
/// rebase whose conflict resolution changed content still counts.
/// The head is fetched first when it is not present; if it still cannot
/// be told, `unknown` is set rather than assuming nothing is there.
/// `head_sha` must be a full commit id; anything else is `unknown`.
pub async fn local_work_in(path: &Path, head_sha: &str) -> LocalWork {
    local_work_with(path, head_sha, &LocalWorkQuery::default()).await
}

pub async fn local_work_with(path: &Path, head_sha: &str, query: &LocalWorkQuery) -> LocalWork {
    if head_sha.len() != 40 || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return LocalWork {
            unknown: true,
            ..Default::default()
        };
    }
    if query
        .rebased_from
        .iter()
        .any(|h| h.len() != 40 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return LocalWork {
            unknown: true,
            ..Default::default()
        };
    }
    let have_head = git_timed(path, &["cat-file", "-e", &format!("{head_sha}^{{commit}}")])
        .await
        .is_some();
    if !have_head {
        // A new head may not have been fetched yet.
        git_timed(path, &["fetch", "--quiet", "origin", head_sha]).await;
        if git_timed(path, &["cat-file", "-e", &format!("{head_sha}^{{commit}}")])
            .await
            .is_none()
        {
            return LocalWork {
                unknown: true,
                ..Default::default()
            };
        }
    }
    // Quark's own rebase: a worktree still at a head Quark rebased
    // (or at an ancestor of it) holds exactly the rebased commits, in
    // their old shape. Patch-ids and trial merges cannot always tell
    // that apart once the base moved, so the recorded rebase does.
    // A commit on top of the old head is not an ancestor, and falls
    // through to the checks below.
    if !query.rebased_from.is_empty() {
        let Some(head) = timed_text(git_timed(path, &["rev-parse", "HEAD"]).await) else {
            return LocalWork {
                unknown: true,
                ..Default::default()
            };
        };
        for from in &query.rebased_from {
            if git_timed(path, &["cat-file", "-e", &format!("{from}^{{commit}}")])
                .await
                .is_none()
            {
                git_timed(path, &["fetch", "--quiet", "origin", from]).await;
                if git_timed(path, &["cat-file", "-e", &format!("{from}^{{commit}}")])
                    .await
                    .is_none()
                {
                    // One unreadable old head must not hold the merge:
                    // skip it and let the content and patch checks below
                    // judge the worktree on their own.
                    continue;
                }
            }
            let ancestor = git_timed(path, &["merge-base", "--is-ancestor", &head, from])
                .await
                .is_some();
            if ancestor {
                let uncommitted = git_timed(path, &["status", "--porcelain"])
                    .await
                    .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());
                return LocalWork {
                    uncommitted,
                    ..Default::default()
                };
            }
        }
    }
    // Content first: merging HEAD into the head changes nothing when
    // every change on the branch is already there, whatever the commit
    // ids or squash shape (a squash's patch-id matches none of its
    // parts). A conflict or an old git that cannot say so falls through
    // to the patch comparison, which is conservative the same way.
    let in_head = tokio::time::timeout(CHECK_GIT_TIMEOUT, content_in(path, head_sha))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
    if in_head {
        let uncommitted = git_timed(path, &["status", "--porcelain"])
            .await
            .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());
        return LocalWork {
            uncommitted,
            ..Default::default()
        };
    }
    let Some(out) = git_timed(
        path,
        &[
            "log",
            "--cherry-pick",
            "--right-only",
            "--reverse",
            "--format=%H%x09%s",
            &format!("{head_sha}...HEAD"),
        ],
    )
    .await
    else {
        return LocalWork {
            unknown: true,
            ..Default::default()
        };
    };
    let mut commits: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (h, s) = l.split_once('\t').unwrap_or((l, ""));
            // A commit with no subject is still work: name it, do not
            // drop it.
            (
                h.to_string(),
                if s.is_empty() {
                    "(no message)".to_string()
                } else {
                    s.to_string()
                },
            )
        })
        .collect();
    if !commits.is_empty() {
        if let Some(base) = &query.base {
            // Commits on the base branch are the base's, not work left
            // behind: a worker that merged or rebased onto main locally, or
            // a worktree on a newer main after the merge. Only the
            // remote-tracking ref counts, as last fetched from the forge.
            // When it cannot be read (a stacked pull request whose base
            // was deleted, say), the commits stand as found instead of
            // calling the answer unknown: they are real work either way.
            let remote_ref = format!("refs/remotes/origin/{base}");
            if git_timed(path, &["rev-parse", "--verify", "--quiet", &remote_ref])
                .await
                .is_none()
            {
                git_timed(path, &["fetch", "--quiet", "origin", base]).await;
            }
            if let Some(base_out) = git_timed(path, &["rev-list", &remote_ref]).await {
                let base_text = String::from_utf8_lossy(&base_out.stdout).into_owned();
                let on_base: std::collections::HashSet<&str> = base_text.lines().collect();
                commits.retain(|(h, _)| !on_base.contains(h.as_str()));
            }
        }
    }
    let uncommitted = git_timed(path, &["status", "--porcelain"])
        .await
        .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());
    LocalWork {
        commits: commits.into_iter().map(|(_, s)| s).collect(),
        uncommitted,
        unknown: false,
    }
}

/// Merging `HEAD` into `default_ref` changes nothing: every change on the
/// branch is already there. Inconclusive (a conflict, a git too old to
/// answer) is `false`, so work is never called landed on a guess.
async fn content_in(path: &Path, default_ref: &str) -> Result<bool> {
    let tree = format!("{default_ref}^{{tree}}");
    let Some(default_tree) =
        git::try_read(path, ["rev-parse", "--verify", "--quiet", &tree]).await?
    else {
        return Ok(false);
    };
    let Some(merged) = trial_merge(path, default_ref, "HEAD").await? else {
        return Ok(false);
    };
    Ok(merged.conflicts.is_empty() && merged.merged_tree.as_deref() == Some(default_tree.as_str()))
}

/// A trial merge of `theirs` into `ours`, touching no branch, index or
/// working tree: the conflicted paths, and, when there are none, the tree
/// the merge would produce.
///
/// `git merge-tree --write-tree` (git 2.38 or later) answers this directly.
/// On an older git that form is a usage error, so fall back to the same
/// three-way merge staged in a throwaway index (`read-tree -m
/// --aggressive`), then content-merge the paths still left unmerged with
/// `git merge-file` and put the clean results back into the throwaway
/// index. Only paths that really conflict, or that cannot be content
/// merged (a missing stage, a symlink, a submodule, a binary file, or a
/// mode clash), stay conflicted; `write-tree` on the clean index is the
/// merged tree. `None` means git could not say (bad refs, a failed merge
/// step): callers must treat that as "not landed" / an error, never as
/// clean.
pub async fn trial_merge(dir: &Path, ours: &str, theirs: &str) -> Result<Option<TrialMerge>> {
    let out = git::run(
        dir,
        [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            ours,
            theirs,
        ],
    )
    .await?;
    match out.code {
        Some(0) | Some(1) => Ok(Some(parse_write_tree(&out.stdout))),
        // Any other exit (129 usage error on git before 2.38, 128 on bad
        // refs, ...) falls through to the throwaway-index merge.
        _ => trial_merge_legacy(dir, ours, theirs).await,
    }
}

/// The throwaway-index trial merge used on git before 2.38 (see
/// [`trial_merge`]). Public so tests can exercise it on any git, not only
/// where the `--write-tree` form is missing.
pub async fn trial_merge_legacy(
    dir: &Path,
    ours: &str,
    theirs: &str,
) -> Result<Option<TrialMerge>> {
    let Some(base) = git::try_read(dir, ["merge-base", ours, theirs]).await? else {
        return Ok(None);
    };
    // A unique scratch spot in the system temp dir, outside any checkout,
    // so the merge never reads or writes the repo's real index or files.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let scratch = std::env::temp_dir().join(format!("quark-merge-tree-{}-{n}", std::process::id()));
    let index = scratch.join("index");
    let _ = tokio::fs::remove_dir_all(&scratch).await;
    tokio::fs::create_dir_all(&scratch)
        .await
        .map_err(|e| CoreError::Backend(format!("making {}: {e}", scratch.display())))?;
    let env = [("GIT_INDEX_FILE", index.to_string_lossy().into_owned())];
    let result = async {
        if !git::run_env(
            dir,
            ["read-tree", "-m", "--aggressive", &base, ours, theirs],
            &env,
        )
        .await?
        .ok
        {
            return Ok(None);
        }
        let unmerged = git::run_env_bytes(dir, ["ls-files", "-u", "-z"], &env).await?;
        if unmerged.code != Some(0) {
            return Ok(None);
        }
        let Some(conflicts) = resolve_unmerged(dir, &scratch, &env, &unmerged.stdout).await? else {
            return Ok(None);
        };
        if !conflicts.is_empty() {
            return Ok(Some(TrialMerge {
                conflicts,
                merged_tree: None,
            }));
        }
        let tree = git::run_env(dir, ["write-tree"], &env).await?;
        Ok(tree.ok.then(|| TrialMerge {
            conflicts: Vec::new(),
            merged_tree: Some(tree.stdout.trim().to_string()),
        }))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&scratch).await;
    result
}

/// One `git ls-files -u` entry: `<mode> <object> <stage>\t<path>`.
struct Stage {
    mode: String,
    oid: String,
    stage: u32,
}

/// Content-merge the paths `ls-files -u -z` left unmerged in the throwaway
/// index, putting clean results back into that index. Returns the paths
/// still conflicted, or `None` when a merge step could not say.
///
/// A path is resolved only when it has all three stages, every stage is a
/// regular file at the same mode, and every blob is text. Anything else — a
/// missing stage (modify/delete, add/add), a symlink, a submodule, a binary
/// file, a mode clash, or a `merge-file` conflict — stays conflicted, as
/// does anything the merge cannot read.
async fn resolve_unmerged(
    dir: &Path,
    scratch: &Path,
    env: &[(&str, String)],
    listing: &[u8],
) -> Result<Option<Vec<String>>> {
    use std::collections::BTreeMap;
    let mut by_path: BTreeMap<String, Vec<Stage>> = BTreeMap::new();
    for entry in listing.split(|b| *b == 0) {
        let Some(tab) = entry.iter().rposition(|b| *b == b'\t') else {
            continue;
        };
        let (meta, path) = (&entry[..tab], &entry[tab + 1..]);
        let mut parts = meta.split(|b| b.is_ascii_whitespace());
        let (Some(mode), Some(oid), Some(stage)) = (
            parts.next(),
            parts.next(),
            parts
                .next()
                .and_then(|s| std::str::from_utf8(s).ok()?.parse().ok()),
        ) else {
            continue;
        };
        if let Ok(path) = std::str::from_utf8(path) {
            by_path.entry(path.to_string()).or_default().push(Stage {
                mode: String::from_utf8_lossy(mode).into_owned(),
                oid: String::from_utf8_lossy(oid).into_owned(),
                stage,
            });
        }
    }
    let mut conflicts = Vec::new();
    for (path, stages) in &by_path {
        let Some(resolved) = merge_stages(dir, scratch, env, path, stages).await? else {
            return Ok(None);
        };
        if !resolved {
            conflicts.push(path.clone());
        }
    }
    Ok(Some(conflicts))
}

/// Content-merge one unmerged path's three stages. `true` when the merged
/// result is now stage 0 in the throwaway index, `false` when the path
/// stays conflicted, `None` when git could not say.
async fn merge_stages(
    dir: &Path,
    scratch: &Path,
    env: &[(&str, String)],
    path: &str,
    stages: &[Stage],
) -> Result<Option<bool>> {
    let mut by_stage: std::collections::BTreeMap<u32, &Stage> =
        stages.iter().map(|s| (s.stage, s)).collect();
    let (Some(base), Some(ours), Some(theirs)) = (
        by_stage.remove(&1),
        by_stage.remove(&2),
        by_stage.remove(&3),
    ) else {
        return Ok(Some(false)); // a missing stage: modify/delete, add/add, ...
    };
    if ours.mode != theirs.mode || !matches!(ours.mode.as_str(), "100644" | "100755") {
        return Ok(Some(false)); // mode clash, symlink or submodule
    }
    let mut files = Vec::new();
    for (name, stage) in [("base", base), ("ours", ours), ("theirs", theirs)] {
        let blob = git::run_env_bytes(dir, ["cat-file", "blob", &stage.oid], env).await?;
        if blob.code != Some(0) {
            return Ok(None); // unreadable: cannot tell
        }
        if blob.stdout.contains(&0) {
            return Ok(Some(false)); // binary: stays conflicted
        }
        let file = scratch.join(name);
        tokio::fs::write(&file, &blob.stdout)
            .await
            .map_err(|e| CoreError::Backend(format!("writing {}: {e}", file.display())))?;
        files.push(file);
    }
    let merged = git::run_env_bytes(
        dir,
        [
            "merge-file",
            "-p",
            &files[1].to_string_lossy(),
            &files[0].to_string_lossy(),
            &files[2].to_string_lossy(),
        ],
        env,
    )
    .await?;
    match merged.code {
        Some(0) => {}
        Some(1..=254) => return Ok(Some(false)),
        _ => return Ok(None),
    }
    let merged_file = scratch.join("merged");
    tokio::fs::write(&merged_file, &merged.stdout)
        .await
        .map_err(|e| CoreError::Backend(format!("writing {}: {e}", merged_file.display())))?;
    let hashed = git::run_env(
        dir,
        ["hash-object", "-w", &merged_file.to_string_lossy()],
        env,
    )
    .await?;
    if !hashed.ok {
        return Ok(None);
    }
    let updated = git::run_env(
        dir,
        [
            "update-index",
            "--add",
            "--cacheinfo",
            &ours.mode,
            hashed.stdout.trim(),
            path,
        ],
        env,
    )
    .await?;
    Ok(updated.ok.then_some(true))
}

/// The outcome of a trial merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialMerge {
    /// Paths the merge would leave conflicted, in sorted order.
    pub conflicts: Vec<String>,
    /// The tree the merge would produce, or `None` when it conflicts.
    pub merged_tree: Option<String>,
}

/// `git merge-tree --write-tree --name-only --no-messages -z` output: the
/// tree id, then each conflicted path once, NUL-separated (empty after the
/// tree id on a clean merge).
fn parse_write_tree(out: &str) -> TrialMerge {
    let mut parts = out.split('\0');
    let merged_tree = parts.next().filter(|t| !t.is_empty()).map(str::to_string);
    let mut conflicts: Vec<String> = parts
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    conflicts.sort();
    conflicts.dedup();
    // A conflicted merge still prints a tree id; report none, as the
    // throwaway-index merge does, so both ways honor the same contract.
    let merged_tree = conflicts.is_empty().then_some(merged_tree).flatten();
    TrialMerge {
        conflicts,
        merged_tree,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_write_tree_output() {
        assert_eq!(
            parse_write_tree("49b1b46\0x.txt\0sp ace.txt\0"),
            TrialMerge {
                conflicts: vec!["sp ace.txt".into(), "x.txt".into()],
                merged_tree: None,
            }
        );
        assert_eq!(
            parse_write_tree("49b1b46\0"),
            TrialMerge {
                conflicts: Vec::new(),
                merged_tree: Some("49b1b46".into()),
            }
        );
        // A conflicted merge prints a tree id too; it is not a merged tree.
        assert_eq!(
            parse_write_tree("49b1b46\0x.txt\0"),
            TrialMerge {
                conflicts: vec!["x.txt".into()],
                merged_tree: None,
            }
        );
    }

    fn sh(dir: &Path, cmd: &str) {
        let ok = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    /// A repo where `main` and `feat` both changed x.txt (conflict) and
    /// only `feat` changed y.txt, plus a clean branch `only` that adds z.
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b main && printf 'a\\n' > x.txt && printf 'k\\n' > y.txt && git add . && git commit -qm base \
             && git checkout -qb feat && printf 'b\\n' > x.txt && printf 'n\\n' > y.txt && git commit -qam feat \
             && git checkout -q main && printf 'c\\n' > x.txt && git commit -qam main \
             && git checkout -qb only HEAD^ && printf 'z\\n' > z.txt && git add . && git commit -qm only",
        );
        dir
    }

    #[tokio::test]
    async fn legacy_trial_merge_reports_conflicts_and_clean_tree() {
        let dir = fixture();
        let repo = dir.path();
        // The throwaway index leaves the checkout as it was.
        let before = git::read(repo, ["status", "--porcelain=v1"]).await.unwrap();
        let merged = trial_merge_legacy(repo, "main", "feat").await.unwrap();
        assert_eq!(
            merged,
            Some(TrialMerge {
                conflicts: vec!["x.txt".into()],
                merged_tree: None,
            })
        );
        let clean = trial_merge_legacy(repo, "main", "only")
            .await
            .unwrap()
            .unwrap();
        assert!(clean.conflicts.is_empty());
        // main's x.txt plus only's z.txt: neither side's tree alone.
        assert_ne!(
            clean.merged_tree.as_deref(),
            git::try_read(repo, ["rev-parse", "--verify", "main^{tree}"])
                .await
                .unwrap()
                .as_deref()
        );
        assert_ne!(
            clean.merged_tree.as_deref(),
            git::try_read(repo, ["rev-parse", "--verify", "only^{tree}"])
                .await
                .unwrap()
                .as_deref()
        );
        assert_eq!(
            before,
            git::read(repo, ["status", "--porcelain=v1"]).await.unwrap()
        );
        // Bad refs are inconclusive, never a clean merge.
        assert_eq!(
            trial_merge_legacy(repo, "main", "nope").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn trial_merge_dispatch_matches_the_legacy_way() {
        let dir = fixture();
        let repo = dir.path();
        assert_eq!(
            trial_merge(repo, "main", "feat").await.unwrap(),
            trial_merge_legacy(repo, "main", "feat").await.unwrap()
        );
        let dispatched = trial_merge(repo, "main", "only").await.unwrap().unwrap();
        assert!(dispatched.conflicts.is_empty());
        assert!(dispatched.merged_tree.is_some());
    }

    /// Ten lines, so edits at the first and last lines are distant.
    fn ten_lines() -> String {
        (1..=10).map(|i| format!("line {i}\n")).collect()
    }

    fn write_file(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
    }

    /// A repo where `main` and `feat` each edit `shared.txt` on distant
    /// lines, `clash.txt` on the same line, and `feat` deletes `gone.txt`.
    fn distant_and_clash_fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "shared.txt", &ten_lines());
        write_file(dir.path(), "clash.txt", "one\ntwo\nthree\n");
        write_file(dir.path(), "gone.txt", "gone\n");
        sh(
            dir.path(),
            "git init -q -b main && git add . && git commit -qm base",
        );
        write_file(
            dir.path(),
            "shared.txt",
            &ten_lines().replace("line 1\n", "ours 1\n"),
        );
        write_file(dir.path(), "clash.txt", "ours\ntwo\nthree\n");
        sh(
            dir.path(),
            "git checkout -qb feat && git add -A && git commit -qm ours \
             && git rm -q gone.txt && git commit -qm delete",
        );
        dir
    }

    #[tokio::test]
    async fn legacy_merges_distant_edits_and_deletes() {
        // Rebuild cleanly: feat edits line 1, main edits line 10, feat
        // deletes a file main left alone.
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        write_file(repo, "shared.txt", &ten_lines());
        write_file(repo, "gone.txt", "gone\n");
        sh(
            repo,
            "git init -q -b main && git add . && git commit -qm base",
        );
        sh(repo, "git checkout -qb feat");
        write_file(
            repo,
            "shared.txt",
            &ten_lines().replace("line 1\n", "ours 1\n"),
        );
        sh(repo, "git commit -qam ours");
        sh(repo, "git rm -q gone.txt && git commit -qm delete");
        sh(repo, "git checkout -q main");
        write_file(
            repo,
            "shared.txt",
            &ten_lines().replace("line 10\n", "theirs 10\n"),
        );
        sh(repo, "git commit -qam theirs");

        let merged = trial_merge_legacy(repo, "main", "feat")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(merged.conflicts, Vec::<String>::new(), "{merged:?}");
        let tree = merged.merged_tree.unwrap();
        let content = git::read(repo, ["cat-file", "-p", &format!("{tree}:shared.txt")])
            .await
            .unwrap();
        assert!(content.contains("ours 1"), "{content}");
        assert!(content.contains("theirs 10"), "{content}");
        assert!(
            git::try_read(repo, ["cat-file", "-p", &format!("{tree}:gone.txt")])
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn legacy_lists_only_the_overlapping_file() {
        let dir = distant_and_clash_fixture();
        let repo = dir.path();
        // The fixture's feat branched before main moved; move main now.
        sh(repo, "git checkout -q main");
        write_file(
            repo,
            "shared.txt",
            &ten_lines().replace("line 10\n", "theirs 10\n"),
        );
        write_file(repo, "clash.txt", "theirs\ntwo\nthree\n");
        sh(repo, "git commit -qam theirs");

        let merged = trial_merge_legacy(repo, "main", "feat")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(merged.conflicts, vec!["clash.txt".to_string()]);
        assert_eq!(merged.merged_tree, None);
    }

    /// The same merge a real `git merge` makes in a throwaway clone:
    /// the conflicted files, or an empty list when it is clean.
    fn real_merge_conflicts(src: &Path) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        sh(dir.path(), &format!("git clone -q {} clone", src.display()));
        sh(&clone, "git checkout -q main");
        let ok = std::process::Command::new("sh")
            .arg("-c")
            .arg("git merge --no-ff -m real origin/feat")
            .current_dir(&clone)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
            .status
            .success();
        let mut files: Vec<String> = std::process::Command::new("git")
            .args([
                "-C",
                clone.to_str().unwrap(),
                "diff",
                "--name-only",
                "--diff-filter=U",
            ])
            .output()
            .unwrap()
            .stdout
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .collect();
        files.sort();
        if ok {
            assert!(
                files.is_empty(),
                "a clean merge left unmerged files: {files:?}"
            );
        }
        files
    }

    #[tokio::test]
    async fn legacy_agrees_with_a_real_merge() {
        let dir = distant_and_clash_fixture();
        let repo = dir.path();
        sh(repo, "git checkout -q main");
        write_file(
            repo,
            "shared.txt",
            &ten_lines().replace("line 10\n", "theirs 10\n"),
        );
        write_file(repo, "clash.txt", "theirs\ntwo\nthree\n");
        sh(repo, "git commit -qam theirs");

        let legacy = trial_merge_legacy(repo, "main", "feat")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(legacy.conflicts, real_merge_conflicts(repo));
    }

    #[tokio::test]
    async fn squash_merged_add_edit_delete_counts_as_landed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        write_file(repo, "keep.txt", &ten_lines());
        write_file(repo, "gone.txt", "gone\n");
        sh(
            repo,
            "git init -q -b main && git add . && git commit -qm base",
        );
        sh(repo, "git checkout -qb feat");
        write_file(repo, "new.txt", "added by feat\n");
        write_file(
            repo,
            "keep.txt",
            &ten_lines().replace("line 1\n", "feat 1\n"),
        );
        sh(repo, "git add -A && git commit -qm feat");
        sh(repo, "git rm -q gone.txt && git commit -qm delete");
        sh(repo, "git checkout -q main");
        // The squash: the same add/edit/delete as one commit.
        write_file(repo, "new.txt", "added by feat\n");
        write_file(
            repo,
            "keep.txt",
            &ten_lines().replace("line 1\n", "feat 1\n"),
        );
        sh(repo, "git add -A && git commit -qm squash && git rm -q gone.txt && git commit -qm squash-delete");
        // Main then edits one of those files on a distant line.
        write_file(
            repo,
            "keep.txt",
            &ten_lines()
                .replace("line 1\n", "feat 1\n")
                .replace("line 10\n", "main 10\n"),
        );
        sh(repo, "git commit -qam main-edit");

        sh(repo, "git checkout -q feat");
        let work = landed_work(repo).await.unwrap();
        assert!(work.is_landed(), "{work:?}");
    }

    #[tokio::test]
    async fn unlanded_work_never_counts_as_landed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        write_file(repo, "a.txt", "base\n");
        sh(
            repo,
            "git init -q -b main && git add . && git commit -qm base",
        );
        sh(repo, "git checkout -qb feat");
        write_file(repo, "a.txt", "feat change\n");
        sh(repo, "git commit -qam feat");

        let work = landed_work(repo).await.unwrap();
        assert_eq!(work.unpushed_commits, 1);
        assert!(!work.is_landed());
        // And the trial merge does not produce main's tree.
        let merged = trial_merge_legacy(repo, "main", "feat")
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            merged.merged_tree.as_deref(),
            git::try_read(repo, ["rev-parse", "--verify", "main^{tree}"])
                .await
                .unwrap()
                .as_deref()
        );
    }

    fn commit_in(dir: &Path, file: &str, text: &str, subject: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        sh(
            dir,
            &format!("git add {file} && git commit -qm {subject:?}"),
        );
    }

    /// A repo on `main` with one commit, and a `feat` branch with two.
    fn repo_with_feat() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b main && git config user.email t@example.com && git config user.name T",
        );
        commit_in(dir.path(), "base.txt", "base\n", "base");
        sh(dir.path(), "git checkout -q -b feat");
        commit_in(dir.path(), "a.txt", "a\n", "add a");
        commit_in(dir.path(), "b.txt", "b\n", "add b");
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    async fn head_of(path: &Path) -> String {
        git::try_read(path, ["rev-parse", "HEAD"])
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn a_rebase_that_only_rewrote_ids_is_not_local_work() {
        let (_dir, path) = repo_with_feat();
        sh(&path, "git checkout -q main");
        commit_in(&path, "main.txt", "m\n", "main work");
        sh(&path, "git checkout -q feat");
        sh(&path, "git rebase -q main");
        let work = local_work_in(&path, &head_of(&path).await).await;
        assert_eq!(work, LocalWork::default(), "{work:?}");
    }

    #[tokio::test]
    async fn a_commit_after_the_rebase_is_local_work() {
        let (_dir, path) = repo_with_feat();
        sh(&path, "git checkout -q main");
        commit_in(&path, "main.txt", "m\n", "main work");
        sh(&path, "git checkout -q feat");
        sh(&path, "git rebase -q main");
        let head = head_of(&path).await;
        commit_in(&path, "c.txt", "c\n", "fix the empty cart");
        let work = local_work_in(&path, &head).await;
        assert_eq!(work.commits, vec!["fix the empty cart".to_string()]);
        assert!(!work.unknown && !work.uncommitted);
    }

    #[tokio::test]
    async fn a_squashed_copy_of_the_head_is_not_local_work() {
        let (_dir, path) = repo_with_feat();
        sh(&path, "git checkout -q main");
        sh(&path, "git merge -q --squash feat");
        sh(&path, "git commit -q -m 'feat (squashed)'");
        let squashed = head_of(&path).await;
        sh(&path, "git checkout -q feat");
        let work = local_work_in(&path, &squashed).await;
        assert_eq!(work.commits, Vec::<String>::new(), "{work:?}");
        assert!(!work.unknown);
    }

    #[tokio::test]
    async fn a_head_that_cannot_be_fetched_is_unknown_not_empty() {
        let (_dir, path) = repo_with_feat();
        // No `origin` remote exists, so the fetch cannot bring this in.
        let work = local_work_in(&path, &"0".repeat(40)).await;
        assert!(work.unknown, "{work:?}");
        assert!(work.commits.is_empty());
    }

    #[tokio::test]
    async fn uncommitted_changes_are_reported_separately() {
        let (_dir, path) = repo_with_feat();
        let head = head_of(&path).await;
        std::fs::write(path.join("a.txt"), "dirty\n").unwrap();
        let work = local_work_in(&path, &head).await;
        assert!(work.uncommitted, "{work:?}");
        assert!(work.commits.is_empty() && !work.unknown);
    }

    #[tokio::test]
    async fn unpushed_counts_past_the_default_branch_and_zero_when_caught_up() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        sh(
            &repo,
            "git init -q -b main && git config user.email t@example.com && git config user.name T",
        );
        commit_in(&repo, "base.txt", "base\n", "base");
        let wt = dir.path().join("wt");
        sh(
            &repo,
            &format!("git worktree add -q -b feat {}", wt.display()),
        );
        commit_in(&wt, "a.txt", "a\n", "add a");
        assert_eq!(unpushed_commits_in(&wt, Some(&repo)).await, Some(1));
        sh(&repo, "git checkout -q main");
        commit_in(&repo, "main.txt", "m\n", "main work");
        // One past main's merge base after the rebase; merging main
        // into the branch does not push its commit.
        sh(&wt, "git rebase -q main");
        assert_eq!(unpushed_commits_in(&wt, Some(&repo)).await, Some(1));
        assert!(assert_linked_worktree(&wt).await.is_ok());
        assert!(assert_linked_worktree(&repo).await.is_err());
        // A standalone clone is a task checkout too, though not a linked
        // worktree; a subdirectory of one is not.
        assert!(assert_task_checkout(&wt).await.is_ok());
        assert!(assert_task_checkout(&repo).await.is_ok());
        let clone = dir.path().join("clone");
        sh(
            dir.path(),
            &format!("git clone -q {} {}", repo.display(), clone.display()),
        );
        assert!(assert_task_checkout(&clone).await.is_ok());
        assert!(assert_task_checkout(&clone.join("base.txt")).await.is_err());
    }

    #[tokio::test]
    async fn a_bad_head_is_unknown_not_empty() {
        let (_dir, path) = repo_with_feat();
        assert!(local_work_in(&path, "HEAD").await.unknown);
        assert!(local_work_in(&path, "0123").await.unknown);
    }

    fn lines_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        sh(
            &path,
            "git init -q -b main && git config user.email t@example.com && git config user.name T",
        );
        commit_in(
            &path,
            "f.txt",
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
            "base",
        );
        sh(&path, "git checkout -q -b feat");
        commit_in(
            &path,
            "f.txt",
            "feat\ntwo\nthree\nfour\nfive\n",
            "feat edit",
        );
        (dir, path)
    }

    #[tokio::test]
    async fn a_rebase_over_a_neighbouring_line_is_not_local_work() {
        let (_dir, path) = lines_repo();
        let old = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(
            &path,
            "f.txt",
            "one\ntwo\nmain\nfour\nfive\nsix\nseven\n",
            "main edit",
        );
        sh(&path, "git checkout -q feat");
        sh(&path, "git rebase -q main");
        let new = head_of(&path).await;
        assert_ne!(old, new);
        // The old head, still in the worktree, is Quark's rebase source:
        // nothing past the new head, even though patch-ids differ.
        sh(&path, &format!("git checkout -q -d {old}"));
        let q = LocalWorkQuery {
            rebased_from: vec![old.clone()],
            base: None,
        };
        let work = local_work_with(&path, &new, &q).await;
        assert_eq!(work, LocalWork::default(), "{work:?}");
    }

    #[tokio::test]
    async fn two_rebases_in_a_row_leave_both_old_heads_clean() {
        let (_dir, path) = lines_repo();
        let first = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "m1.txt", "1\n", "main one");
        sh(&path, "git checkout -q feat && git rebase -q main");
        let second = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "m2.txt", "2\n", "main two");
        sh(&path, "git checkout -q feat && git rebase -q main");
        let third = head_of(&path).await;
        let q = LocalWorkQuery {
            rebased_from: vec![first.clone(), second.clone()],
            base: None,
        };
        for old in [&first, &second] {
            sh(&path, &format!("git checkout -q -d {old}"));
            let work = local_work_with(&path, &third, &q).await;
            assert_eq!(work, LocalWork::default(), "at {old}: {work:?}");
        }
    }

    #[tokio::test]
    async fn a_commit_on_top_of_the_old_head_is_still_local_work() {
        let (_dir, path) = lines_repo();
        let old = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "m.txt", "m\n", "main work");
        sh(&path, "git checkout -q feat && git rebase -q main");
        let new = head_of(&path).await;
        sh(&path, &format!("git checkout -q -d {old}"));
        commit_in(&path, "extra.txt", "x\n", "work after the rebase");
        let q = LocalWorkQuery {
            rebased_from: vec![old],
            base: None,
        };
        let work = local_work_with(&path, &new, &q).await;
        assert_eq!(
            work.commits,
            vec!["work after the rebase".to_string()],
            "{work:?}"
        );
        assert!(!work.unknown);
    }

    /// A repo whose `origin` is itself, so `origin/main` can be fetched.
    fn repo_with_origin() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        sh(
            &path,
            "git init -q -b main && git config user.email t@example.com && git config user.name T",
        );
        commit_in(&path, "base.txt", "base\n", "base");
        sh(&path, "git checkout -q -b feat");
        commit_in(&path, "a.txt", "a\n", "feat work");
        sh(
            &path,
            &format!(
                "git remote add origin {} && git fetch -q origin main",
                path.display()
            ),
        );
        (dir, path)
    }

    #[tokio::test]
    async fn main_commits_after_a_merge_are_not_leftovers() {
        let (_dir, path) = repo_with_origin();
        let head = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "main.txt", "m\n", "main after merge");
        sh(&path, "git fetch -q origin main");
        // Worktree on the newer main, checked against the merged head.
        let q = LocalWorkQuery {
            rebased_from: vec![],
            base: Some("main".into()),
        };
        let work = local_work_with(&path, &head, &q).await;
        assert_eq!(work, LocalWork::default(), "{work:?}");
    }

    #[tokio::test]
    async fn a_commit_on_top_of_main_after_a_merge_is_local_work() {
        let (_dir, path) = repo_with_origin();
        let head = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "main.txt", "m\n", "main after merge");
        sh(&path, "git fetch -q origin main");
        commit_in(&path, "extra.txt", "x\n", "work on main");
        let q = LocalWorkQuery {
            rebased_from: vec![],
            base: Some("main".into()),
        };
        let work = local_work_with(&path, &head, &q).await;
        assert_eq!(work.commits, vec!["work on main".to_string()], "{work:?}");
        assert!(!work.unknown);
    }

    #[tokio::test]
    async fn a_base_only_on_a_local_branch_reports_commits_as_found() {
        let (_dir, path) = repo_with_feat();
        let head = head_of(&path).await;
        sh(&path, "git checkout -q main");
        commit_in(&path, "main.txt", "m\n", "main work");
        // No origin: `origin/main` cannot be read, so the base cannot
        // exempt anything. The commits stand as found, not unknown.
        let q = LocalWorkQuery {
            rebased_from: vec![],
            base: Some("main".into()),
        };
        let work = local_work_with(&path, &head, &q).await;
        assert_eq!(work.commits, vec!["main work".to_string()], "{work:?}");
        assert!(!work.unknown);
    }

    #[tokio::test]
    async fn an_unreadable_old_head_is_skipped_not_unknown() {
        let (_dir, path) = repo_with_feat();
        // The head before "add b": HEAD holds one real commit past it.
        let head = git::try_read(&path, ["rev-parse", "HEAD~1"])
            .await
            .unwrap()
            .unwrap();
        let lost = "1".repeat(40);
        let q = LocalWorkQuery {
            rebased_from: vec![lost],
            base: None,
        };
        // HEAD is one past the head: the real commit is still found,
        // despite the lost id in the chain.
        let work = local_work_with(&path, &head, &q).await;
        assert_eq!(work.commits, vec!["add b".to_string()], "{work:?}");
        assert!(!work.unknown);
    }

    #[tokio::test]
    async fn a_commit_with_no_subject_is_kept() {
        let (_dir, path) = repo_with_feat();
        let head = head_of(&path).await;
        // A commit with a real change and an empty message, made
        // through plumbing (git commit refuses an empty message).
        std::fs::write(path.join("a.txt"), "changed\n").unwrap();
        let blob = git::try_read(&path, ["hash-object", "-w", "a.txt"])
            .await
            .unwrap()
            .unwrap();
        let index = path.join(".git").join("test-index");
        let tree_file = path.join("tree.txt");
        sh(
            &path,
            &format!(
                "GIT_INDEX_FILE={} git read-tree HEAD && GIT_INDEX_FILE={} git update-index --cacheinfo 100644,{blob},a.txt && GIT_INDEX_FILE={} git write-tree > {}",
                index.display(),
                index.display(),
                index.display(),
                tree_file.display()
            ),
        );
        let tree = std::fs::read_to_string(&tree_file)
            .unwrap()
            .trim()
            .to_string();
        std::fs::remove_file(&tree_file).unwrap();
        std::fs::remove_file(&index).ok();
        let empty = git::try_read(&path, ["commit-tree", &tree, "-p", &head, "-m", ""])
            .await
            .unwrap()
            .unwrap();
        sh(&path, &format!("git reset -q --hard {empty}"));
        let work = local_work_in(&path, &head).await;
        assert!(
            work.commits.contains(&"(no message)".to_string()),
            "{work:?}"
        );
        assert!(!work.unknown);
    }
}
