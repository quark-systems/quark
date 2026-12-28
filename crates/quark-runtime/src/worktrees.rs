//! Worktrees on worker hosts.
//!
//! [`CloneWorktrees`] gives a task on another machine its own clone of the
//! repo's `origin`, made and checked over [`Exec`]: the primary checkout is
//! on this machine, so there is nothing there to cut a linked worktree
//! from. [`RoutedWorktrees`] puts it beside this machine's own provider and
//! sends each request to the provider of its host, like
//! [`crate::RoutedSessions`] does for sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::worktree::{
    Holder, LandedWork, ProviderStatus, ReturnOutcome, Worktree, WorktreeProvider, WorktreeRequest,
};
use quark_core::{CoreError, HostId, ProjectId, Result};
use tokio::sync::OnceCell;

use crate::exec::{Cmd, Exec};

const SEP: char = '~';
/// Cloning a large repo over a slow link takes a while.
const CLONE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The credentials a Project's clones on worker hosts authenticate with.
#[async_trait]
pub trait CloneCredentials: Send + Sync {
    /// The GitHub token `project`'s clones fetch and push with, when one
    /// is kept.
    async fn github_token(&self, project: &ProjectId) -> Option<String>;

    /// Why GitHub refused `project`'s push to `origin`: the credential it
    /// went out with and the permission it lacks. `None` when unknown.
    async fn push_refused(&self, _project: &ProjectId, _origin: &str) -> Option<String> {
        None
    }
}

/// One clone per task under `~/.quark/work/<project>/<task>` on a host.
///
/// With [`CloneCredentials`], a Project's GitHub token is written to
/// `~/.quark/credentials/<project>/github-token` (0600) on the host and
/// each of the Project's clones reads it through a credential helper in its
/// own config, so one Project's token never serves another's clones.
pub struct CloneWorktrees {
    remote: Arc<dyn Exec>,
    local: Arc<dyn Exec>,
    home: OnceCell<PathBuf>,
    credentials: Option<Arc<dyn CloneCredentials>>,
}

impl CloneWorktrees {
    /// Clones on `remote`; reads each repo's `origin` with `local`, where
    /// the primary checkouts are.
    pub fn new(remote: Arc<dyn Exec>, local: Arc<dyn Exec>) -> Self {
        Self {
            remote,
            local,
            home: OnceCell::new(),
            credentials: None,
        }
    }

    /// Authenticate each Project's clones with its own credentials.
    pub fn with_credentials(mut self, credentials: Arc<dyn CloneCredentials>) -> Self {
        self.credentials = Some(credentials);
        self
    }

