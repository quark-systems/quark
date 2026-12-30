//! The forge reads the guard needs (a branch's tip, a commit's checks, and
//! how far a head is behind a base), a pull request's head, and the merge
//! itself.
//!
//! [`GhForge`] reads GitHub through the `gh` CLI, the same reads firstmate
//! makes, so it uses whatever account `gh` is logged in to. [`FakeForge`]
//! answers from memory for tests.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::{CoreError, Result};
use quark_gh::Gh;
use serde::{Deserialize, Serialize};

use crate::health::{CheckRun, CommitStatus};

/// A commit's check runs and statuses.
pub type Checks = (Vec<CheckRun>, Vec<CommitStatus>);

/// GitHub reads, by `owner/repo`.
#[async_trait]
pub trait Forge: Send + Sync {
    /// The tip commit of `branch`.
    async fn branch_tip(&self, repo: &str, branch: &str) -> Result<String>;

    /// The check runs and commit statuses on `sha`.
    async fn checks(&self, repo: &str, sha: &str) -> Result<(Vec<CheckRun>, Vec<CommitStatus>)>;

    /// How many commits of `base` the commit `head` lacks; 0 means `head`
    /// contains `base`.
    async fn behind_by(&self, repo: &str, base: &str, head: &str) -> Result<u64>;

    /// Pull request `number`'s head and state; [`CoreError::NotFound`] when
    /// the repo has no pull request with that number.
    async fn pull_request(&self, repo: &str, number: u64) -> Result<PullHead>;

    /// Merge pull request `number` only if its head is still `sha`; the
    /// forge refuses a head that moved since it was verified.
    async fn merge(&self, repo: &str, number: u64, sha: &str, method: MergeMethod) -> Result<()>;

    /// The merge methods `repo` allows, in [`MergeMethod::PREFERENCE`]
    /// order. A method the forge does not report on (the account cannot
    /// read the repository's settings) counts as allowed.
    async fn merge_methods(&self, repo: &str) -> Result<Vec<MergeMethod>>;

    /// `sha`'s first parent, subject and commit date in one read.
    async fn commit_detail(&self, repo: &str, sha: &str) -> Result<CommitDetail>;
}

/// One commit's first parent, subject and commit date.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub parent: Option<String>,
    pub subject: String,
    pub date: Option<String>,
}

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    Open,
    Closed,
    Merged,
}

/// A pull request's head as the forge reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullHead {
    /// The head commit.
    pub sha: String,
    /// The branch the head is on.
    pub branch: String,
    /// The branch it merges into.
    pub base: String,
    pub state: PullState,
}

/// How a pull request is merged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    /// firstmate's default.
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge => "merge",
            MergeMethod::Rebase => "rebase",
        }
    }

    /// The order an unrequested method is picked in: squash, then a merge
    /// commit, then rebase.
    pub const PREFERENCE: [MergeMethod; 3] =
        [MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase];

    /// The method to merge with: `requested` if the repository allows it,
    /// else the first allowed one in [`Self::PREFERENCE`] order. `Err`
    /// says why none fits: the requested method is not allowed, or none is.
    pub fn pick(
        requested: Option<MergeMethod>,
        allowed: &[MergeMethod],
    ) -> std::result::Result<MergeMethod, String> {
        let names = || {
            allowed
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        match requested {
            Some(m) if allowed.contains(&m) => Ok(m),
            Some(m) if allowed.is_empty() => Err(format!(
                "the repository allows no merge method, so it cannot merge with {}",
                m.as_str()
            )),
            Some(m) => Err(format!(
                "the repository does not allow {} merges; it allows {}",
                m.as_str(),
                names()
            )),
            None => Self::PREFERENCE
                .into_iter()
                .find(|m| allowed.contains(m))
                .ok_or_else(|| "the repository allows no merge method".to_string()),
        }
    }
}

