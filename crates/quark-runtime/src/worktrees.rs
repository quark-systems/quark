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
use quark_core::{CoreError, HostId, Result};
use tokio::sync::OnceCell;

use crate::exec::{Cmd, Exec};

const SEP: char = '~';
/// Cloning a large repo over a slow link takes a while.
const CLONE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// One clone per task under `~/.quark/work/<project>/<task>` on a host.
pub struct CloneWorktrees {
    remote: Arc<dyn Exec>,
    local: Arc<dyn Exec>,
    home: OnceCell<PathBuf>,
}

impl CloneWorktrees {
    /// Clones on `remote`; reads each repo's `origin` with `local`, where
    /// the primary checkouts are.
    pub fn new(remote: Arc<dyn Exec>, local: Arc<dyn Exec>) -> Self {
        Self {
            remote,
            local,
            home: OnceCell::new(),
        }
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

    /// What has not landed in the clone at `path`.
    pub async fn landed(&self, path: &Path) -> Result<LandedWork> {
        let script = r#"set -e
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
        self.remote
            .run(&Cmd::new(["rm", "-rf", &path.to_string_lossy()]))
            .await?
            .check(&format!("removing {}", path.display()))?;
        Ok(())
    }
}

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
        // A clone a crash left behind is reused; the branch is (re)made
        // from the base only when it does not exist yet.
        let script = r#"set -e
path="$1"; url="$2"; branch="$3"; base="$4"
if [ ! -d "$path/.git" ]; then
  rm -rf "$path"
  mkdir -p "$(dirname "$path")"
  git clone --quiet "$url" "$path"
fi
cd "$path"
if git rev-parse --verify --quiet "refs/heads/$branch" >/dev/null; then
  git checkout --quiet "$branch"
else
  if [ -z "$base" ]; then start=origin/HEAD
  elif git rev-parse --verify --quiet "origin/$base" >/dev/null; then start="origin/$base"
  else start="$base"; fi
  git checkout --quiet -b "$branch" "$start"
fi"#;
        self.remote
            .run(
                &Cmd::sh(
                    script,
                    [
                        path.to_string_lossy().into_owned(),
                        url,
                        request.branch.clone(),
                        request.base.clone().unwrap_or_default(),
                    ],
                )
                .timeout(CLONE_TIMEOUT),
            )
            .await?
            .check(&format!(
                "cloning {} for task {}",
                request.repo.display(),
                request.task
            ))?;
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
        // A merged pull request's commits were squashed or rebased on the
        // default branch; only uncommitted changes still matter.
        let work = self.landed(&worktree.path).await?;
        if work.uncommitted {
            return Ok(ReturnOutcome::Kept { work });
        }
        self.remove(&worktree.path).await?;
        Ok(ReturnOutcome::Returned)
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
            if known {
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
        assert!(r.get(&request(&w, Some("m2"))).await.is_err());
    }
}