    async fn home(&self) -> Result<&PathBuf> {
        self.home
            .get_or_try_init(|| async {
                let out = self
                    .remote
                    .run(&Cmd::sh(r#"printf %s "$HOME""#, Vec::<String>::new()))
                    .await?
                    .check("reading the host's home")?;
                let home = PathBuf::from(out.stdout_str());
                if !home.is_absolute() {
                    return Err(CoreError::Backend(format!(
                        "the host's home is {home:?}, not an absolute path"
                    )));
                }
                Ok(home)
            })
            .await
    }

    async fn origin(&self, repo: &Path) -> Result<String> {
        let out = self
            .local
            .run(&Cmd::new([
                "git",
                "-C",
                &repo.to_string_lossy(),
                "remote",
                "get-url",
                "origin",
            ]))
            .await?
            .check(&format!("reading origin of {}", repo.display()))?;
        let url = out.stdout_str().trim().to_string();
        if url.is_empty() {
            return Err(CoreError::Invalid(format!(
                "{} has no origin",
                repo.display()
            )));
        }
        Ok(over_https(&url))
    }

    /// What has not landed in the clone at `path`. A clone that is gone
    /// (lost with its host) holds nothing: its last checkpoint stays on
    /// origin.
    pub async fn landed(&self, path: &Path) -> Result<LandedWork> {
        let script = r#"set -e
[ -d "$1" ] || { echo 0; echo 0; exit 0; }
cd "$1"
git status --porcelain | head -c 1 | wc -c
git rev-list --count HEAD --not --remotes"#;
        let out = self
            .remote
            .run(&Cmd::sh(script, [path.to_string_lossy().into_owned()]))
            .await?
            .check(&format!("checking {} for unlanded work", path.display()))?;
        let text = out.stdout_str();
        let mut lines = text.lines().map(str::trim);
        let uncommitted = lines
            .next()
            .and_then(|l| l.parse::<u32>().ok())
            .unwrap_or(1)
            > 0;
        let unpushed_commits = lines
            .next()
            .and_then(|l| l.parse().ok())
            .unwrap_or(u32::MAX);
        Ok(LandedWork {
            uncommitted,
            unpushed_commits,
        })
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        let home = self.home().await?;
        // Only ever a clone this provider made.
        if !path.starts_with(home.join(".quark").join("work")) {
            return Err(CoreError::Refused(format!(
                "{} is not a Quark clone",
                path.display()
            )));
        }
        // Its checkpoint on origin goes with it, only if it is the one this clone pushed or was
        // restored from: a newer one holds work this clone does not.
        let script = r#"cd "$1" 2>/dev/null || exit 0
task=$(basename "$1")
mine=$(git rev-parse -q --verify "refs/quark/wip-pushed/$task" 2>/dev/null) || exit 0
git push -q --no-verify --force-with-lease="refs/quark/wip/$task:$mine" origin ":refs/quark/wip/$task" 2>/dev/null || true"#;
        let _ = self
            .remote
            .run(
                &Cmd::sh(script, [path.to_string_lossy().into_owned()])
                    .timeout(Duration::from_secs(60)),
            )
            .await;
        self.remote
            .run(&Cmd::new(["rm", "-rf", &path.to_string_lossy()]))
            .await?
            .check(&format!("removing {}", path.display()))?;
        Ok(())
    }
}

/// Shell function `quark_tree`: the tree of the clone it runs in as it is
/// now, committed or not, without what `.gitignore` excludes. Built with a
/// scratch index, so the worker's own index is never touched. What a
/// checkpoint (`checkpoints.rs` in quarkd) commits.
pub const TREE_FN: &str = r#"quark_tree() {
  i="$(git rev-parse --git-dir)/quark-wip-index.$$"
  rm -f "$i"
  GIT_INDEX_FILE="$i" git read-tree HEAD && GIT_INDEX_FILE="$i" git add -A . && GIT_INDEX_FILE="$i" git write-tree
  r=$?
  rm -f "$i" "$i.lock"
  return $r
}
quark_commit() {
  git config user.email >/dev/null 2>&1 || export GIT_AUTHOR_NAME=Quark GIT_AUTHOR_EMAIL=quark@localhost \
    GIT_COMMITTER_NAME=Quark GIT_COMMITTER_EMAIL=quark@localhost
  git commit-tree "$1" -p HEAD -m "Quark checkpoint of $2"
}
"#;

/// File in a clone's git directory saying that its worker host went back to
/// an earlier snapshot, so the clone may be older than its checkpoint on
/// origin. Nothing is checkpointed from such a clone; taking it again
/// ([`CloneWorktrees`]) brings it up to its checkpoint and removes the file.
pub const WENT_BACK: &str = "quark-went-back";

/// Where on origin a checkpoint goes that a clone with other work replaces,
/// as `<this>/<task>/<commit>`: nothing checkpointed is ever overwritten.
pub const KEPT_REFS: &str = "refs/quark/wip-kept";

fn safe(s: &str) -> Result<&str> {
    let ok = !s.is_empty()
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(s)
    } else {
        Err(CoreError::Invalid(format!("{s:?} as a path part")))
    }
}

/// The line of git's output that says why a push was refused.
fn refusal_line<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let lines: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
    lines
        .iter()
        .find(|l| l.contains("Permission to") || l.contains("denied") || l.contains("not granted"))
        .or_else(|| lines.iter().find(|l| l.starts_with("fatal:")))
        .or(lines.first())
        .map(|l| {
            l.trim_start_matches("remote:")
                .trim()
                .chars()
                .take(300)
                .collect()
        })
}

/// A GitHub SSH remote as its HTTPS URL: a worker host has no SSH key for
/// GitHub, and its git authenticates over HTTPS with the host's token.
fn over_https(url: &str) -> String {
    let path = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("ssh://git@github.com/"));
    match path {
        Some(p) => format!("https://github.com/{p}"),
        None => url.to_string(),
    }
}

