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

use quark_core::worktree::LandedWork;
use quark_core::{CoreError, Result};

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
/// three-way merge staged in a throwaway index: paths left with more than
/// one stage are the conflicted ones, and `write-tree` on the clean index
/// is the merged tree. The fallback over-reports rather than under-reports
/// (it does not follow renames), which is the safe direction for both
/// callers: a file is listed as conflicted, or work is kept as unlanded.
/// `None` means git could not say (bad refs, a failed merge step): callers
/// must treat that as "not landed" / an error, never as clean.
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
    // A unique index file in the system temp dir, outside any checkout, so
    // the merge never reads or writes the repo's real index.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let index = std::env::temp_dir().join(format!("quark-merge-tree-{}-{n}", std::process::id()));
    let _ = tokio::fs::remove_file(&index).await;
    let env = [("GIT_INDEX_FILE", index.to_string_lossy().into_owned())];
    let result = async {
        if !git::run_env(dir, ["read-tree", "-m", &base, ours, theirs], &env)
            .await?
            .ok
        {
            return Ok(None);
        }
        let unmerged = git::run_env(dir, ["ls-files", "-u", "-z"], &env).await?;
        if !unmerged.ok {
            return Ok(None);
        }
        let mut conflicts: Vec<String> = unmerged
            .stdout
            .split('\0')
            .filter_map(|entry| {
                // `<mode> <object> <stage>\t<path>`
                entry.rsplit_once('\t').map(|(_, p)| p.to_string())
            })
            .filter(|p| !p.is_empty())
            .collect();
        conflicts.sort();
        conflicts.dedup();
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
    let _ = tokio::fs::remove_file(&index).await;
    result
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
}