/// `owner/repo` and the number of a GitHub pull request URL.
pub fn parse_pull_url(url: &str) -> Result<(String, u64)> {
    let bad = || CoreError::Invalid(format!("pull request {url:?}"));
    let rest = url
        .strip_prefix("https://github.com/")
        .ok_or_else(bad)?
        .trim_end_matches('/');
    let mut parts = rest.split('/');
    let (Some(owner), Some(name), Some("pull"), Some(n), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(bad());
    };
    let repo = format!("{owner}/{name}");
    check_repo(&repo)?;
    let number = n.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
    Ok((repo, number))
}

const GH_TIMEOUT: Duration = Duration::from_secs(30);

/// GitHub through `gh api`.
#[derive(Debug, Clone, Default)]
pub struct GhForge {
    gh: Gh,
}

impl GhForge {
    pub fn new(gh: impl Into<String>) -> Self {
        Self { gh: Gh::new(gh) }
    }

    async fn api<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let out = self.gh(&["api", path], path).await?;
        serde_json::from_slice(&out).map_err(|e| CoreError::Backend(format!("gh api {path}: {e}")))
    }

    /// Run `gh` with `args`: its stdout, or its first stderr line as the
    /// error, prefixed with `gh api <path>`. Goes first instead of
    /// during a rate-limit hold: these reads guard a merge, and a
    /// refused read answers at once rather than stalling the engine's
    /// turn for up to an hour.
    async fn gh(&self, args: &[&str], path: &str) -> Result<Vec<u8>> {
        let out = self
            .gh
            .run_now(args, GH_TIMEOUT)
            .await
            .map_err(|e| CoreError::Backend(format!("gh api {path}: {e}")))?;
        if !out.ok {
            return Err(CoreError::Backend(format!(
                "gh api {path}: {}",
                out.error().lines().next().unwrap_or("failed")
            )));
        }
        Ok(out.stdout)
    }
}

#[derive(Deserialize)]
struct CommitJson {
    sha: String,
}