#[async_trait]
impl WorktreeProvider for CloneWorktrees {
    async fn get(&self, request: &WorktreeRequest) -> Result<Worktree> {
        let home = self.home().await?;
        let path = home
            .join(".quark")
            .join("work")
            .join(safe(request.project.as_str())?)
            .join(safe(request.task.as_str())?);
        let url = self.origin(&request.repo).await?;
        let project = safe(request.project.as_str())?;
        let token_file = home
            .join(".quark")
            .join("credentials")
            .join(project)
            .join("github-token");
        let token = match &self.credentials {
            Some(c) => c.github_token(&request.project).await,
            None => None,
        };
        // A clone a crash left behind is reused; the branch is (re)made
        // from the base only when it does not exist yet. The Project's
        // token (on stdin) is refreshed on every get, and is removed when
        // none is kept; the clone's helper reads it only while it exists.
        let script = r#"set -e
path="$1"; url="$2"; branch="$3"; base="$4"; tokens="$5"; has_token="$6"; task="$7"; kept="$8"; back="$9"
if [ "$has_token" = 1 ]; then
  (umask 077; mkdir -p "$(dirname "$tokens")"; cat > "$tokens")
else
  rm -f "$tokens"
fi
helper='!f() { test "$1" = get || exit 0; test -f "'"$tokens"'" || exit 0; echo username=x-access-token; printf "password=%s\n" "$(cat "'"$tokens"'")"; }; f'
fresh=0
if [ ! -d "$path/.git" ]; then
  rm -rf "$path"
  mkdir -p "$(dirname "$path")"
  git -c "credential.https://github.com.helper=$helper" clone --quiet "$url" "$path"
  fresh=1
fi
cd "$path"
git config "credential.https://github.com.helper" "$helper"
wip="refs/quark/wip-pushed/$task"
if [ -f ".git/$back" ]; then
  # The worker host went back to an earlier snapshot, and this clone with it. If origin has another
  # checkpoint than the one this clone knows, it is newer: put what is here aside, on origin too, and
  # carry on from that one. The host's sessions were ended, so any lock is a dead git's.
  rm -f .git/index.lock .git/HEAD.lock
  theirs=$(git ls-remote origin "refs/quark/wip/$task")
  theirs=$(printf %s "$theirs" | cut -f1)
  if [ -n "$theirs" ] && [ "$theirs" != "$(git rev-parse -q --verify "$wip" || true)" ]; then
    tree=$(quark_tree)
    old=$(quark_commit "$tree" "$task")
    git push -q --no-verify origin "$old:$kept/$task/$old"
    git fetch --quiet origin "+refs/quark/wip/$task:$wip"
    git reset --quiet --hard
    git clean -fdq
    git checkout --quiet -B "$branch" "$wip^"
    git read-tree -u --reset "$wip"
    git reset --quiet
    echo restored
  fi
  rm -f ".git/$back"
fi
if [ "$fresh" = 1 ] && git fetch --quiet origin "+refs/quark/wip/$task:$wip" 2>/dev/null; then
  # The task's clone was lost with its host: carry on from its last checkpoint (checkpoints.rs in
  # quarkd), its commits on the branch and its uncommitted files as they were.
  git checkout --quiet -B "$branch" "$wip^"
  git read-tree -u --reset "$wip"
  git reset --quiet
  fresh=0
  echo restored
elif [ "$fresh" = 0 ] && { git rev-parse --verify --quiet "refs/heads/$branch" >/dev/null || [ -n "$(git status --porcelain | head -c 1)" ]; }; then
  # The worker's own clone: left as it is, with whatever branch the worker has out and its uncommitted
  # work. Switching branches would refuse over that work, or move the worker off what it was doing.
  :
else
  if [ -z "$base" ]; then start=origin/HEAD
  elif git rev-parse --verify --quiet "origin/$base" >/dev/null; then start="origin/$base"
  else start="$base"; fi
  git checkout --quiet -b "$branch" "$start"
fi
# A new task's clone (not one restored from its checkpoint) checks that the task branch can be pushed before any work goes into it: a dry run
# asks GitHub for push access without changing anything there. A refused clone is removed, so taking it
# again (after the access is fixed) checks again.
if [ "$fresh" = 1 ]; then
  if ! out=$(GIT_TERMINAL_PROMPT=0 git push --dry-run --no-verify --quiet origin "HEAD:refs/heads/$branch" 2>&1); then
    case "$out" in
      *" 403"*|*"Permission to"*|*"denied to"*|*"not granted"*|*" 401"*|*"could not read Username"*|*"Authentication failed"*|*"Invalid username or token"*)
        cd /; rm -rf "$path"
        printf 'push-refused\n%s\n' "$out"
        exit 0 ;;
    esac
    printf 'push-check-inconclusive\n%s\n' "$out"
  fi
fi"#;
        let out = self
            .remote
            .run(
                &Cmd::sh(
                    &format!("{TREE_FN}{script}"),
                    [
                        path.to_string_lossy().into_owned(),
                        url.clone(),
                        request.branch.clone(),
                        request.base.clone().unwrap_or_default(),
                        token_file.to_string_lossy().into_owned(),
                        if token.is_some() { "1" } else { "0" }.to_string(),
                        request.task.to_string(),
                        KEPT_REFS.to_string(),
                        WENT_BACK.to_string(),
                    ],
                )
                .stdin(token.unwrap_or_default().into_bytes())
                .timeout(CLONE_TIMEOUT),
            )
            .await?
            .check(&format!(
                "cloning {} for task {}",
                request.repo.display(),
                request.task
            ))?;
        let text = out.stdout_str();
        let mut lines = text.lines().skip_while(|l| !l.starts_with("push-"));
        match lines.next() {
            Some("push-refused") => {
                let said = refusal_line(lines);
                let why = match &self.credentials {
                    Some(c) => c.push_refused(&request.project, &url).await,
                    None => None,
                };
                return Err(CoreError::Refused(format!(
                    "GitHub refuses pushes to {url}, so a worker could not push task branch {}{}. {}",
                    request.branch,
                    said.map(|s| format!(" (GitHub: {s})")).unwrap_or_default(),
                    why.unwrap_or_else(|| format!(
                        "The GitHub credential this Project pushes with needs Contents: write on {url}."
                    )),
                )));
            }
            Some("push-check-inconclusive") => {
                tracing::warn!(task = %request.task, said = ?refusal_line(lines), "could not check that the task branch can be pushed");
            }
            _ => {}
        }
        Ok(Worktree {
            id: path.to_string_lossy().into_owned(),
            path,
            repo: request.repo.clone(),
            branch: request.branch.clone(),
            holder: Holder::Task {
                task: request.task.clone(),
            },
        })
    }

    async fn return_worktree(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        let work = self.landed(&worktree.path).await?;
        if !work.is_landed() {
            return Ok(ReturnOutcome::Kept { work });
        }
        self.remove(&worktree.path).await?;
        Ok(ReturnOutcome::Returned)
    }

    async fn return_merged(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        // The merged pull request's own commits were pushed, so they do not
        // count as unpushed here even after a squash. One that does was
        // never pushed, and removing the clone would lose it: the merge may
        // have landed while the host was away and could not be asked.
        self.return_worktree(worktree).await
    }

    async fn discard_worktree(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        self.remove(&worktree.path).await?;
        Ok(ReturnOutcome::Returned)
    }

    async fn lease(&self, _request: &WorktreeRequest, _owner: &str) -> Result<Worktree> {
        Err(CoreError::Unsupported(
            "leases on a worker host's clones".into(),
        ))
    }

    async fn status(&self) -> Result<ProviderStatus> {
        Ok(ProviderStatus::default())
    }
}

/// Routes worktree requests to this machine's provider or a worker host's.
/// A remote worktree's id carries its host (`<host>~<id>`).
pub struct RoutedWorktrees {
    local: Arc<dyn WorktreeProvider>,
    hosts: RwLock<BTreeMap<HostId, Arc<dyn WorktreeProvider>>>,
}

impl RoutedWorktrees {
    pub fn new(local: Arc<dyn WorktreeProvider>) -> Self {
        Self {
            local,
            hosts: RwLock::default(),
        }
    }

    pub fn set_host(&self, host: HostId, provider: Arc<dyn WorktreeProvider>) {
        self.hosts.write().unwrap().insert(host, provider);
    }

    pub fn unset_host(&self, host: &HostId) {
        self.hosts.write().unwrap().remove(host);
    }

    fn provider(&self, host: &HostId) -> Result<Arc<dyn WorktreeProvider>> {
        self.hosts
            .read()
            .unwrap()
            .get(host)
            .cloned()
            .ok_or_else(|| CoreError::Backend(format!("worker host {host} is not connected")))
    }

    /// The provider for `worktree` and the worktree as that provider knows
    /// it.
    fn route(&self, worktree: &Worktree) -> Result<(Arc<dyn WorktreeProvider>, Worktree)> {
        if let Some((h, inner)) = worktree.id.split_once(SEP) {
            let host = HostId::from(h);
            let known = self.hosts.read().unwrap().contains_key(&host);
            // A clone's own id is its absolute path; this machine's pool ids
            // never are. With its host not connected it is out of reach,
            // not missing from this machine's pool.
            if known || inner.starts_with('/') {
                let mut w = worktree.clone();
                w.id = inner.to_string();
                return Ok((self.provider(&host)?, w));
            }
        }
        Ok((self.local.clone(), worktree.clone()))
    }
}