#[derive(Deserialize)]
struct RunsJson {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct StatusJson {
    #[serde(default)]
    statuses: Option<Vec<CommitStatus>>,
}

#[derive(Deserialize)]
struct CompareJson {
    behind_by: u64,
}

#[derive(Deserialize)]
struct CommitDetailJson {
    #[serde(default)]
    parents: Vec<CommitJson>,
    #[serde(default)]
    commit: Option<CommitMetaJson>,
}

#[derive(Deserialize)]
struct CommitMetaJson {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    committer: Option<CommitterJson>,
}

#[derive(Deserialize)]
struct CommitterJson {
    #[serde(default)]
    date: Option<String>,
}

#[derive(Deserialize)]
struct RepoJson {
    allow_squash_merge: Option<bool>,
    allow_merge_commit: Option<bool>,
    allow_rebase_merge: Option<bool>,
}

impl RepoJson {
    /// The allowed methods; GitHub leaves the settings out for an account
    /// without push access, and those count as allowed.
    fn allowed(&self) -> Vec<MergeMethod> {
        MergeMethod::PREFERENCE
            .into_iter()
            .filter(|m| {
                match m {
                    MergeMethod::Squash => self.allow_squash_merge,
                    MergeMethod::Merge => self.allow_merge_commit,
                    MergeMethod::Rebase => self.allow_rebase_merge,
                }
                .unwrap_or(true)
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct PullJson {
    state: String,
    #[serde(default)]
    merged: bool,
    head: RefJson,
    base: RefJson,
}

#[derive(Deserialize)]
struct RefJson {
    #[serde(rename = "ref")]
    branch: String,
    sha: String,
}

#[async_trait]
impl Forge for GhForge {
    async fn branch_tip(&self, repo: &str, branch: &str) -> Result<String> {
        check_repo(repo)?;
        let c: CommitJson = self
            .api(&format!("repos/{repo}/commits/{}", urlencode(branch)))
            .await?;
        check_sha(&c.sha)?;
        Ok(c.sha)
    }

    async fn checks(&self, repo: &str, sha: &str) -> Result<(Vec<CheckRun>, Vec<CommitStatus>)> {
        // Always fresh: a merge decision reads checks right before it
        // merges. A cached answer can miss a check that appears later
        // or a rerun, and an empty or one-check list is not "finished".
        check_repo(repo)?;
        check_sha(sha)?;
        let runs: RunsJson = self
            .api(&format!(
                "repos/{repo}/commits/{sha}/check-runs?per_page=100"
            ))
            .await?;
        let status: StatusJson = self
            .api(&format!("repos/{repo}/commits/{sha}/status"))
            .await?;
        Ok((runs.check_runs, status.statuses.unwrap_or_default()))
    }

    async fn behind_by(&self, repo: &str, base: &str, head: &str) -> Result<u64> {
        check_repo(repo)?;
        check_sha(base)?;
        check_sha(head)?;
        if base == head {
            return Ok(0);
        }
        let c: CompareJson = self
            .api(&format!("repos/{repo}/compare/{base}...{head}"))
            .await?;
        Ok(c.behind_by)
    }

    async fn pull_request(&self, repo: &str, number: u64) -> Result<PullHead> {
        check_repo(repo)?;
        let read = self.api(&format!("repos/{repo}/pulls/{number}")).await;
        let p: PullJson = match read {
            // GitHub also answers 404 for a repo this account cannot read;
            // only when the repo itself reads is the pull request missing.
            Err(e)
                if e.to_string().contains("HTTP 404") && self.merge_methods(repo).await.is_ok() =>
            {
                return Err(CoreError::NotFound(format!("pull request {repo}#{number}")))
            }
            read => read?,
        };
        check_sha(&p.head.sha)?;
        Ok(PullHead {
            sha: p.head.sha,
            branch: p.head.branch,
            base: p.base.branch,
            state: match (p.merged, p.state.as_str()) {
                (true, _) => PullState::Merged,
                (false, "open") => PullState::Open,
                _ => PullState::Closed,
            },
        })
    }

    async fn merge(&self, repo: &str, number: u64, sha: &str, method: MergeMethod) -> Result<()> {
        check_repo(repo)?;
        check_sha(sha)?;
        let path = format!("repos/{repo}/pulls/{number}/merge");
        let sha = format!("sha={sha}");
        let method = format!("merge_method={}", method.as_str());
        let args = ["api", "-X", "PUT", &path, "-f", &sha, "-f", &method];
        self.gh(&args, &path).await.map(drop)
    }

    async fn merge_methods(&self, repo: &str) -> Result<Vec<MergeMethod>> {
        check_repo(repo)?;
        let r: RepoJson = self.api(&format!("repos/{repo}")).await?;
        Ok(r.allowed())
    }

    async fn commit_detail(&self, repo: &str, sha: &str) -> Result<CommitDetail> {
        check_repo(repo)?;
        check_sha(sha)?;
        let c: CommitDetailJson = self.api(&format!("repos/{repo}/commits/{sha}")).await?;
        let subject = c
            .commit
            .as_ref()
            .and_then(|m| m.message.as_deref())
            .and_then(|m| m.lines().next())
            .unwrap_or("")
            .to_string();
        Ok(CommitDetail {
            parent: c.parents.first().map(|p| p.sha.clone()),
            subject,
            date: c.commit.and_then(|m| m.committer).and_then(|c| c.date),
        })
    }
}

/// `owner/repo` with GitHub's safe characters only.
pub fn check_repo(repo: &str) -> Result<()> {
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if ok(owner) && ok(name) => Ok(()),
        _ => Err(CoreError::Invalid(format!("repository {repo:?}"))),
    }
}

fn check_sha(sha: &str) -> Result<()> {
    if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("commit {sha:?}")))
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Answers from memory. A read with no answer fails as a backend error, the
/// way an unreachable forge does.
#[derive(Debug, Default)]
pub struct FakeForge {
    tips: Mutex<HashMap<(String, String), String>>,
    checks: Mutex<HashMap<String, Checks>>,
    behind: Mutex<HashMap<(String, String), u64>>,
    pulls: Mutex<HashMap<(String, u64), PullHead>>,
    /// Pull requests the forge says do not exist.
    no_pulls: Mutex<HashSet<(String, u64)>>,
    merges: Mutex<Vec<(String, u64, String, MergeMethod)>>,
    reads: Mutex<usize>,
    failing: Mutex<usize>,
    /// Allowed merge methods by repo; a repo not set allows all three.
    methods: Mutex<HashMap<String, Vec<MergeMethod>>>,
    details: Mutex<HashMap<String, CommitDetail>>,
    /// Whether reading a repo's merge methods fails.
    methods_fail: Mutex<bool>,
    delay: Mutex<Duration>,
}

impl FakeForge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_tip(&self, repo: &str, branch: &str, sha: &str) {
        self.tips
            .lock()
            .unwrap()
            .insert((repo.into(), branch.into()), sha.into());
    }

    pub fn set_checks(&self, sha: &str, runs: Vec<CheckRun>, statuses: Vec<CommitStatus>) {
        self.checks
            .lock()
            .unwrap()
            .insert(sha.into(), (runs, statuses));
    }

    pub fn set_behind(&self, base: &str, head: &str, n: u64) {
        self.behind
            .lock()
            .unwrap()
            .insert((base.into(), head.into()), n);
    }

    pub fn set_pull(&self, repo: &str, number: u64, pull: PullHead) {
        self.pulls
            .lock()
            .unwrap()
            .insert((repo.into(), number), pull);
    }

    /// Answer that `repo` has no pull request `number`.
    pub fn set_no_pull(&self, repo: &str, number: u64) {
        self.no_pulls.lock().unwrap().insert((repo.into(), number));
    }

    /// Allow only `methods` on `repo`.
    pub fn set_merge_methods(&self, repo: &str, methods: &[MergeMethod]) {
        self.methods
            .lock()
            .unwrap()
            .insert(repo.into(), methods.to_vec());
    }

    /// Record `parent` as `sha`'s first parent (`None` for a root).
    pub fn set_parent(&self, sha: &str, parent: Option<&str>) {
        let mut details = self.details.lock().unwrap();
        let d = details.entry(sha.into()).or_default();
        d.parent = parent.map(str::to_string);
    }

    pub fn set_commit_info(&self, sha: &str, subject: &str, date: Option<&str>) {
        let mut details = self.details.lock().unwrap();
        let d = details.entry(sha.into()).or_default();
        d.subject = subject.into();
        d.date = date.map(str::to_string);
    }

    /// Answer every read after `delay`, to test callers that must not wait.
    pub fn slow(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    /// Make reading any repo's merge methods fail.
    pub fn fail_merge_methods(&self, fail: bool) {
        *self.methods_fail.lock().unwrap() = fail;
    }

    /// Merges made, oldest first: repo, number, head and method.
    pub fn merges(&self) -> Vec<(String, u64, String, MergeMethod)> {
        self.merges.lock().unwrap().clone()
    }

    /// How many reads were made.
    pub fn reads(&self) -> usize {
        *self.reads.lock().unwrap()
    }

    /// Make the next `n` reads fail, the way a forge that drops a request
    /// does, whatever answers are set.
    pub fn fail_reads(&self, n: usize) {
        *self.failing.lock().unwrap() = n;
    }

    async fn read(&self) -> Result<()> {
        *self.reads.lock().unwrap() += 1;
        {
            let mut failing = self.failing.lock().unwrap();
            if *failing > 0 {
                *failing -= 1;
                return Err(CoreError::Backend(
                    "fake forge: HTTP 502: Bad Gateway".into(),
                ));
            }
        }
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        Ok(())
    }
}

impl FakeForge {
    fn allowed(&self, repo: &str) -> Vec<MergeMethod> {
        self.methods
            .lock()
            .unwrap()
            .get(repo)
            .cloned()
            .unwrap_or_else(|| MergeMethod::PREFERENCE.to_vec())
    }
}

fn missing(what: String) -> CoreError {
    CoreError::Backend(format!("fake forge has no answer for {what}"))
}

#[async_trait]
impl Forge for FakeForge {
    async fn branch_tip(&self, repo: &str, branch: &str) -> Result<String> {
        self.read().await?;
        self.tips
            .lock()
            .unwrap()
            .get(&(repo.to_string(), branch.to_string()))
            .cloned()
            .ok_or_else(|| missing(format!("{repo} {branch}")))
    }

    async fn checks(&self, _repo: &str, sha: &str) -> Result<(Vec<CheckRun>, Vec<CommitStatus>)> {
        self.read().await?;
        self.checks
            .lock()
            .unwrap()
            .get(sha)
            .cloned()
            .ok_or_else(|| missing(format!("checks on {sha}")))
    }

    async fn behind_by(&self, _repo: &str, base: &str, head: &str) -> Result<u64> {
        self.read().await?;
        if base == head {
            return Ok(0);
        }
        self.behind
            .lock()
            .unwrap()
            .get(&(base.to_string(), head.to_string()))
            .copied()
            .ok_or_else(|| missing(format!("{base}...{head}")))
    }

    async fn pull_request(&self, repo: &str, number: u64) -> Result<PullHead> {
        self.read().await?;
        let key = (repo.to_string(), number);
        if self.no_pulls.lock().unwrap().contains(&key) {
            return Err(CoreError::NotFound(format!("pull request {repo}#{number}")));
        }
        self.pulls
            .lock()
            .unwrap()
            .get(&(repo.to_string(), number))
            .cloned()
            .ok_or_else(|| missing(format!("{repo}#{number}")))
    }

    /// Merges an open pull request whose head is `sha`, as GitHub does.
    async fn merge(&self, repo: &str, number: u64, sha: &str, method: MergeMethod) -> Result<()> {
        let mut pulls = self.pulls.lock().unwrap();
        let pull = pulls
            .get_mut(&(repo.to_string(), number))
            .ok_or_else(|| missing(format!("{repo}#{number}")))?;
        if pull.state != PullState::Open || pull.sha != sha {
            return Err(CoreError::Backend(format!(
                "{repo}#{number} is not open at {sha}"
            )));
        }
        let allowed = self.allowed(repo);
        if !allowed.contains(&method) {
            return Err(CoreError::Backend(format!(
                "{repo}: {} merges are not allowed on this repository",
                method.as_str()
            )));
        }
        pull.state = PullState::Merged;
        self.merges
            .lock()
            .unwrap()
            .push((repo.into(), number, sha.into(), method));
        Ok(())
    }

    async fn commit_detail(&self, _repo: &str, sha: &str) -> Result<CommitDetail> {
        self.read().await?;
        self.details
            .lock()
            .unwrap()
            .get(sha)
            .cloned()
            .ok_or_else(|| missing(format!("commit detail for {sha}")))
    }

    /// Not counted as a read, so it leaves [`FakeForge::fail_reads`] alone.
    async fn merge_methods(&self, repo: &str) -> Result<Vec<MergeMethod>> {
        if *self.methods_fail.lock().unwrap() {
            return Err(CoreError::Backend(
                "fake forge: HTTP 502: Bad Gateway".into(),
            ));
        }
        Ok(self.allowed(repo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn checks_are_read_fresh_every_time() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$2\" in\n\
                 *check-runs*) echo '{{\"check_runs\":[{{\"id\":1,\"name\":\"CI\",\"status\":\"completed\",\"conclusion\":\"success\"}}]}}';;\n\
                 *status) echo '{{\"statuses\":[]}}';;\nesac\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let forge = GhForge::new(script.display().to_string());
        let sha = "a".repeat(40);
        let first = forge.checks("acme/app", &sha).await.unwrap();
        let second = forge.checks("acme/app", &sha).await.unwrap();
        assert_eq!(first, second);
        // No cache: a merge decision never trusts a stored answer.
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 4);
    }

    #[test]
    fn validates_inputs() {
        assert!(check_repo("acme/app").is_ok());
        assert!(check_repo("acme/app.rs").is_ok());
        for bad in ["acme", "acme/app/x", "-x/app", "acme/..", "a b/c", "/app"] {
            assert!(check_repo(bad).is_err(), "{bad}");
        }
        assert!(check_sha(&"a".repeat(40)).is_ok());
        assert!(check_sha("abc").is_err());
        assert_eq!(urlencode("release/1.0"), "release%2F1.0");
    }

    #[test]
    fn parses_pull_request_urls() {
        for (url, n) in [
            ("https://github.com/acme/app/pull/12", 12),
            ("https://github.com/acme/app/pull/12/", 12),
        ] {
            assert_eq!(parse_pull_url(url).unwrap(), ("acme/app".to_string(), n));
        }
        for bad in [
            "https://gitlab.com/acme/app/pull/1",
            "https://github.com/acme/app/issues/1",
            "https://github.com/acme/app/pull/0",
            "https://github.com/acme/app/pull/x",
            "https://github.com/acme/app/pull/1/files",
            "https://github.com/../app/pull/1",
        ] {
            assert!(parse_pull_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn picks_an_allowed_merge_method() {
        use MergeMethod::*;
        let all = MergeMethod::PREFERENCE;
        assert_eq!(MergeMethod::pick(None, &all), Ok(Squash));
        assert_eq!(MergeMethod::pick(None, &[Merge, Rebase]), Ok(Merge));
        // A rebase-only repository.
        assert_eq!(MergeMethod::pick(None, &[Rebase]), Ok(Rebase));
        assert_eq!(MergeMethod::pick(Some(Rebase), &all), Ok(Rebase));
        let err = MergeMethod::pick(Some(Squash), &[Rebase]).unwrap_err();
        assert!(err.contains("does not allow squash"), "{err}");
        assert!(err.contains("allows rebase"), "{err}");
        assert!(MergeMethod::pick(None, &[]).is_err());
    }

    #[test]
    fn reads_allowed_methods_from_repo_settings() {
        let r: RepoJson = serde_json::from_str(
            r#"{"allow_squash_merge":false,"allow_merge_commit":false,"allow_rebase_merge":true}"#,
        )
        .unwrap();
        assert_eq!(r.allowed(), vec![MergeMethod::Rebase]);
        // Without push access GitHub leaves the settings out.
        let r: RepoJson = serde_json::from_str("{}").unwrap();
        assert_eq!(r.allowed(), MergeMethod::PREFERENCE.to_vec());
    }

    #[test]
    fn parses_a_real_commit_answer() {
        // Shortened from `gh api repos/quark-systems/quark/commits/290542d4`:
        // the message and date live under `commit`, the parent at top level.
        let json = r#"{"sha":"290542d4a30cf2c6170aa12544dc5cc139adcb72","message":null,"parents":[{"sha":"044d90829c323b70eb10938de1a0629a71940ba7"}],"commit":{"message":"Never park a worker silently after a read message or running command (quark-564) (#924)\n\nBody.","committer":{"date":"2026-12-29T23:54:51Z"}}}"#;
        let c: CommitDetailJson = serde_json::from_str(json).unwrap();
        assert_eq!(c.parents[0].sha, "044d90829c323b70eb10938de1a0629a71940ba7");
        assert_eq!(
            c.commit.as_ref().unwrap().message.as_deref().unwrap().lines().next(),
            Some("Never park a worker silently after a read message or running command (quark-564) (#924)")
        );
        assert_eq!(
            c.commit.unwrap().committer.unwrap().date.as_deref(),
            Some("2026-12-29T23:54:51Z")
        );
    }
}