#[async_trait]
impl WorktreeProvider for RoutedWorktrees {
    async fn get(&self, request: &WorktreeRequest) -> Result<Worktree> {
        match &request.host {
            None => self.local.get(request).await,
            Some(host) => {
                let mut w = self.provider(host)?.get(request).await?;
                w.id = format!("{host}{SEP}{}", w.id);
                Ok(w)
            }
        }
    }

    async fn return_worktree(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        let (p, w) = self.route(worktree)?;
        p.return_worktree(&w).await
    }

    async fn return_merged(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        let (p, w) = self.route(worktree)?;
        p.return_merged(&w).await
    }

    async fn discard_worktree(&self, worktree: &Worktree) -> Result<ReturnOutcome> {
        let (p, w) = self.route(worktree)?;
        p.discard_worktree(&w).await
    }

    async fn lease(&self, request: &WorktreeRequest, owner: &str) -> Result<Worktree> {
        match &request.host {
            None => self.local.lease(request, owner).await,
            Some(host) => self.provider(host)?.lease(request, owner).await,
        }
    }

    async fn status(&self) -> Result<ProviderStatus> {
        self.local.status().await
    }
}

#[cfg(test)]
mod tests {
    use quark_core::{HostId, ProjectId, TaskId};

    use super::*;

    #[test]
    fn github_ssh_remotes_clone_over_https() {
        assert_eq!(
            over_https("git@github.com:mattsanchez/selah.git"),
            "https://github.com/mattsanchez/selah.git"
        );
        assert_eq!(
            over_https("ssh://git@github.com/o/r"),
            "https://github.com/o/r"
        );
        assert_eq!(over_https("/srv/r.git"), "/srv/r.git");
    }
    use crate::LocalRuntime;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// An origin, a primary checkout of it, and a fake host home.
    struct World {
        _dir: tempfile::TempDir,
        repo: PathBuf,
        home: PathBuf,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "--quiet", "--bare", "-b", "main"]);
        let repo = dir.path().join("repo");
        git(
            dir.path(),
            &["clone", "--quiet", origin.to_str().unwrap(), "repo"],
        );
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "a"]);
        git(&repo, &["push", "--quiet", "origin", "main"]);
        let home = dir.path().join("host-home");
        std::fs::create_dir_all(&home).unwrap();
        World {
            repo,
            home,
            _dir: dir,
        }
    }

    /// Runs commands locally with `$HOME` pointed at the fake host home.
    struct AtHome(LocalRuntime, PathBuf);

    #[async_trait]
    impl quark_core::host::Runtime for AtHome {
        fn kind(&self) -> quark_core::host::RuntimeKind {
            quark_core::host::RuntimeKind::Hosted
        }
        fn host(&self) -> &HostId {
            self.0.host()
        }
        async fn health(&self) -> Result<quark_core::host::Health> {
            Ok(quark_core::host::Health::Healthy)
        }
    }

    #[async_trait]
    impl Exec for AtHome {
        async fn run(&self, cmd: &Cmd) -> Result<crate::Output> {
            let mut cmd = cmd.clone();
            cmd.env
                .insert("HOME".into(), self.1.to_string_lossy().into_owned());
            for (k, v) in [
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@t"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@t"),
            ] {
                cmd.env.insert(k.into(), v.into());
            }
            self.0.run(&cmd).await
        }
    }

    fn provider(w: &World) -> CloneWorktrees {
        let local = Arc::new(LocalRuntime::new(HostId::from("mac")));
        CloneWorktrees::new(
            Arc::new(AtHome(
                LocalRuntime::new(HostId::from("m1")),
                w.home.clone(),
            )),
            local,
        )
    }

    fn request(w: &World, host: Option<&str>) -> WorktreeRequest {
        WorktreeRequest {
            project: ProjectId::from("p1"),
            task: TaskId::from("t1"),
            repo: w.repo.clone(),
            branch: "quark/t1".into(),
            base: Some("main".into()),
            host: host.map(HostId::from),
        }
    }

    #[tokio::test]
    async fn a_clone_per_task_kept_until_its_work_lands() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        assert_eq!(wt.path, w.home.join(".quark/work/p1/t1"));
        assert_eq!(
            git(&wt.path, &["branch", "--show-current"]).trim(),
            "quark/t1"
        );
        assert!(wt.path.join("a.txt").is_file());

        // Getting it again (after a crash) reuses the clone and branch.
        std::fs::write(wt.path.join("b.txt"), "b").unwrap();
        let again = p.get(&request(&w, None)).await.unwrap();
        assert_eq!(again.path, wt.path);
        assert!(wt.path.join("b.txt").is_file());

        // Uncommitted, then committed but unpushed: kept.
        assert!(matches!(
            p.return_worktree(&wt).await.unwrap(),
            ReturnOutcome::Kept { work } if work.uncommitted
        ));
        git(&wt.path, &["add", "."]);
        git(&wt.path, &["commit", "--quiet", "-m", "b"]);
        assert!(matches!(
            p.return_worktree(&wt).await.unwrap(),
            ReturnOutcome::Kept { work } if !work.uncommitted && work.unpushed_commits == 1
        ));
        // Pushed: removed.
        git(&wt.path, &["push", "--quiet", "origin", "quark/t1"]);
        assert_eq!(
            p.return_worktree(&wt).await.unwrap(),
            ReturnOutcome::Returned
        );
        assert!(!wt.path.exists());
    }

    #[tokio::test]
    async fn a_merged_clone_is_kept_only_for_work_never_pushed() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        let commit = |name: &str| {
            std::fs::write(wt.path.join(name), name).unwrap();
            git(&wt.path, &["add", "."]);
            git(&wt.path, &["commit", "--quiet", "-m", name]);
        };
        // Pushed for the pull request, then one more that never was.
        commit("b.txt");
        git(&wt.path, &["push", "--quiet", "origin", "quark/t1"]);
        commit("c.txt");
        assert!(matches!(
            p.return_merged(&wt).await.unwrap(),
            ReturnOutcome::Kept { work } if !work.uncommitted && work.unpushed_commits == 1
        ));
        assert!(wt.path.join("c.txt").is_file());
        // Only the pushed commit, on no default branch (a squash landed
        // it, and origin's branch is gone): given back.
        git(&wt.path, &["reset", "--quiet", "--hard", "HEAD^"]);
        let origin = w.repo.parent().unwrap().join("origin.git");
        git(&origin, &["branch", "-D", "quark/t1"]);
        assert_eq!(p.return_merged(&wt).await.unwrap(), ReturnOutcome::Returned);
        assert!(!wt.path.exists());
    }

    #[tokio::test]
    async fn a_clone_lost_with_its_host_is_given_back() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        std::fs::remove_dir_all(&wt.path).unwrap();
        assert_eq!(
            p.return_worktree(&wt).await.unwrap(),
            ReturnOutcome::Returned
        );
    }

    #[tokio::test]
    async fn a_lost_clone_comes_back_from_its_checkpoint() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        // A commit not pushed, then work not committed, then a checkpoint like quarkd's.
        std::fs::write(wt.path.join("b.txt"), "b").unwrap();
        git(&wt.path, &["add", "."]);
        git(&wt.path, &["commit", "--quiet", "-m", "b"]);
        let head = git(&wt.path, &["rev-parse", "HEAD"]);
        std::fs::write(wt.path.join("a.txt"), "changed").unwrap();
        std::fs::write(wt.path.join("c.txt"), "c").unwrap();
        git(&wt.path, &["add", "."]);
        git(&wt.path, &["commit", "--quiet", "-m", "checkpoint"]);
        git(
            &wt.path,
            &["push", "--quiet", "origin", "HEAD:refs/quark/wip/t1"],
        );

        // The host loses it; taking it again restores it.
        std::fs::remove_dir_all(&wt.path).unwrap();
        let back = p.get(&request(&w, None)).await.unwrap();
        assert_eq!(
            git(&back.path, &["branch", "--show-current"]).trim(),
            "quark/t1"
        );
        assert_eq!(git(&back.path, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            std::fs::read_to_string(back.path.join("a.txt")).unwrap(),
            "changed"
        );
        assert!(back.path.join("c.txt").is_file());
        assert!(!git(&back.path, &["status", "--porcelain"])
            .trim()
            .is_empty());

        // Gone for good: its checkpoint goes too.
        p.discard_worktree(&back).await.unwrap();
        let origin = w.repo.parent().unwrap().join("origin.git");
        assert!(git(&origin, &["for-each-ref", "refs/quark"])
            .trim()
            .is_empty());
    }

    #[tokio::test]
    async fn a_clone_that_went_back_in_time_comes_up_to_its_checkpoint_and_keeps_what_it_had() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        let origin = w.repo.parent().unwrap().join("origin.git");
        // The snapshot: some work, never checkpointed.
        std::fs::write(wt.path.join("a.txt"), "at the snapshot").unwrap();
        std::fs::write(wt.path.join("only-here.txt"), "x").unwrap();
        let snapshot = w.home.join("snapshot");
        let copy = |from: &Path, to: &Path| {
            let _ = std::fs::remove_dir_all(to);
            assert!(std::process::Command::new("cp")
                .arg("-a")
                .args([from, to])
                .status()
                .unwrap()
                .success());
        };
        copy(&wt.path, &snapshot);
        // Work after it, checkpointed as quarkd does.
        std::fs::remove_file(wt.path.join("only-here.txt")).unwrap();
        std::fs::write(wt.path.join("b.txt"), "b").unwrap();
        git(&wt.path, &["add", "."]);
        git(&wt.path, &["commit", "--quiet", "-m", "later"]);
        let head = git(&wt.path, &["rev-parse", "HEAD"]);
        std::fs::write(wt.path.join("a.txt"), "after it").unwrap();
        git(&wt.path, &["commit", "--quiet", "-am", "checkpoint"]);
        git(
            &wt.path,
            &["push", "--quiet", "origin", "HEAD:refs/quark/wip/t1"],
        );

        // The host crashes and comes back on the snapshot, a git command cut off half way.
        copy(&snapshot, &wt.path);
        std::fs::write(wt.path.join(".git/index.lock"), "").unwrap();
        std::fs::write(wt.path.join(".git").join(WENT_BACK), "").unwrap();
        let back = p.get(&request(&w, None)).await.unwrap();
        assert_eq!(git(&back.path, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            std::fs::read_to_string(back.path.join("a.txt")).unwrap(),
            "after it"
        );
        assert!(back.path.join("b.txt").is_file());
        assert!(!back.path.join("only-here.txt").exists());
        assert!(!back.path.join(".git").join(WENT_BACK).exists());
        // What the snapshot had is kept on origin.
        let kept = git(
            &origin,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/quark/wip-kept/t1",
            ],
        );
        assert_eq!(
            git(
                &origin,
                &["show", &format!("{}:only-here.txt", kept.trim())]
            ),
            "x"
        );

        // No newer checkpoint: the clone stays as it is.
        std::fs::write(back.path.join("a.txt"), "newest").unwrap();
        std::fs::write(back.path.join(".git").join(WENT_BACK), "").unwrap();
        p.get(&request(&w, None)).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(back.path.join("a.txt")).unwrap(),
            "newest"
        );
    }

    #[tokio::test]
    async fn giving_a_clone_back_leaves_a_newer_checkpoint_on_origin() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        git(
            &wt.path,
            &["update-ref", "refs/quark/wip-pushed/t1", "HEAD"],
        );
        std::fs::write(wt.path.join("b.txt"), "b").unwrap();
        git(&wt.path, &["add", "."]);
        git(&wt.path, &["commit", "--quiet", "-m", "newer"]);
        git(
            &wt.path,
            &["push", "--quiet", "origin", "HEAD:refs/quark/wip/t1"],
        );
        p.discard_worktree(&wt).await.unwrap();
        let origin = w.repo.parent().unwrap().join("origin.git");
        assert!(!git(&origin, &["for-each-ref", "refs/quark/wip/t1"])
            .trim()
            .is_empty());
    }

    #[tokio::test]
    async fn taking_a_clone_again_leaves_the_branch_and_work_its_worker_has_out() {
        let w = world();
        let p = provider(&w);
        let wt = p.get(&request(&w, None)).await.unwrap();
        // The worker moved to a branch of its own and has a change there
        // that the task branch's version of the file conflicts with.
        git(&wt.path, &["checkout", "--quiet", "-b", "mine"]);
        std::fs::write(wt.path.join("a.txt"), "committed on mine").unwrap();
        git(&wt.path, &["commit", "--quiet", "-am", "mine"]);
        std::fs::write(wt.path.join("a.txt"), "not committed").unwrap();
        let status = git(&wt.path, &["status", "--porcelain"]);

        p.get(&request(&w, None)).await.unwrap();
        assert_eq!(git(&wt.path, &["branch", "--show-current"]).trim(), "mine");
        assert_eq!(git(&wt.path, &["status", "--porcelain"]), status);

        // The same when the worker renamed the task's branch away.
        git(&wt.path, &["branch", "--quiet", "-D", "quark/t1"]);
        p.get(&request(&w, None)).await.unwrap();
        assert_eq!(git(&wt.path, &["branch", "--show-current"]).trim(), "mine");
        assert_eq!(
            std::fs::read_to_string(wt.path.join("a.txt")).unwrap(),
            "not committed"
        );
    }

    struct Tokens(Option<String>);

    #[async_trait]
    impl CloneCredentials for Tokens {
        async fn github_token(&self, project: &ProjectId) -> Option<String> {
            (project.as_str() == "p1").then(|| self.0.clone()).flatten()
        }
    }

    #[tokio::test]
    async fn a_projects_clones_authenticate_with_its_own_token() {
        use std::os::unix::fs::PermissionsExt;
        let w = world();
        let p = provider(&w).with_credentials(Arc::new(Tokens(Some("ghp_p1".into()))));
        let wt = p.get(&request(&w, None)).await.unwrap();
        let file = w.home.join(".quark/credentials/p1/github-token");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ghp_p1");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // The clone's own helper hands git the token for github.com.
        let out = std::process::Command::new("git")
            .args(["credential", "fill"])
            .current_dir(&wt.path)
            .env("HOME", &w.home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin
                    .take()
                    .unwrap()
                    .write_all(b"protocol=https\nhost=github.com\n\n")?;
                c.wait_with_output()
            })
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("username=x-access-token"), "{text}");
        assert!(text.contains("password=ghp_p1"), "{text}");

        // A token no longer kept is removed from the host.
        let p = provider(&w).with_credentials(Arc::new(Tokens(None)));
        p.get(&request(&w, None)).await.unwrap();
        assert!(!file.exists());
    }

    struct Explains;

    #[async_trait]
    impl CloneCredentials for Explains {
        async fn github_token(&self, _project: &ProjectId) -> Option<String> {
            None
        }
        async fn push_refused(&self, _project: &ProjectId, _origin: &str) -> Option<String> {
            Some(
                "The push went out with the Project's GitHub token. Missing: Contents: write."
                    .into(),
            )
        }
    }

    #[tokio::test]
    async fn a_task_whose_branch_cant_be_pushed_is_refused_before_any_work() {
        let w = world();
        let origin = w.repo.parent().unwrap().join("origin.git");
        // Pushes go somewhere that refuses them, the way GitHub words it; fetches still work.
        git(
            &w.home,
            &[
                "config",
                "--file",
                ".gitconfig",
                "url./nonexistent/Permission to p1 denied/.pushInsteadOf",
                &format!("{}/", origin.parent().unwrap().display()),
            ],
        );
        let p = provider(&w).with_credentials(Arc::new(Explains));
        let err = p.get(&request(&w, None)).await.unwrap_err().to_string();
        assert!(err.contains("GitHub refuses pushes to"), "{err}");
        assert!(err.contains("task branch quark/t1"), "{err}");
        assert!(err.contains("Permission to p1 denied"), "{err}");
        assert!(err.contains("Missing: Contents: write."), "{err}");
        // The clone is gone, so taking it again checks again.
        assert!(!w.home.join(".quark/work/p1/t1").exists());

        // Access fixed: the task gets its clone.
        std::fs::remove_file(w.home.join(".gitconfig")).unwrap();
        assert!(p.get(&request(&w, None)).await.is_ok());
    }

    #[tokio::test]
    async fn only_its_own_clones_are_removed() {
        let w = world();
        let p = provider(&w);
        let mut wt = p.get(&request(&w, None)).await.unwrap();
        wt.path = w.repo.clone();
        assert!(p.discard_worktree(&wt).await.is_err());
        assert!(w.repo.join("a.txt").is_file());
    }

    #[tokio::test]
    async fn routed_requests_go_to_their_host() {
        let w = world();
        let local = Arc::new(quark_core::fake::FakeWorktrees::new(w.home.join("local")));
        let r = RoutedWorktrees::new(local.clone());
        r.set_host(HostId::from("m1"), Arc::new(provider(&w)));
        let remote = r.get(&request(&w, Some("m1"))).await.unwrap();
        assert!(remote.id.starts_with("m1~"));
        assert!(remote.path.starts_with(&w.home));
        assert_eq!(
            r.discard_worktree(&remote).await.unwrap(),
            ReturnOutcome::Returned
        );
        assert!(!remote.path.exists());

        // Its host not connected: refused, never looked up in the local
        // pool, where missing would read as given back.
        let remote = r.get(&request(&w, Some("m1"))).await.unwrap();
        r.unset_host(&HostId::from("m1"));
        assert!(matches!(
            r.return_worktree(&remote).await,
            Err(CoreError::Backend(_))
        ));
        assert!(remote.path.exists());
        assert!(r.get(&request(&w, Some("m2"))).await.is_err());
    }
}
