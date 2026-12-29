//! Reads pull requests from their forge.
//!
//! The engine records which pull request a task opened; the forge has
//! everything else (state, checks, reviews, diff). [`GhForge`] reads GitHub
//! through the `gh` CLI, so it uses the account `gh` is logged in to and
//! needs no token of its own. [`StubForge`] serves canned answers for tests
//! and for running the daemon without `gh`.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_gh::Gh;
use quark_systems::{
    Check, CheckStatus, ChecksState, DiffSide, ForgeRepository, Mergeability, PrComment,
    PrCommentKind, PrFileSide, PullRequestState, Review, ReviewDecision, ReviewState,
};
use serde::Deserialize;

/// Largest diff returned, in bytes; the rest is cut and flagged.
pub const MAX_PATCH_BYTES: usize = 2 * 1024 * 1024;

const GH_TIMEOUT: Duration = Duration::from_secs(30);

/// Fields read with `gh pr view --json`.
const GH_FIELDS: &str =
    "number,title,body,state,isDraft,author,headRefName,baseRefName,headRefOid,\
mergeable,reviewDecision,additions,deletions,changedFiles,createdAt,updatedAt,mergedAt,\
closedAt,statusCheckRollup,reviews,reactionGroups";

/// Which pull request a URL names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrRef {
    /// `github` or `gitlab`.
    pub provider: &'static str,
    pub host: String,
    /// Repository path, e.g. `owner/repo`.
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    /// Parses a GitHub pull request URL (`https://host/owner/repo/pull/N`) or
    /// a GitLab merge request URL (`https://host/group/repo/-/merge_requests/N`).
    pub fn parse(url: &str) -> Option<PrRef> {
        let rest = url.strip_prefix("https://")?;
        let rest = rest.split(['?', '#']).next()?.trim_end_matches('/');
        let (host, path) = rest.split_once('/')?;
        if host.is_empty() || path.split('/').any(str::is_empty) {
            return None;
        }
        let number = |n: &str| n.parse::<u64>().ok().filter(|n| *n > 0);
        if let Some((repo, n)) = path.rsplit_once("/-/merge_requests/") {
            return Some(PrRef {
                provider: "gitlab",
                host: host.into(),
                repo: repo.into(),
                number: number(n)?,
            });
        }
        let (repo, n) = path.rsplit_once("/pull/")?;
        if repo.split('/').count() != 2 {
            return None;
        }
        Some(PrRef {
            provider: "github",
            host: host.into(),
            repo: repo.into(),
            number: number(n)?,
        })
    }
}

/// Whether one inline review thread is resolved on the forge, keyed
/// by the REST id of its first comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadResolved {
    pub thread_id: String,
    pub resolved: bool,
}

/// What changed between two heads of a pull request: how many
/// commits, and which files with their line counts. Never a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compare {
    pub commits: usize,
    pub files: Vec<CompareFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareFile {
    pub filename: String,
    pub additions: u64,
    pub deletions: u64,
}

/// One reaction on a pull request, as the forge reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReaction {
    /// Forge login of whoever reacted.
    pub user: String,
    /// The reaction, e.g. `+1` for a thumbs up.
    pub content: String,
    pub created_at: Option<String>,
}

/// A pull request as the forge reports it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgePr {
    pub title: String,
    /// The description, Markdown; empty when it has none.
    pub body: String,
    pub author: Option<String>,
    pub state: PullRequestState,
    pub head_ref: Option<String>,
    pub base_ref: Option<String>,
    pub head_sha: Option<String>,
    pub mergeable: Mergeability,
    pub review_decision: ReviewDecision,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    pub opened_at: Option<String>,
    pub updated_at: Option<String>,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub checks: Vec<Check>,
    pub reviews: Vec<Review>,
    /// Every comment, on the conversation and inline; `None` when they were
    /// not read, which keeps the ones recorded.
    pub comments: Option<Vec<PrComment>>,
    /// Reactions on the pull request, read with its comments; `None`
    /// when they were not read, which keeps the ones recorded.
    pub reactions: Option<Vec<PrReaction>>,
    /// Which inline review threads are resolved; `None` when they were
    /// not read, which keeps the ones recorded.
    pub thread_resolved: Option<Vec<ThreadResolved>>,
    /// The repository's default branch, where a change has landed; `None`
    /// when it was not read, which keeps the one recorded.
    pub default_branch: Option<String>,
}

impl ForgePr {
    pub fn checks_state(&self) -> ChecksState {
        checks_state(&self.checks)
    }
}

/// One state for a set of checks: any failure fails, else anything
/// unfinished is pending, else a cancelled check is its own state (it
/// stopped before it finished and says nothing about the change, so it
/// is neither failing nor passing). The statuses Quark's own review
/// loop posts are left out: the loop itself tells the worker and holds
/// the merge.
pub fn checks_state(checks: &[Check]) -> ChecksState {
    let checks: Vec<&Check> = checks
        .iter()
        .filter(|c| !quark_verify::health::is_own_status(&c.name))
        .collect();
    if checks.is_empty() {
        ChecksState::None
    } else if checks.iter().any(|c| c.status == CheckStatus::Failure) {
        ChecksState::Failing
    } else if checks.iter().any(|c| c.status == CheckStatus::Pending) {
        ChecksState::Pending
    } else if checks.iter().any(|c| c.status == CheckStatus::Cancelled) {
        ChecksState::Cancelled
    } else {
        ChecksState::Passing
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("{0} pull requests are not supported yet")]
    Unsupported(&'static str),
    #[error("gh is not installed or not on PATH")]
    Missing,
    #[error("gh failed: {0}")]
    Command(String),
    /// GitHub is limiting requests (a 403/429 with its rate-limit
    /// words), so the call was refused by the allowance, not by the
    /// sign-in. Typed, so callers never guess from the message text;
    /// the message carries until when.
    #[error("{0}")]
    RateLimited(String),
    /// The repository can be read and has no such pull request.
    #[error("{0} does not exist")]
    NotFound(String),
    #[error("could not parse the forge's answer: {0}")]
    Parse(String),
}

#[async_trait]
pub trait Forge: Send + Sync {
    /// Marks `url` watched for the merge cooldown, so a forge that
    /// reads reactions and thread resolution can fetch them for it.
    fn watch_cooldown(&self, url: &str, cooldown: bool, reviewer: bool);

    /// Re-reads which inline threads of `url` are resolved, throttled
    /// by the forge; `None` when throttled or the read failed.
    async fn thread_resolution_now(&self, _url: &str) -> Option<Vec<ThreadResolved>> {
        None
    }

    /// The pull request at `url` as it is now. A background read during
    /// a rate-limit hold answers at once instead of running `gh`.
    async fn pull_request(&self, url: &str) -> Result<ForgePr, ForgeError>;

    /// As [`Forge::pull_request`], but for what a person is waiting on
    /// (a merge click): it goes first during a hold.
    async fn pull_request_now(&self, url: &str) -> Result<ForgePr, ForgeError> {
        self.pull_request(url).await
    }

    /// Where the pull request at `url` comes from. Cheaper than
    /// [`Forge::pull_request`] where the forge can answer it alone.
    async fn pull_request_head(&self, url: &str) -> Result<PrHead, ForgeError> {
        let pr = self.pull_request(url).await?;
        Ok(PrHead {
            branch: pr.head_ref,
            sha: pr.head_sha,
        })
    }

    /// The default branch of the repository the pull request at `url`
    /// belongs to; `None` when the forge cannot say.
    async fn default_branch(&self, _url: &str) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }

    /// The pull request's whole unified diff, cut at [`MAX_PATCH_BYTES`].
    /// Returns the patch and whether it was cut.
    async fn diff(&self, url: &str) -> Result<(String, bool), ForgeError>;

    /// What changed between two heads of the pull request at `url`:
    /// commit count and files with line counts, never a diff. `None`
    /// when the forge cannot say (no answer, a range it cannot read).
    async fn compare(
        &self,
        _url: &str,
        _from: &str,
        _to: &str,
    ) -> Result<Option<Compare>, ForgeError> {
        Ok(None)
    }

    /// Whether `head` was already pushed when the pull request was
    /// last marked ready: the push that made `head` the head is not
    /// later than the last `ready_for_review` event. `Some(true)`
    /// only when both times are known and the push is strictly
    /// earlier; `Some(false)` when the push is later or the same
    /// second, and `None` when the forge cannot say (no push entry
    /// for `head`, no ready event, a fork that cannot be read).
    /// The caller treats `None` and `Some(false)` alike: the
    /// approved head is unknown.
    async fn ready_head_approved(
        &self,
        _url: &str,
        _head: &str,
    ) -> Result<Option<bool>, ForgeError> {
        Ok(None)
    }

    /// Repositories the forge account owns, collaborates on or reaches
    /// through its organizations, most recently pushed first.
    /// `refresh` skips any recently cached answer.
    async fn repositories(&self, refresh: bool) -> Result<Vec<ForgeRepository>, ForgeError>;

    /// The bytes of `path` on one side of the pull request at `url`: the
    /// head at `head_sha`, or the base where the head branched from
    /// `base_ref`. At most `max` bytes, and whether it was cut there;
    /// `None` when the file does not exist on that side.
    async fn file(
        &self,
        url: &str,
        file: &FileRef<'_>,
        max: usize,
    ) -> Result<Option<(Vec<u8>, bool)>, ForgeError>;

    /// The names of the directories in `path` at commit `sha` of the
    /// repository the pull request at `url` belongs to; none when there is
    /// no such path.
    async fn directories(
        &self,
        _url: &str,
        _sha: &str,
        _path: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Ok(Vec::new())
    }

    /// Close the pull request at `url` without merging it. Closing one that
    /// is already closed is a no-op.
    async fn close(&self, _url: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Command(
            "this forge cannot close pull requests".into(),
        ))
    }

    /// The URLs of the pull requests, open or not, whose head is `branch`
    /// of `repo` (its web URL, `https://host/owner/name`), newest first.
    /// A forge that cannot say answers none.
    async fn pull_requests_for_branch(
        &self,
        _repo: &str,
        _branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Ok(Vec::new())
    }

    /// Make the pull request at `url` a draft, or mark it ready for review.
    /// One that already is stays as it is.
    async fn set_draft(&self, _url: &str, _draft: bool) -> Result<(), ForgeError> {
        Err(ForgeError::Command(
            "this forge cannot change drafts".into(),
        ))
    }

    /// Post a review on the pull request at `url`. A forge that
    /// refuses to request changes (GitHub, from the pull request's own
    /// author) gets it as a comment, and one that refuses the inline
    /// comments gets them in the review's body.
    async fn post_review(
        &self,
        _url: &str,
        _review: &NewReview,
    ) -> Result<PostedReview, ForgeError> {
        Err(ForgeError::Command("this forge cannot post reviews".into()))
    }

    /// Dismiss a review that asked for changes, once they are made: a later
    /// comment does not lift it.
    async fn dismiss_review(&self, _url: &str, _id: u64, _message: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Command(
            "this forge cannot dismiss reviews".into(),
        ))
    }

    /// Comment on the pull request at `url`; the comment's web URL.
    async fn post_comment(&self, _url: &str, _body: &str) -> Result<String, ForgeError> {
        Err(ForgeError::Command(
            "this forge cannot post comments".into(),
        ))
    }

    /// Set a status on commit `sha` of the repository the pull request at
    /// `url` belongs to. The newest one per context counts.
    async fn set_status(
        &self,
        _url: &str,
        _sha: &str,
        _status: &NewStatus,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Command(
            "this forge cannot set commit statuses".into(),
        ))
    }
}

/// A review to post.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewReview {
    /// The commit it reviewed.
    pub commit: String,
    pub body: String,
    /// Ask for changes, rather than only comment.
    pub request_changes: bool,
    /// Comments on lines the diff shows on its new side.
    pub comments: Vec<NewInlineComment>,
}

/// A review as the forge took it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostedReview {
    pub id: u64,
    pub url: String,
    /// Whether it asks for changes; the forge may have allowed only a comment.
    pub requested_changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInlineComment {
    pub path: String,
    /// The line in the head's version of the file.
    pub line: u64,
    pub body: String,
}

impl NewReview {
    /// The body GitHub's REST API takes.
    fn payload(&self, request_changes: bool, inline: bool) -> serde_json::Value {
        let mut body = self.body.clone();
        let comments: Vec<serde_json::Value> = if inline {
            self.comments
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "path": c.path, "line": c.line, "side": "RIGHT", "body": c.body
                    })
                })
                .collect()
        } else {
            for c in &self.comments {
                body.push_str(&format!("\n\n`{}:{}`: {}", c.path, c.line, c.body));
            }
            Vec::new()
        };
        serde_json::json!({
            "commit_id": self.commit,
            "event": if request_changes { "REQUEST_CHANGES" } else { "COMMENT" },
            "body": body,
            "comments": comments,
        })
    }
}

/// A commit status to set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStatus {
    /// Its name, such as `quark/review`.
    pub context: String,
    pub state: StatusState,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Pending,
    Success,
    Failure,
    /// It could not be decided.
    Error,
}

impl StatusState {
    fn as_str(self) -> &'static str {
        match self {
            StatusState::Pending => "pending",
            StatusState::Success => "success",
            StatusState::Failure => "failure",
            StatusState::Error => "error",
        }
    }
}

/// GitHub's limit on a status description, in characters.
const MAX_STATUS: usize = 140;

/// `s` in at most `max` characters, cut with an ellipsis.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// A pull request's head.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PrHead {
    #[serde(rename = "headRefName")]
    pub branch: Option<String>,
    #[serde(rename = "headRefOid")]
    pub sha: Option<String>,
}

/// `https://host/owner/name` as its host, owner and name.
pub fn repo_parts(repo: &str) -> Option<(&str, &str, &str)> {
    let rest = repo.strip_prefix("https://")?.trim_end_matches('/');
    let mut it = rest.splitn(3, '/');
    let (host, owner, name) = (it.next()?, it.next()?, it.next()?);
    if host.is_empty() || owner.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some((host, owner, name))
}

/// One version of one file of a pull request.
#[derive(Debug, Clone, Copy)]
pub struct FileRef<'a> {
    pub path: &'a str,
    pub side: PrFileSide,
    pub head_sha: &'a str,
    pub base_ref: &'a str,
}

/// A repository list and when gh answered it.
type CachedRepos = (std::time::Instant, Vec<ForgeRepository>);

/// How long a repository list is reused before gh is asked again.
const REPOS_TTL: Duration = Duration::from_secs(120);

/// How many repositories are listed at most.
pub const MAX_REPOSITORIES: usize = 1000;

/// Review-thread pages read for one pull request at most (100 threads
/// a page): past this the read gives up and keeps what is stored,
/// rather than holding a merge on a partial answer.
const MAX_THREAD_PAGES: usize = 10;

/// Parses `gh api --paginate user/repos`: one JSON array per page,
/// concatenated.
pub fn parse_gh_repos(out: &[u8]) -> Result<Vec<ForgeRepository>, ForgeError> {
    let mut repos = Vec::new();
    for page in serde_json::Deserializer::from_slice(out).into_iter::<Vec<ForgeRepository>>() {
        repos.extend(page.map_err(|e| ForgeError::Parse(e.to_string()))?);
    }
    repos.truncate(MAX_REPOSITORIES);
    Ok(repos)
}

/// Parses one page of `gh api installation/repositories`: what a GitHub
/// App installation token may list (it cannot call `user/repos`).
pub fn parse_installation_repos(out: &[u8]) -> Result<Vec<ForgeRepository>, ForgeError> {
    #[derive(serde::Deserialize)]
    struct Page {
        repositories: Vec<ForgeRepository>,
    }
    let page: Page = serde_json::from_slice(out).map_err(|e| ForgeError::Parse(e.to_string()))?;
    Ok(page.repositories)
}

/// Whether gh was refused because its token is a GitHub App's (on a
/// Quark Cluster, the org's installation token).
fn is_app_token_refusal(e: &ForgeError) -> bool {
    matches!(e, ForgeError::Command(m) if m.contains("Resource not accessible by integration"))
}

/// Comments read for a pull request, with the `updatedAt` read with them.
type CachedComments = (
    Option<String>,
    Vec<PrComment>,
    Option<Vec<PrReaction>>,
    Option<Vec<ThreadResolved>>,
);

/// GitHub through the `gh` CLI.
#[derive(Debug, Clone)]
pub struct GhForge {
    gh: Gh,
    repos: std::sync::Arc<Mutex<Option<CachedRepos>>>,
    /// Default branches by `host/owner/repo`; a repository's rarely changes.
    default_branches: std::sync::Arc<Mutex<HashMap<String, String>>>,
    /// Comments by pull request URL, with the `updatedAt` they were read
    /// at: a pull request whose `updatedAt` has not moved has the same
    /// comments, so the three REST lists are not read again.
    comments: std::sync::Arc<Mutex<HashMap<String, CachedComments>>>,
    /// Last thumbs-up count seen in `reactionGroups`, by pull request
    /// URL: a change means the reactions were re-read below.
    reaction_counts: std::sync::Arc<Mutex<HashMap<String, u32>>>,
    /// Pull requests whose cooldown is on, and whose named reviewer
    /// is set, by URL. Reactions and thread resolution are read only
    /// for watched pull requests, so a Project without the cooldown
    /// pays nothing for them.
    cooldown_watched: std::sync::Arc<Mutex<HashSet<String>>>,
    reviewer_watched: std::sync::Arc<Mutex<HashSet<String>>>,
    /// When thread resolution was last re-read out of band, by URL.
    last_thread_fetch: std::sync::Arc<Mutex<HashMap<String, std::time::Instant>>>,
    /// When a cached pull request was last re-read because a watched
    /// part (reactions or thread resolution) was missing from it: a
    /// failed read keeps the part missing, so this throttles the
    /// retry to at most once every five minutes.
    missing_tried: std::sync::Arc<Mutex<HashMap<String, std::time::Instant>>>,
    /// When a reactions re-read after a thumbs-up count moved last
    /// failed, by URL. Kept apart from `missing_tried`: a failed
    /// thread-resolution read must not suppress a reactions
    /// re-read, and a failed reactions read must not suppress a
    /// thread-resolution retry.
    reaction_tried: std::sync::Arc<Mutex<HashMap<String, std::time::Instant>>>,
}

impl Default for GhForge {
    fn default() -> Self {
        Self::new("gh")
    }
}

impl GhForge {
    /// The signed-in user's repositories, or with `installation` those of
    /// the GitHub App installation gh's token belongs to.
    async fn list_repos(&self, installation: bool) -> Result<Vec<ForgeRepository>, ForgeError> {
        let pages = MAX_REPOSITORIES / 100;
        let mut repos = Vec::new();
        for page in 1..=pages {
            let path = if installation {
                format!("installation/repositories?per_page=100&page={page}")
            } else {
                format!(
                    "user/repos?per_page=100&sort=pushed&affiliation=owner,collaborator,organization_member&page={page}"
                )
            };
            let (out, cut) = self.run_now(&["api", &path]).await?;
            if cut {
                return Err(ForgeError::Parse("answer too large".into()));
            }
            let got = if installation {
                parse_installation_repos(&out)?
            } else {
                parse_gh_repos(&out)?
            };
            let last = got.len() < 100;
            repos.extend(got);
            if last {
                break;
            }
        }
        repos.truncate(MAX_REPOSITORIES);
        Ok(repos)
    }

    pub fn new(gh: impl Into<String>) -> Self {
        Self {
            gh: Gh::new(gh),
            repos: Default::default(),
            default_branches: Default::default(),
            comments: Default::default(),
            reaction_counts: Default::default(),
            cooldown_watched: Default::default(),
            reviewer_watched: Default::default(),
            last_thread_fetch: Default::default(),
            missing_tried: Default::default(),
            reaction_tried: Default::default(),
        }
    }

    fn github(url: &str) -> Result<(), ForgeError> {
        match PrRef::parse(url) {
            Some(r) if r.provider == "github" => Ok(()),
            Some(r) => Err(ForgeError::Unsupported(r.provider)),
            None => Err(ForgeError::Parse(format!("not a pull request URL: {url}"))),
        }
    }

    /// Runs gh and returns stdout, cut at `max` bytes, and whether it was cut.
    async fn run(&self, args: &[&str], max: usize) -> Result<(Vec<u8>, bool), ForgeError> {
        self.run_with(args, None, max).await
    }

    /// The error for a failed `gh` answer: a rate limit is its own
    /// kind, so a caller never mistakes it for a sign-in problem.
    fn failed(answer: quark_gh::Answer) -> ForgeError {
        if answer.rate_limited {
            ForgeError::RateLimited(answer.error())
        } else {
            ForgeError::Command(answer.error())
        }
    }

    /// The error for a `gh` run that did not answer: a background call
    /// refused by a hold keeps its type and its until text.
    fn gh_error(e: quark_gh::Error) -> ForgeError {
        match e {
            quark_gh::Error::Missing => ForgeError::Missing,
            quark_gh::Error::Limiting(m) => ForgeError::RateLimited(m),
            e => ForgeError::Command(e.to_string()),
        }
    }

    /// As [`GhForge::run`], but going first during a
    /// shared rate-limit hold: what a person is waiting on.
    async fn run_now(&self, args: &[&str]) -> Result<(Vec<u8>, bool), ForgeError> {
        self.run_now_capped(args, usize::MAX).await
    }

    async fn run_now_capped(
        &self,
        args: &[&str],
        max: usize,
    ) -> Result<(Vec<u8>, bool), ForgeError> {
        let answer = self
            .gh
            .run_now_with(args, None, max, GH_TIMEOUT)
            .await
            .map_err(Self::gh_error)?;
        if !answer.ok {
            return Err(Self::failed(answer));
        }
        Ok((answer.stdout, answer.cut))
    }

    /// As [`GhForge::run`], with `input` on gh's stdin.
    async fn run_with(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        max: usize,
    ) -> Result<(Vec<u8>, bool), ForgeError> {
        let answer = self
            .gh
            .run_with(args, input, max, GH_TIMEOUT)
            .await
            .map_err(Self::gh_error)?;
        if !answer.ok {
            return Err(Self::failed(answer));
        }
        Ok((answer.stdout, answer.cut))
    }
}

impl GhForge {
    /// Every comment on the pull request at `url`: its conversation
    /// comments and its inline review comments, through the REST API. The
    /// reviews are read too, to name each inline comment's review by the id
    /// `gh pr view` gives it. Reactions and thread resolution ride the
    /// same read, and only for a watched pull request (see
    /// [`GhForge::watch_cooldown`]): they cost no extra request on a
    /// refresh whose `updatedAt` has not moved, and a pull request with
    /// no cooldown on pays for neither.
    async fn comments(
        &self,
        url: &str,
        priority: bool,
    ) -> Result<
        (
            Vec<PrComment>,
            Option<Vec<PrReaction>>,
            Option<Vec<ThreadResolved>>,
        ),
        ForgeError,
    > {
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let page = |path: String| {
            let host = r.host.clone();
            async move {
                let (out, cut) = if priority {
                    self.run_now(&["api", "--hostname", &host, "--paginate", &path])
                        .await?
                } else {
                    self.run(
                        &["api", "--hostname", &host, "--paginate", &path],
                        16 * 1024 * 1024,
                    )
                    .await?
                };
                if cut {
                    return Err(ForgeError::Parse("answer too large".into()));
                }
                Ok(out)
            }
        };
        let base = format!("repos/{}", r.repo);
        let issue = page(format!("{base}/issues/{}/comments?per_page=100", r.number)).await?;
        let inline = page(format!("{base}/pulls/{}/comments?per_page=100", r.number)).await?;
        let reviews = page(format!("{base}/pulls/{}/reviews?per_page=100", r.number)).await?;
        let comments = parse_gh_comments(&issue, &inline, &reviews)?;
        let reactions = if self.reviewer_watched.lock().unwrap().contains(url) {
            // A failed reactions read keeps the comments: a thumbs up only
            // ends a cooldown early, never holds anything up.
            match page(format!("{base}/issues/{}/reactions?per_page=100", r.number)).await {
                // A parse error is "not read", like a failed request:
                // an empty list here would replace the stored
                // reactions with none.
                Ok(out) => match parse_gh_reactions(&out) {
                    Ok(reactions) => Some(reactions),
                    Err(e) => {
                        tracing::debug!(pr = url, error = %e, "pull request reactions not read");
                        None
                    }
                },
                Err(e) => {
                    tracing::debug!(pr = url, error = %e, "pull request reactions not read");
                    None
                }
            }
        } else {
            None
        };
        let thread_resolved = if self.cooldown_watched.lock().unwrap().contains(url) {
            if comments.iter().any(|c| c.kind == PrCommentKind::Inline) {
                self.thread_resolution(&r, priority).await
            } else {
                // Read, and there is nothing to resolve.
                Some(Vec::new())
            }
        } else {
            None
        };
        Ok((comments, reactions, thread_resolved))
    }

    /// Which inline review threads of `r` are resolved, through the
    /// GraphQL API: the REST comment lists carry no resolved state.
    /// `None` on any failure, which keeps the ones recorded; a page
    /// that fails after earlier ones is `None` too, not the partial
    /// answer gathered so far.
    async fn thread_resolution(&self, r: &PrRef, priority: bool) -> Option<Vec<ThreadResolved>> {
        let (owner, repo) = r.repo.split_once('/')?;
        let query = "query($owner:String!,$repo:String!,$number:Int!,$after:String){ repository(owner:$owner,name:$repo){ pullRequest(number:$number){ reviewThreads(first:100,after:$after){ pageInfo{ hasNextPage endCursor } nodes { isResolved comments(first:1){ nodes { id } } } } } } }";
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_THREAD_PAGES {
            let mut args: Vec<String> = vec![
                "api".into(),
                "--hostname".into(),
                r.host.clone(),
                "graphql".into(),
                "-f".into(),
                format!("query={query}"),
                "-f".into(),
                format!("owner={owner}"),
                "-f".into(),
                format!("repo={repo}"),
                "-F".into(),
                format!("number={}", r.number),
            ];
            if let Some(cursor) = &after {
                args.push("-f".into());
                args.push(format!("after={cursor}"));
            }
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let (out, cut) = if priority {
                self.run_now(&arg_refs).await
            } else {
                self.run(&arg_refs, 16 * 1024 * 1024).await
            }
            .ok()?;
            if cut {
                return None;
            }
            let (threads, next) = parse_thread_resolution(&out).ok()?;
            all.extend(threads);
            match next {
                Some(cursor) => after = Some(cursor),
                None => return Some(all),
            }
        }
        // More pages than the cap: a partial answer would hold (or
        // release) a merge on threads never seen.
        None
    }
}

impl GhForge {
    /// `method` a REST path of the pull request's host with a JSON body.
    async fn send(
        &self,
        host: &str,
        method: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, ForgeError> {
        let args = [
            "api",
            "--hostname",
            host,
            "-X",
            method,
            path,
            "--input",
            "-",
        ];
        let input = body.to_string();
        let out = self
            .gh
            .run_now_with(&args, Some(input.as_bytes()), 4 * 1024 * 1024, GH_TIMEOUT)
            .await
            .map_err(Self::gh_error)?;
        if !out.ok {
            return Err(Self::failed(out));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| ForgeError::Parse(e.to_string()))
    }
}

/// The `html_url` of what a write made.
fn html_url(v: &serde_json::Value) -> String {
    v["html_url"].as_str().unwrap_or_default().to_string()
}

/// Whether GitHub understood the request and refused what it asks, such as
/// changes requested on one's own pull request.
fn is_unprocessable(e: &ForgeError) -> bool {
    matches!(e, ForgeError::Command(m) if m.contains("HTTP 422"))
}

/// Percent-encodes one path segment or ref for a REST path.
fn path_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A comment as the REST API reports it, on the conversation or inline.
#[derive(Deserialize)]
struct RestComment {
    id: u64,
    node_id: Option<String>,
    user: Option<GhLogin>,
    #[serde(default)]
    body: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    html_url: Option<String>,
    // Inline only.
    pull_request_review_id: Option<u64>,
    path: Option<String>,
    line: Option<u64>,
    original_line: Option<u64>,
    side: Option<String>,
    commit_id: Option<String>,
    in_reply_to_id: Option<u64>,
}

#[derive(Deserialize)]
struct RestReview {
    id: u64,
    node_id: Option<String>,
}

/// Concatenated pages of one REST list.
fn rest_pages<T: serde::de::DeserializeOwned>(out: &[u8]) -> Result<Vec<T>, ForgeError> {
    let mut items = Vec::new();
    for page in serde_json::Deserializer::from_slice(out).into_iter::<Vec<T>>() {
        items.extend(page.map_err(|e| ForgeError::Parse(e.to_string()))?);
    }
    Ok(items)
}

/// GitHub's answer for a number the repository has no pull request under.
/// A repository this account cannot read answers with another error
/// (`Could not resolve to a Repository`), which stays as it is: the pull
/// request may well exist.
fn no_such_pull_request(url: &str, e: ForgeError) -> ForgeError {
    match e {
        ForgeError::Command(m) if m.contains("Could not resolve to a PullRequest") => {
            ForgeError::NotFound(url.to_string())
        }
        e => e,
    }
}

/// Parses the REST lists of a pull request's conversation comments, inline
/// comments and reviews (each `gh api --paginate` output) into comments.
/// Comment ids are the forge's node ids; an inline comment's `review_id` is
/// its review's node id, as `gh pr view` names reviews.
pub fn parse_gh_comments(
    issue: &[u8],
    inline: &[u8],
    reviews: &[u8],
) -> Result<Vec<PrComment>, ForgeError> {
    let reviews: HashMap<u64, String> = rest_pages::<RestReview>(reviews)?
        .into_iter()
        .filter_map(|r| Some((r.id, r.node_id?)))
        .collect();
    let inline: Vec<RestComment> = rest_pages(inline)?;
    let node_of: HashMap<u64, String> = inline
        .iter()
        .map(|c| (c.id, c.node_id.clone().unwrap_or_else(|| c.id.to_string())))
        .collect();
    let comment = |c: RestComment, kind: PrCommentKind| PrComment {
        id: c.node_id.unwrap_or_else(|| c.id.to_string()),
        kind,
        author: c.user.map(|u| u.login),
        body: c.body.unwrap_or_default(),
        created_at: c.created_at,
        updated_at: c.updated_at,
        url: c.html_url,
        review_id: c
            .pull_request_review_id
            .map(|r| reviews.get(&r).cloned().unwrap_or_else(|| r.to_string())),
        path: c.path,
        line: c.line,
        original_line: c.original_line,
        side: c.side.as_deref().map(|s| match s {
            "LEFT" => DiffSide::Old,
            _ => DiffSide::New,
        }),
        commit: c.commit_id,
        in_reply_to: c
            .in_reply_to_id
            .map(|r| node_of.get(&r).cloned().unwrap_or_else(|| r.to_string())),
    };
    let mut out: Vec<PrComment> = rest_pages::<RestComment>(issue)?
        .into_iter()
        .map(|c| comment(c, PrCommentKind::Conversation))
        .collect();
    out.extend(
        inline
            .into_iter()
            .map(|c| comment(c, PrCommentKind::Inline)),
    );
    Ok(out)
}

/// Parses `gh api .../issues/{n}/reactions` output.
pub fn parse_gh_reactions(out: &[u8]) -> Result<Vec<PrReaction>, ForgeError> {
    #[derive(Deserialize)]
    struct RestReaction {
        user: Option<GhLogin>,
        content: String,
        created_at: Option<String>,
    }
    let rows: Vec<RestReaction> = rest_pages(out)?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            r.user.map(|u| PrReaction {
                user: u.login,
                content: r.content,
                created_at: r.created_at,
            })
        })
        .collect())
}

/// The thumbs-up count in a `gh pr view --json reactionGroups`
/// answer: `THUMBS_UP` is the group's content (not `+1`), and no
/// group at all means 0. `None` when the answer does not parse or
/// carries no `reactionGroups` list.
fn thumbs_up_count(out: &[u8]) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_slice(out).ok()?;
    let groups = v.get("reactionGroups")?.as_array()?;
    groups
        .iter()
        .find(|g| g.get("content").and_then(serde_json::Value::as_str) == Some("THUMBS_UP"))
        .and_then(|g| g.get("users"))
        .and_then(|u| u.get("totalCount"))
        .and_then(serde_json::Value::as_u64)
        .map(|n| n as u32)
        .or(Some(0))
}

/// Parses one `gh api graphql` reviewThreads page into which threads
/// are resolved, keyed by the first comment's node id, and the cursor
/// for the next page when one follows.
pub fn parse_thread_resolution(
    out: &[u8],
) -> Result<(Vec<ThreadResolved>, Option<String>), ForgeError> {
    #[derive(Deserialize)]
    struct GqlResponse {
        data: GqlData,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlData {
        repository: Option<GqlRepository>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlRepository {
        pull_request: Option<GqlPullRequest>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlPullRequest {
        review_threads: GqlThreads,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlThreads {
        nodes: Vec<GqlThread>,
        #[serde(default)]
        page_info: Option<GqlPageInfo>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlPageInfo {
        has_next_page: bool,
        end_cursor: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlThread {
        is_resolved: bool,
        comments: GqlComments,
    }
    #[derive(Deserialize)]
    struct GqlComments {
        nodes: Vec<GqlComment>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GqlComment {
        // The GraphQL node id: the same `id` the REST comment lists
        // carry as `node_id`, which `conversation` keys threads by.
        id: String,
    }
    let response: GqlResponse =
        serde_json::from_slice(out).map_err(|e| ForgeError::Parse(e.to_string()))?;
    let (threads, next) = response
        .data
        .repository
        .and_then(|r| r.pull_request)
        .map(|pr| {
            let page_info = pr.review_threads.page_info;
            let nodes = pr.review_threads.nodes;
            (
                nodes,
                page_info
                    .filter(|p| p.has_next_page)
                    .and_then(|p| p.end_cursor),
            )
        })
        .unwrap_or_default();
    Ok((
        threads
            .into_iter()
            .filter_map(|th| {
                th.comments
                    .nodes
                    .into_iter()
                    .next()
                    .map(|c| ThreadResolved {
                        thread_id: c.id,
                        resolved: th.is_resolved,
                    })
            })
            .collect(),
        next,
    ))
}

#[test]
fn parses_thread_resolution_in_camel_case() {
    let out = br#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
        {"isResolved":true,"comments":{"nodes":[{"id":"RC_101"}]}},
        {"isResolved":false,"comments":{"nodes":[{"id":"RC_102"}]}}
    ]}}}}}"#;
    assert_eq!(
        parse_thread_resolution(out).unwrap(),
        (
            vec![
                ThreadResolved {
                    thread_id: "RC_101".into(),
                    resolved: true
                },
                ThreadResolved {
                    thread_id: "RC_102".into(),
                    resolved: false
                },
            ],
            None,
        )
    );
}

#[test]
fn parses_thread_resolution_next_page_cursor() {
    // Shape of a real `gh api graphql` page: pageInfo carries the
    // cursor for the next page of reviewThreads.
    let out = br#"{"data":{"repository":{"pullRequest":{"reviewThreads":{
        "pageInfo":{"hasNextPage":true,"endCursor":"CURSOR1"},
        "nodes":[{"isResolved":true,"comments":{"nodes":[{"id":"PRRC_1"}]}}]
    }}}}}"#;
    let (threads, next) = parse_thread_resolution(out).unwrap();
    assert_eq!(
        threads,
        vec![ThreadResolved {
            thread_id: "PRRC_1".into(),
            resolved: true
        }]
    );
    assert_eq!(next.as_deref(), Some("CURSOR1"));
    // The last page has no cursor, even with an endCursor present.
    let out = br#"{"data":{"repository":{"pullRequest":{"reviewThreads":{
        "pageInfo":{"hasNextPage":false,"endCursor":"CURSOR1"},
        "nodes":[]}}}}}
    "#;
    assert_eq!(parse_thread_resolution(out).unwrap(), (vec![], None));
}

#[test]
fn parses_gh_reactions_across_paginate_pages() {
    // `gh api --paginate` prints one JSON array per page, concatenated;
    // the first row is shaped like the real answer for PR 828.
    let out = br#"[{"id":789669902,"node_id":"REA_lAHOU3yOTs8AAAABs0CqwM4vEWgO",
        "user":{"login":"chatgpt-codex-connector[bot]","id":199175422},
        "content":"+1","created_at":"2026-12-27T02:48:01Z"}]
        [{"id":1,"user":{"login":"matt"},"content":"hooray",
        "created_at":"2026-12-27T03:00:00Z"}]"#;
    assert_eq!(
        parse_gh_reactions(out).unwrap(),
        vec![
            PrReaction {
                user: "chatgpt-codex-connector[bot]".into(),
                content: "+1".into(),
                created_at: Some("2026-12-27T02:48:01Z".into()),
            },
            PrReaction {
                user: "matt".into(),
                content: "hooray".into(),
                created_at: Some("2026-12-27T03:00:00Z".into()),
            },
        ]
    );
    assert!(parse_gh_reactions(b"{").is_err());
}

impl GhForge {
    async fn pull_request_priority(
        &self,
        url: &str,
        priority: bool,
    ) -> Result<ForgePr, ForgeError> {
        Self::github(url)?;
        let args = ["pr", "view", url, "--json", GH_FIELDS];
        let (out, cut) = if priority {
            self.run_now(&args).await
        } else {
            self.run(&args, 16 * 1024 * 1024).await
        }
        .map_err(|e| no_such_pull_request(url, e))?;
        if cut {
            return Err(ForgeError::Parse("answer too large".into()));
        }
        let mut pr = parse_gh_view(&out)?;
        // A new reaction does not always move `updatedAt` (PR 828: the
        // thumbs up came 3 s after the last `updatedAt`), so a watched
        // pull request whose thumbs-up count moved re-reads its
        // reactions even when `updatedAt` is unchanged. The count
        // comes from the `pr view` call already made.
        let current_count = thumbs_up_count(&out);
        let thumbs_moved = self.reviewer_watched.lock().unwrap().contains(url)
            && matches!(
                (current_count, self.reaction_counts.lock().unwrap().get(url).copied()),
                (Some(count), Some(seen)) if count != seen
            );
        // Closed pull requests never change: drop their cached comments.
        if pr.state.is_final() {
            self.comments.lock().unwrap().remove(url);
            return Ok(pr);
        }
        // Comments are a second read: a failure keeps the ones recorded.
        // `pr view` still runs every time (checks and reviews stay fresh);
        // only the three comment lists are skipped while a known
        // `updatedAt` is unchanged, since GitHub moves it on any new
        // comment or push. A missing `updatedAt` never counts as unchanged.
        let cached = self
            .comments
            .lock()
            .unwrap()
            .get(url)
            .and_then(|(at, c, r, tr)| match (at, &pr.updated_at) {
                (Some(at), Some(now)) if at == now => Some((c.clone(), r.clone(), tr.clone())),
                _ => None,
            });
        if let Some((c, r, tr)) = cached {
            // A watched pull request whose reactions or thread
            // resolution were never read (the setting was turned on
            // after the cache was filled) reads them now.
            let missing_watched = (self.reviewer_watched.lock().unwrap().contains(url)
                && r.is_none())
                || (self.cooldown_watched.lock().unwrap().contains(url) && tr.is_none());
            let missing_try_due = if missing_watched {
                let mut tried = self.missing_tried.lock().unwrap();
                match tried.get(url) {
                    Some(at) if at.elapsed() < Duration::from_secs(300) => false,
                    _ => {
                        tried.insert(url.to_string(), Instant::now());
                        true
                    }
                }
            } else {
                false
            };
            // A moved thumbs-up count whose re-read failed (the count
            // is stored only after a reactions read succeeds) stays
            // moved: retry that too at most every five minutes, or
            // every refresh re-reads all the comment lists.
            // Only a failed read records a try (below, with the
            // missing parts): recording here would throttle the
            // next count change too, even after a successful read.
            let thumbs_try_due = if thumbs_moved {
                !self
                    .reaction_tried
                    .lock()
                    .unwrap()
                    .get(url)
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(300))
            } else {
                false
            };
            if !(thumbs_moved && thumbs_try_due) && (!missing_watched || !missing_try_due) {
                pr.comments = Some(c);
                pr.reactions = r;
                pr.thread_resolved = tr;
                return Ok(pr);
            }
        }
        match self.comments(url, priority).await {
            Ok((c, r, tr)) => {
                if pr.updated_at.is_some() {
                    self.comments.lock().unwrap().insert(
                        url.to_string(),
                        (pr.updated_at.clone(), c.clone(), r.clone(), tr.clone()),
                    );
                }
                // The count is stored only now that the reactions
                // were read: storing it on the `pr view` alone would
                // mean a failed reactions read is never retried.
                if r.is_some() {
                    if let Some(count) = current_count {
                        self.reaction_counts
                            .lock()
                            .unwrap()
                            .insert(url.to_string(), count);
                    }
                }
                // A watched part that came back missing was tried
                // now: record it, so the next refresh waits out the
                // five minutes instead of re-reading at once.
                if (self.reviewer_watched.lock().unwrap().contains(url) && r.is_none())
                    || (self.cooldown_watched.lock().unwrap().contains(url) && tr.is_none())
                {
                    self.missing_tried
                        .lock()
                        .unwrap()
                        .insert(url.to_string(), Instant::now());
                }
                // A failed reactions read throttles only the next
                // thumbs-up re-read; see `reaction_tried`.
                if self.reviewer_watched.lock().unwrap().contains(url) && r.is_none() {
                    self.reaction_tried
                        .lock()
                        .unwrap()
                        .insert(url.to_string(), Instant::now());
                }
                pr.comments = Some(c);
                pr.reactions = r;
                pr.thread_resolved = tr;
            }
            Err(e) => tracing::debug!(pr = url, error = %e, "pull request comments not read"),
        }
        Ok(pr)
    }
}

/// Whether `head` was already pushed when the pull request was
/// last marked ready: the newest push that made `head` the head
/// is strictly before the ready time. RFC 3339 timestamps in the
/// same form compare as text; the newest push wins whatever
/// order the activity came in, so a head pushed, replaced and
/// pushed back again is judged by its latest push. `None` when
/// there is no push time for the head or no ready time: the
/// approved head is unknown. Equal seconds count as unknown.
fn ready_head_answer(push_times: &[&str], ready_at: Option<&str>) -> Option<bool> {
    let ready_at = ready_at?;
    let pushed_at = push_times.iter().max()?;
    Some(pushed_at < &ready_at)
}

#[async_trait]
impl Forge for GhForge {
    fn watch_cooldown(&self, url: &str, cooldown: bool, reviewer: bool) {
        if cooldown {
            self.cooldown_watched
                .lock()
                .unwrap()
                .insert(url.to_string());
        } else {
            self.cooldown_watched.lock().unwrap().remove(url);
        }
        if reviewer {
            self.reviewer_watched
                .lock()
                .unwrap()
                .insert(url.to_string());
        } else {
            self.reviewer_watched.lock().unwrap().remove(url);
        }
    }

    async fn thread_resolution_now(&self, url: &str) -> Option<Vec<ThreadResolved>> {
        if !self.cooldown_watched.lock().unwrap().contains(url) {
            return None;
        }
        {
            let last = self.last_thread_fetch.lock().unwrap();
            if last
                .get(url)
                .is_some_and(|at| at.elapsed() < Duration::from_secs(300))
            {
                return None;
            }
        }
        // The try is recorded before the fetch, so a failed read
        // is retried no sooner than the next five minutes.
        self.last_thread_fetch
            .lock()
            .unwrap()
            .insert(url.to_string(), Instant::now());
        let r = PrRef::parse(url)?;
        let resolved = self.thread_resolution(&r, false).await?;
        // Put the fresh answer in the comment cache too, so the next
        // refresh within the throttle window does not bring the old
        // one back.
        if let Some(entry) = self.comments.lock().unwrap().get_mut(url) {
            entry.3 = Some(resolved.clone());
        }
        Some(resolved)
    }

    async fn close(&self, url: &str) -> Result<(), ForgeError> {
        Self::github(url)?;
        self.run_now(&["pr", "close", url]).await.map(drop)
    }

    async fn set_draft(&self, url: &str, draft: bool) -> Result<(), ForgeError> {
        Self::github(url)?;
        let args: &[&str] = if draft {
            &["pr", "ready", url, "--undo"]
        } else {
            &["pr", "ready", url]
        };
        self.run_now(args).await.map(drop)
    }

    async fn post_review(&self, url: &str, review: &NewReview) -> Result<PostedReview, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path = format!("repos/{}/pulls/{}/reviews", r.repo, r.number);
        // GitHub refuses the whole review for one thing it does not take
        // (changes requested on the author's own pull request, a line the
        // diff does not show) without a reliable word on which.
        let mut tries = vec![(review.request_changes, true)];
        if !review.comments.is_empty() {
            tries.push((review.request_changes, false));
        }
        if review.request_changes {
            tries.push((false, true));
            if !review.comments.is_empty() {
                tries.push((false, false));
            }
        }
        let mut refused = None;
        for (request_changes, inline) in tries {
            let body = review.payload(request_changes, inline);
            match self.send(&r.host, "POST", &path, &body).await {
                Ok(v) => {
                    return Ok(PostedReview {
                        id: v["id"].as_u64().unwrap_or_default(),
                        url: html_url(&v),
                        requested_changes: request_changes,
                    })
                }
                Err(e) if is_unprocessable(&e) => refused = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(refused.expect("at least one try"))
    }

    async fn dismiss_review(&self, url: &str, id: u64, message: &str) -> Result<(), ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path = format!(
            "repos/{}/pulls/{}/reviews/{id}/dismissals",
            r.repo, r.number
        );
        let body = serde_json::json!({ "message": message, "event": "DISMISS" });
        self.send(&r.host, "PUT", &path, &body).await.map(drop)
    }

    async fn post_comment(&self, url: &str, body: &str) -> Result<String, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path = format!("repos/{}/issues/{}/comments", r.repo, r.number);
        let v = self
            .send(&r.host, "POST", &path, &serde_json::json!({ "body": body }))
            .await?;
        Ok(html_url(&v))
    }

    async fn set_status(&self, url: &str, sha: &str, status: &NewStatus) -> Result<(), ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path = format!("repos/{}/statuses/{}", r.repo, path_escape(sha));
        let body = serde_json::json!({
            "context": status.context,
            "state": status.state.as_str(),
            "description": clip(&status.description, MAX_STATUS),
        });
        self.send(&r.host, "POST", &path, &body).await.map(drop)
    }

    async fn pull_requests_for_branch(
        &self,
        repo: &str,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        let (host, owner, name) =
            repo_parts(repo).ok_or_else(|| ForgeError::Parse(format!("not a repo URL: {repo}")))?;
        if host != "github.com" && !host.starts_with("github.") {
            return Err(ForgeError::Unsupported("gitlab"));
        }
        let path = format!(
            "repos/{owner}/{name}/pulls?state=all&per_page=20&head={}",
            path_escape(&format!("{owner}:{branch}"))
        );
        let (out, _) = self
            .run(
                &["api", "--hostname", host, &path, "--jq", ".[].html_url"],
                256 * 1024,
            )
            .await?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .map(str::trim)
            .filter(|l| PrRef::parse(l).is_some())
            .map(str::to_string)
            .collect())
    }

    async fn pull_request(&self, url: &str) -> Result<ForgePr, ForgeError> {
        self.pull_request_priority(url, false).await
    }

    async fn pull_request_now(&self, url: &str) -> Result<ForgePr, ForgeError> {
        self.pull_request_priority(url, true).await
    }

    async fn pull_request_head(&self, url: &str) -> Result<PrHead, ForgeError> {
        Self::github(url)?;
        let args = ["pr", "view", url, "--json", "headRefName,headRefOid"];
        let (out, _) = self
            .run(&args, 64 * 1024)
            .await
            .map_err(|e| no_such_pull_request(url, e))?;
        serde_json::from_slice(&out).map_err(|e| ForgeError::Parse(e.to_string()))
    }

    async fn default_branch(&self, url: &str) -> Result<Option<String>, ForgeError> {
        Self::github(url)?;
        let Some(r) = PrRef::parse(url) else {
            return Ok(None);
        };
        let key = format!("{}/{}", r.host, r.repo);
        if let Some(b) = self.default_branches.lock().unwrap().get(&key) {
            return Ok(Some(b.clone()));
        }
        let (out, _) = self
            .run(
                &[
                    "repo",
                    "view",
                    &key,
                    "--json",
                    "defaultBranchRef",
                    "--jq",
                    ".defaultBranchRef.name",
                ],
                4096,
            )
            .await?;
        let name = String::from_utf8_lossy(&out).trim().to_string();
        if name.is_empty() {
            return Ok(None);
        }
        self.default_branches
            .lock()
            .unwrap()
            .insert(key, name.clone());
        Ok(Some(name))
    }

    async fn directories(
        &self,
        url: &str,
        sha: &str,
        path: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path: Vec<String> = path.split('/').map(path_escape).collect();
        let api = format!("repos/{}/contents/{}?ref={sha}", r.repo, path.join("/"));
        // A file answers with an object, which has no directories.
        let jq = r#"if type == "array" then .[] | select(.type == "dir") | .name else empty end"#;
        let args = ["api", "--hostname", &r.host, &api, "--jq", jq];
        match self.run_now(&args).await {
            Ok((out, _)) => Ok(String::from_utf8_lossy(&out)
                .lines()
                .map(str::to_string)
                .collect()),
            Err(ForgeError::Command(m)) if m.contains("HTTP 404") => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    async fn diff(&self, url: &str) -> Result<(String, bool), ForgeError> {
        Self::github(url)?;
        let (out, cut) = self
            .run_now_capped(&["pr", "diff", url, "--color", "never"], MAX_PATCH_BYTES)
            .await?;
        Ok((String::from_utf8_lossy(&out).into_owned(), cut))
    }

    async fn compare(
        &self,
        url: &str,
        from: &str,
        to: &str,
    ) -> Result<Option<Compare>, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let path = format!(
            "repos/{}/compare/{}...{}",
            r.repo,
            path_escape(from),
            path_escape(to)
        );
        let args = [
            "api",
            "--hostname",
            &r.host,
            &path,
            "--jq",
            "{commits: (.commits | length), files: [.files[]? | {filename, additions, deletions}]}",
        ];
        let (out, _) = self.run(&args, 256 * 1024).await?;
        let parsed: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| ForgeError::Parse(e.to_string()))?;
        Ok(Some(Compare {
            commits: parsed["commits"].as_u64().unwrap_or(0) as usize,
            files: parsed["files"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(|f| {
                    Some(CompareFile {
                        filename: f["filename"].as_str()?.to_string(),
                        additions: f["additions"].as_u64().unwrap_or(0),
                        deletions: f["deletions"].as_u64().unwrap_or(0),
                    })
                })
                .collect(),
        }))
    }

    async fn ready_head_approved(&self, url: &str, head: &str) -> Result<Option<bool>, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        // The push that made `head` the head: branch activity
        // carries every push with its timestamp, unlike a commit's
        // committer date, which is when it was made, not pushed.
        let (out, _) = self
            .run(
                &[
                    "pr",
                    "view",
                    url,
                    "--json",
                    "headRefName",
                    "--jq",
                    ".headRefName",
                ],
                4096,
            )
            .await?;
        let branch = String::from_utf8_lossy(&out).trim().to_string();
        if branch.is_empty() {
            return Ok(None);
        }
        let activity = format!(
            "repos/{}/activity?ref={}",
            r.repo,
            path_escape(&format!("refs/heads/{branch}"))
        );
        let (out, cut) = self
            .run(
                &[
                    "api",
                    "--hostname",
                    &r.host,
                    &activity,
                    "--paginate",
                    "--jq",
                    &format!(".[] | select(.after == \"{head}\") | .timestamp"),
                ],
                64 * 1024,
            )
            .await?;
        if cut {
            return Ok(None);
        }
        let push_times: Vec<String> = String::from_utf8_lossy(&out)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let push_refs: Vec<&str> = push_times.iter().map(String::as_str).collect();
        // The last ready_for_review event, from the timeline.
        let (owner, repo) = r
            .repo
            .split_once('/')
            .ok_or_else(|| ForgeError::Parse(url.into()))?;
        let query = "query($owner:String!,$repo:String!,$number:Int!){ repository(owner:$owner,name:$repo){ pullRequest(number:$number){ timelineItems(last:1,itemTypes:[READY_FOR_REVIEW_EVENT]){ nodes{ ... on ReadyForReviewEvent { createdAt } } } } } }";
        let args: Vec<String> = vec![
            "api".into(),
            "--hostname".into(),
            r.host.clone(),
            "graphql".into(),
            "-f".into(),
            format!("query={query}"),
            "-f".into(),
            format!("owner={owner}"),
            "-f".into(),
            format!("repo={repo}"),
            "-F".into(),
            format!("number={}", r.number),
        ];
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (out, cut) = self.run(&arg_refs, 64 * 1024).await?;
        if cut {
            return Ok(None);
        }
        let parsed: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| ForgeError::Parse(e.to_string()))?;
        if let Some(errors) = parsed.get("errors").and_then(serde_json::Value::as_array) {
            if !errors.is_empty() {
                return Err(ForgeError::Command(format!(
                    "timeline GraphQL answer carried errors: {}",
                    errors[0]["message"].as_str().unwrap_or("unknown")
                )));
            }
        }
        let ready_at = parsed["data"]["repository"]["pullRequest"]["timelineItems"]["nodes"]
            .as_array()
            .and_then(|nodes| nodes.first())
            .and_then(|node| node["createdAt"].as_str())
            .unwrap_or("");
        Ok(ready_head_answer(
            &push_refs,
            (!ready_at.is_empty()).then_some(ready_at),
        ))
    }

    async fn file(
        &self,
        url: &str,
        file: &FileRef<'_>,
        max: usize,
    ) -> Result<Option<(Vec<u8>, bool)>, ForgeError> {
        Self::github(url)?;
        let r = PrRef::parse(url).ok_or_else(|| ForgeError::Parse(url.into()))?;
        let sha = match file.side {
            PrFileSide::Head => file.head_sha.to_string(),
            PrFileSide::Base => {
                let path = format!(
                    "repos/{}/compare/{}...{}",
                    r.repo,
                    path_escape(file.base_ref),
                    file.head_sha
                );
                let (out, _) = self
                    .run_now(&[
                        "api",
                        "--hostname",
                        &r.host,
                        &path,
                        "--jq",
                        ".merge_base_commit.sha",
                    ])
                    .await?;
                let sha = String::from_utf8_lossy(&out).trim().to_string();
                if sha.is_empty() {
                    return Err(ForgeError::Parse("no merge base".into()));
                }
                sha
            }
        };
        let path = format!(
            "repos/{}/contents/{}?ref={sha}",
            r.repo,
            file.path
                .split('/')
                .map(path_escape)
                .collect::<Vec<_>>()
                .join("/")
        );
        let res = self
            .run_now_capped(
                &[
                    "api",
                    "--hostname",
                    &r.host,
                    "-H",
                    "Accept: application/vnd.github.raw",
                    &path,
                ],
                max,
            )
            .await;
        match res {
            Ok(bytes) => Ok(Some(bytes)),
            Err(ForgeError::Command(m)) if m.contains("Not Found") || m.contains("HTTP 404") => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn repositories(&self, refresh: bool) -> Result<Vec<ForgeRepository>, ForgeError> {
        if !refresh {
            if let Some((at, repos)) = &*self.repos.lock().unwrap() {
                if at.elapsed() < REPOS_TTL {
                    return Ok(repos.clone());
                }
            }
        }
        let repos = match self.list_repos(false).await {
            // A GitHub App's token lists what its installation reaches.
            Err(e) if is_app_token_refusal(&e) => self.list_repos(true).await?,
            other => other?,
        };
        *self.repos.lock().unwrap() = Some((std::time::Instant::now(), repos.clone()));
        Ok(repos)
    }
}

/// Canned forge answers by URL. A URL with no answer fails as a gh error.
#[derive(Debug, Default)]
pub struct StubForge {
    prs: Mutex<HashMap<String, ForgePr>>,
    diffs: Mutex<HashMap<String, String>>,
    reads: Mutex<Vec<String>>,
    repos: Mutex<Option<Vec<ForgeRepository>>>,
    files: Mutex<HashMap<(String, String, PrFileSide), Vec<u8>>>,
    default_branches: Mutex<HashMap<String, String>>,
    closed: Mutex<Vec<String>>,
    branches: Mutex<HashMap<(String, String), Vec<String>>>,
    missing: Mutex<HashSet<String>>,
    rate_limited: Mutex<HashSet<String>>,
    posts: Mutex<Vec<StubPost>>,
    stuck_drafts: Mutex<bool>,
    directories: Mutex<HashMap<String, Vec<String>>>,
    ready_approved: Mutex<HashMap<(String, String), Option<bool>>>,
    ready_approved_error: Mutex<bool>,
    diff_reads: Mutex<usize>,
    compares: Mutex<HashMap<(String, String, String), Compare>>,
}

/// A write the [`StubForge`] received besides closing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StubPost {
    Draft {
        url: String,
        draft: bool,
    },
    Review {
        url: String,
        review: NewReview,
    },
    Dismiss {
        url: String,
        id: u64,
    },
    Comment {
        url: String,
        body: String,
    },
    Status {
        url: String,
        sha: String,
        status: NewStatus,
    },
}

impl StubForge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, url: &str, pr: ForgePr) {
        self.prs.lock().unwrap().insert(url.into(), pr);
    }

    /// While set, marking a draft ready fails.
    pub fn set_stuck_drafts(&self, stuck: bool) {
        *self.stuck_drafts.lock().unwrap() = stuck;
    }

    /// What [`Forge::ready_head_approved`] answers for `url` at `head`:
    /// `Some(true)` approved, `Some(false)` pushed after the marking,
    /// `None` cannot tell.
    pub fn set_ready_approved(&self, url: &str, head: &str, approved: Option<bool>) {
        self.ready_approved
            .lock()
            .unwrap()
            .insert((url.into(), head.into()), approved);
    }

    /// [`Forge::ready_head_approved`] fails, for tests.
    pub fn set_ready_approved_error(&self, error: bool) {
        *self.ready_approved_error.lock().unwrap() = error;
    }

    /// How many times [`Forge::diff`] was read.
    pub fn diff_reads(&self) -> usize {
        *self.diff_reads.lock().unwrap()
    }

    /// What [`Forge::compare`] answers for `from` to `to` on `url`.
    pub fn set_compare(&self, url: &str, from: &str, to: &str, compare: Compare) {
        self.compares
            .lock()
            .unwrap()
            .insert((url.into(), from.into(), to.into()), compare);
    }

    /// The directories in `path`, at every commit.
    pub fn set_directories(&self, path: &str, names: &[&str]) {
        self.directories
            .lock()
            .unwrap()
            .insert(path.into(), names.iter().map(|n| n.to_string()).collect());
    }

    pub fn set_diff(&self, url: &str, patch: &str) {
        self.diffs.lock().unwrap().insert(url.into(), patch.into());
    }

    /// What [`Forge::repositories`] answers; until set it fails as if gh
    /// were missing.
    pub fn set_repositories(&self, repos: Vec<ForgeRepository>) {
        *self.repos.lock().unwrap() = Some(repos);
    }

    /// `path`'s bytes on `side` of the pull request at `url`.
    pub fn set_file(&self, url: &str, path: &str, side: PrFileSide, bytes: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert((url.into(), path.into(), side), bytes.to_vec());
    }

    /// What [`Forge::default_branch`] answers for the pull request at `url`.
    pub fn set_default_branch(&self, url: &str, branch: &str) {
        self.default_branches
            .lock()
            .unwrap()
            .insert(url.into(), branch.into());
    }

    /// What [`Forge::pull_requests_for_branch`] answers for `branch` of
    /// `repo`.
    pub fn set_branch_pull_requests(&self, repo: &str, branch: &str, urls: &[&str]) {
        self.branches.lock().unwrap().insert(
            (repo.into(), branch.into()),
            urls.iter().map(|u| u.to_string()).collect(),
        );
    }

    /// Answer the pull request at `url` with a rate limit, or stop.
    pub fn set_rate_limited(&self, url: &str, limited: bool) {
        let mut m = self.rate_limited.lock().unwrap();
        if limited {
            m.insert(url.into());
        } else {
            m.remove(url);
        }
    }

    /// Answer that the pull request at `url` does not exist, or stop.
    pub fn set_missing(&self, url: &str, missing: bool) {
        let mut m = self.missing.lock().unwrap();
        if missing {
            m.insert(url.into());
        } else {
            m.remove(url);
        }
    }

    /// URLs read with [`Forge::pull_request`], oldest first.
    pub fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap().clone()
    }

    /// Everything posted, oldest first.
    pub fn posts(&self) -> Vec<StubPost> {
        self.posts.lock().unwrap().clone()
    }

    fn post(&self, post: StubPost) -> String {
        let mut posts = self.posts.lock().unwrap();
        let url = match &post {
            StubPost::Draft { url, .. }
            | StubPost::Review { url, .. }
            | StubPost::Dismiss { url, .. }
            | StubPost::Comment { url, .. }
            | StubPost::Status { url, .. } => format!("{url}#post-{}", posts.len() + 1),
        };
        posts.push(post);
        url
    }

    /// URLs closed with [`Forge::close`], oldest first.
    pub fn closed(&self) -> Vec<String> {
        self.closed.lock().unwrap().clone()
    }
}

#[async_trait]
impl Forge for StubForge {
    fn watch_cooldown(&self, _url: &str, _cooldown: bool, _reviewer: bool) {}
    async fn close(&self, url: &str) -> Result<(), ForgeError> {
        let mut prs = self.prs.lock().unwrap();
        let pr = prs
            .get_mut(url)
            .ok_or_else(|| ForgeError::Command(format!("no pull request at {url}")))?;
        if pr.state != PullRequestState::Merged {
            pr.state = PullRequestState::Closed;
        }
        self.closed.lock().unwrap().push(url.into());
        Ok(())
    }

    async fn set_draft(&self, url: &str, draft: bool) -> Result<(), ForgeError> {
        if !draft && *self.stuck_drafts.lock().unwrap() {
            return Err(ForgeError::Command("GitHub did not answer".into()));
        }
        if let Some(pr) = self.prs.lock().unwrap().get_mut(url) {
            pr.state = if draft {
                PullRequestState::Draft
            } else {
                PullRequestState::Open
            };
        }
        self.post(StubPost::Draft {
            url: url.into(),
            draft,
        });
        Ok(())
    }

    async fn post_review(&self, url: &str, review: &NewReview) -> Result<PostedReview, ForgeError> {
        let url = self.post(StubPost::Review {
            url: url.into(),
            review: review.clone(),
        });
        Ok(PostedReview {
            id: self.posts.lock().unwrap().len() as u64,
            url,
            requested_changes: review.request_changes,
        })
    }

    async fn dismiss_review(&self, url: &str, id: u64, _message: &str) -> Result<(), ForgeError> {
        self.post(StubPost::Dismiss {
            url: url.into(),
            id,
        });
        Ok(())
    }

    async fn post_comment(&self, url: &str, body: &str) -> Result<String, ForgeError> {
        Ok(self.post(StubPost::Comment {
            url: url.into(),
            body: body.into(),
        }))
    }

    async fn set_status(&self, url: &str, sha: &str, status: &NewStatus) -> Result<(), ForgeError> {
        self.post(StubPost::Status {
            url: url.into(),
            sha: sha.into(),
            status: status.clone(),
        });
        Ok(())
    }

    async fn pull_request(&self, url: &str) -> Result<ForgePr, ForgeError> {
        self.reads.lock().unwrap().push(url.into());
        if self.rate_limited.lock().unwrap().contains(url) {
            return Err(ForgeError::RateLimited(
                "GitHub is rate limiting requests right now: try again shortly".into(),
            ));
        }
        if self.missing.lock().unwrap().contains(url) {
            return Err(ForgeError::NotFound(url.into()));
        }
        self.prs
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| ForgeError::Command(format!("no pull request at {url}")))
    }

    async fn default_branch(&self, url: &str) -> Result<Option<String>, ForgeError> {
        Ok(self.default_branches.lock().unwrap().get(url).cloned())
    }

    async fn pull_requests_for_branch(
        &self,
        repo: &str,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Ok(self
            .branches
            .lock()
            .unwrap()
            .get(&(repo.to_string(), branch.to_string()))
            .cloned()
            .unwrap_or_default())
    }

    async fn directories(
        &self,
        _url: &str,
        _sha: &str,
        path: &str,
    ) -> Result<Vec<String>, ForgeError> {
        let dirs = self.directories.lock().unwrap();
        Ok(dirs.get(path).cloned().unwrap_or_default())
    }

    async fn diff(&self, url: &str) -> Result<(String, bool), ForgeError> {
        *self.diff_reads.lock().unwrap() += 1;
        self.diffs
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .map(|d| (d, false))
            .ok_or_else(|| ForgeError::Command(format!("no pull request at {url}")))
    }

    async fn compare(
        &self,
        url: &str,
        from: &str,
        to: &str,
    ) -> Result<Option<Compare>, ForgeError> {
        Ok(self
            .compares
            .lock()
            .unwrap()
            .get(&(url.into(), from.into(), to.into()))
            .cloned())
    }

    async fn ready_head_approved(&self, url: &str, head: &str) -> Result<Option<bool>, ForgeError> {
        if *self.ready_approved_error.lock().unwrap() {
            return Err(ForgeError::Command("ready marking not read".into()));
        }
        Ok(self
            .ready_approved
            .lock()
            .unwrap()
            .get(&(url.into(), head.into()))
            .copied()
            .flatten())
    }

    async fn file(
        &self,
        url: &str,
        file: &FileRef<'_>,
        max: usize,
    ) -> Result<Option<(Vec<u8>, bool)>, ForgeError> {
        let files = self.files.lock().unwrap();
        Ok(files
            .get(&(url.to_string(), file.path.to_string(), file.side))
            .map(|b| {
                let cut = b.len() > max;
                (b[..b.len().min(max)].to_vec(), cut)
            }))
    }

    async fn repositories(&self, _refresh: bool) -> Result<Vec<ForgeRepository>, ForgeError> {
        self.repos
            .lock()
            .unwrap()
            .clone()
            .ok_or(ForgeError::Missing)
    }
}

/// The part of `patch` for one file, matched against either side's path in
/// its `diff --git` header. `None` when the diff does not touch the file.
pub fn file_patch(patch: &str, path: &str) -> Option<String> {
    let mut out = String::new();
    let mut taking = false;
    for chunk in patch.split_inclusive('\n') {
        if let Some(header) = chunk.strip_prefix("diff --git ") {
            let header = header.trim_end();
            taking = header == format!("a/{path} b/{path}")
                || header.starts_with(&format!("a/{path} b/"))
                || header.ends_with(&format!(" b/{path}"));
        }
        if taking {
            out.push_str(chunk);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhView {
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    is_draft: bool,
    author: Option<GhLogin>,
    head_ref_name: Option<String>,
    base_ref_name: Option<String>,
    head_ref_oid: Option<String>,
    mergeable: Option<String>,
    review_decision: Option<String>,
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files: Option<u64>,
    created_at: Option<String>,
    updated_at: Option<String>,
    merged_at: Option<String>,
    closed_at: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<GhCheck>,
    #[serde(default)]
    reviews: Vec<GhReview>,
}

#[derive(Deserialize)]
struct GhLogin {
    login: String,
}

/// A `CheckRun` or a `StatusContext`, told apart by `__typename`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhCheck {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    // CheckRun
    name: Option<String>,
    workflow_name: Option<String>,
    status: Option<String>,
    conclusion: Option<String>,
    details_url: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    // StatusContext
    context: Option<String>,
    state: Option<String>,
    target_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhReview {
    id: Option<String>,
    author: Option<GhLogin>,
    state: String,
    #[serde(default)]
    body: String,
    submitted_at: Option<String>,
    commit: Option<GhCommit>,
}

#[derive(Deserialize)]
struct GhCommit {
    oid: String,
}

/// Parses `gh pr view --json` output for [`GH_FIELDS`].
pub fn parse_gh_view(bytes: &[u8]) -> Result<ForgePr, ForgeError> {
    let v: GhView = serde_json::from_slice(bytes).map_err(|e| ForgeError::Parse(e.to_string()))?;
    let state = match (v.state.as_str(), v.is_draft) {
        ("MERGED", _) => PullRequestState::Merged,
        ("CLOSED", _) => PullRequestState::Closed,
        ("OPEN", true) => PullRequestState::Draft,
        ("OPEN", false) => PullRequestState::Open,
        (other, _) => return Err(ForgeError::Parse(format!("unknown state {other}"))),
    };
    let mergeable = match v.mergeable.as_deref() {
        Some("MERGEABLE") => Mergeability::Mergeable,
        Some("CONFLICTING") => Mergeability::Conflicting,
        _ => Mergeability::Unknown,
    };
    let review_decision = match v.review_decision.as_deref() {
        Some("APPROVED") => ReviewDecision::Approved,
        Some("CHANGES_REQUESTED") => ReviewDecision::ChangesRequested,
        Some("REVIEW_REQUIRED") => ReviewDecision::ReviewRequired,
        _ => ReviewDecision::None,
    };
    // A re-run check reports once per run, so the same name can appear
    // more than once. Keep only the newest run per name: a run a newer
    // push or a newer run of the same check overtook is cancelled, and
    // that cancellation must not hide the run that replaced it. The
    // newest entry is the one with the latest completion (then start);
    // with no usable time on either, the first entry wins.
    let mut checks: Vec<Check> = Vec::new();
    for c in v.status_check_rollup {
        let Some(check) = gh_check(c) else { continue };
        match checks.iter_mut().find(|x| x.name == check.name) {
            Some(x) if !newer(&check, x) => {}
            Some(x) => *x = check,
            None => checks.push(check),
        }
    }
    let reviews = v
        .reviews
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let state = match r.state.as_str() {
                "APPROVED" => ReviewState::Approved,
                "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
                "COMMENTED" => ReviewState::Commented,
                "DISMISSED" => ReviewState::Dismissed,
                "PENDING" => ReviewState::Pending,
                _ => return None,
            };
            Some(Review {
                id: r.id.unwrap_or_else(|| format!("review-{i}")),
                author: r.author.map(|a| a.login),
                state,
                body: r.body,
                submitted_at: r.submitted_at,
                commit: r.commit.map(|c| c.oid),
            })
        })
        .collect();
    Ok(ForgePr {
        title: v.title,
        body: v.body.unwrap_or_default(),
        author: v.author.map(|a| a.login),
        state,
        head_ref: v.head_ref_name,
        base_ref: v.base_ref_name,
        head_sha: v.head_ref_oid,
        mergeable,
        review_decision,
        additions: v.additions,
        deletions: v.deletions,
        changed_files: v.changed_files,
        opened_at: v.created_at,
        updated_at: v.updated_at,
        merged_at: v.merged_at,
        closed_at: v.closed_at,
        checks,
        reviews,
        comments: None,
        reactions: None,
        thread_resolved: None,
        default_branch: None,
    })
}

/// Whether `new` is a newer run than `old`.
///
/// An unfinished run always wins over a finished one: a re-run in
/// progress is newer than the run it replaced, whatever that run
/// concluded, and the unfinished run has no completion time yet (or
/// GitHub's zero time), so completion time must not be compared first.
/// Between two finished runs, `started_at` then `completed_at` decide.
/// A full tie keeps the later entry in the list, as before. RFC 3339
/// strings sort chronologically; an absent or zero (`0001-…`) time
/// sorts first.
fn newer(new: &Check, old: &Check) -> bool {
    let finished = |c: &Check| c.status != CheckStatus::Pending;
    match (finished(new), finished(old)) {
        (true, false) => false,
        (false, true) => true,
        _ => {
            fn stamp(t: &Option<String>) -> &str {
                match t.as_deref() {
                    Some(s) if !s.starts_with("0001-") => s,
                    _ => "",
                }
            }
            (stamp(&new.started_at), stamp(&new.completed_at))
                >= (stamp(&old.started_at), stamp(&old.completed_at))
        }
    }
}

fn gh_check(c: GhCheck) -> Option<Check> {
    if c.typename.as_deref() == Some("StatusContext") || c.context.is_some() {
        let state = c.state?;
        let status = match state.as_str() {
            "SUCCESS" => CheckStatus::Success,
            "FAILURE" | "ERROR" => CheckStatus::Failure,
            _ => CheckStatus::Pending,
        };
        return Some(Check {
            name: c.context?,
            status,
            conclusion: (status == CheckStatus::Failure).then(|| state.to_lowercase()),
            details_url: c.target_url,
            started_at: c.started_at,
            completed_at: None,
        });
    }
    let name = c.name?;
    let name = match c.workflow_name.filter(|w| !w.is_empty()) {
        Some(w) => format!("{w} / {name}"),
        None => name,
    };
    let conclusion = c.conclusion.filter(|s| !s.is_empty());
    // The same conclusion reading as the guard's health check, so a
    // `cancelled` run is cancelled here and there, not failed in one.
    let status = match quark_verify::health::check_outcome(
        c.status.as_deref().unwrap_or(""),
        conclusion.as_deref(),
    ) {
        quark_verify::health::CheckOutcome::Running => CheckStatus::Pending,
        quark_verify::health::CheckOutcome::Passed => CheckStatus::Success,
        quark_verify::health::CheckOutcome::Neutral
        | quark_verify::health::CheckOutcome::Skipped => CheckStatus::Neutral,
        quark_verify::health::CheckOutcome::Cancelled => CheckStatus::Cancelled,
        _ => CheckStatus::Failure,
    };
    Some(Check {
        name,
        status,
        conclusion: conclusion.map(|s| s.to_lowercase()),
        details_url: c.details_url,
        started_at: c.started_at,
        completed_at: c.completed_at.filter(|s| !s.starts_with("0001-")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_head_answer_judges_by_the_newest_push() {
        // Pushed, replaced, pushed back again: the latest push
        // is what counts, in either order the activity came in.
        assert_eq!(
            ready_head_answer(
                &["2026-12-29T10:00:00Z", "2026-12-29T10:06:00Z"],
                Some("2026-12-29T10:05:00Z")
            ),
            Some(false)
        );
        assert_eq!(
            ready_head_answer(
                &["2026-12-29T10:06:00Z", "2026-12-29T10:00:00Z"],
                Some("2026-12-29T10:05:00Z")
            ),
            Some(false)
        );
        assert_eq!(
            ready_head_answer(&["2026-12-29T10:00:00Z"], Some("2026-12-29T10:05:00Z")),
            Some(true)
        );
        assert_eq!(
            ready_head_answer(&["2026-12-29T10:06:00Z"], Some("2026-12-29T10:05:00Z")),
            Some(false)
        );
        // The same second cannot tell push from marking.
        assert_eq!(
            ready_head_answer(&["2026-12-29T10:05:00Z"], Some("2026-12-29T10:05:00Z")),
            Some(false)
        );
        assert_eq!(ready_head_answer(&[], Some("2026-12-29T10:05:00Z")), None);
        assert_eq!(ready_head_answer(&["2026-12-29T10:00:00Z"], None), None);
    }

    /// A `gh` that answers `pr view` with the branch `feature`, the
    /// branch activity with `activity` (the `--jq` output: one push
    /// timestamp per line) and the GraphQL timeline with `graphql`
    /// (or fails the GraphQL call when `fail_graphql`), logging its
    /// arguments.
    #[cfg(unix)]
    fn ready_gh(
        dir: &std::path::Path,
        activity: &str,
        graphql: &str,
        fail_graphql: bool,
    ) -> GhForge {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("log");
        let script = dir.join("gh");
        let activity = activity.to_string();
        let graphql = graphql.to_string();
        let fail = if fail_graphql {
            "echo 'gh: boom' >&2; exit 1"
        } else {
            &format!("printf '%s' '{graphql}'")
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$*\" in\n  *\"pr view\"*) echo feature;;\n  *activity*) printf '%s' '{activity}';;\n  *graphql*) {fail};;\n  *) echo '{{}}';;\nesac\n",
                log = log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        GhForge::new(script.display().to_string())
    }

    /// The `--jq` output for pushes of the head: one timestamp per
    /// line, in the order given.
    #[cfg(unix)]
    fn activity_lines(times: &[&str]) -> String {
        times.join("\n")
    }

    #[cfg(unix)]
    fn timeline(ready_at: Option<&str>) -> String {
        let nodes: Vec<serde_json::Value> = ready_at
            .into_iter()
            .map(|at| serde_json::json!({"__typename": "ReadyForReviewEvent", "createdAt": at}))
            .collect();
        serde_json::to_string(&serde_json::json!({
            "data": {"repository": {"pullRequest": {"timelineItems": {"nodes": nodes}}}}
        }))
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn ready_head_approved_reads_activity_and_timeline() {
        let _guard = HOLD_TEST.lock().unwrap_or_else(|e| e.into_inner());
        quark_gh::reset_holds_for_tests();
        let url = "https://github.com/a/b/pull/1";
        let head = "ed864bafed864bafed864bafed864bafed864baf";
        let run = |activity: String, graphql: String, fail: bool| async move {
            let dir = tempfile::tempdir().unwrap();
            let gh = ready_gh(dir.path(), &activity, &graphql, fail);
            let answer = gh.ready_head_approved(url, head).await;
            let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
            (answer, log)
        };
        // Pushed before the marking: approved.
        let (answer, log) = run(
            activity_lines(&["2026-12-29T09:03:35Z"]),
            timeline(Some("2026-12-29T09:20:56Z")),
            false,
        )
        .await;
        assert_eq!(answer.unwrap(), Some(true));
        assert!(log.contains("... on ReadyForReviewEvent"), "{log}");
        assert!(
            log.contains("repos/a/b/activity?ref=refs%2Fheads%2Ffeature"),
            "{log}"
        );
        // Pushed after the marking: not approved.
        let (answer, _) = run(
            activity_lines(&["2026-12-29T09:21:00Z"]),
            timeline(Some("2026-12-29T09:20:56Z")),
            false,
        )
        .await;
        assert_eq!(answer.unwrap(), Some(false));
        // No ready event, and no push for this head: cannot tell.
        let (answer, _) = run(
            activity_lines(&["2026-12-29T09:03:35Z"]),
            timeline(None),
            false,
        )
        .await;
        assert_eq!(answer.unwrap(), None);
        let (answer, _) = run(
            activity_lines(&[]),
            timeline(Some("2026-12-29T09:20:56Z")),
            false,
        )
        .await;
        assert_eq!(answer.unwrap(), None);
        // A GraphQL `errors` answer and a failing `gh` are never
        // an approval.
        let (answer, _) = run(
            activity_lines(&["2026-12-29T09:03:35Z"]),
            r#"{"errors":[{"message":"Selections can't be made directly on unions"}]}"#.into(),
            false,
        )
        .await;
        assert!(answer.is_err(), "{answer:?}");
        let (answer, _) = run(
            activity_lines(&["2026-12-29T09:03:35Z"]),
            timeline(Some("2026-12-29T09:20:56Z")),
            true,
        )
        .await;
        assert!(answer.is_err(), "{answer:?}");
    }

    /// A `gh` that logs its arguments and stdin, and refuses with 422 while
    /// stdin contains `refuse`.
    #[cfg(unix)]
    fn logging_gh(dir: &std::path::Path, refuse: &str) -> GhForge {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("log");
        let script = dir.join("gh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nin=$(cat)\necho \"$*\" >> {log}\nprintf '%s\\n' \"$in\" >> {log}\n\
                 case \"$in\" in *'{refuse}'*) echo 'gh: Unprocessable Entity (HTTP 422)' >&2; exit 1;; esac\n\
                 echo '{{\"id\": 7, \"html_url\": \"https://github.com/a/b/pull/1#x\"}}'\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        GhForge::new(script.display().to_string())
    }

    #[cfg(unix)]
    fn sent(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("log"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_refused_review_is_posted_as_a_comment() {
        let _guard = HOLD_TEST.lock().unwrap_or_else(|e| e.into_inner());
        quark_gh::reset_holds_for_tests();
        let url = "https://github.com/a/b/pull/1";
        let review = NewReview {
            commit: "abc".into(),
            body: "Round 1".into(),
            request_changes: true,
            comments: vec![NewInlineComment {
                path: "src/a.rs".into(),
                line: 7,
                body: "Off by one".into(),
            }],
        };
        let dir = tempfile::tempdir().unwrap();
        let posted = logging_gh(dir.path(), "REQUEST_CHANGES")
            .post_review(url, &review)
            .await
            .unwrap();
        assert_eq!((posted.id, posted.requested_changes), (7, false));
        let log = sent(dir.path());
        assert_eq!(
            log[0],
            "api --hostname github.com -X POST repos/a/b/pulls/1/reviews --input -"
        );
        let last: serde_json::Value = serde_json::from_str(log.last().unwrap()).unwrap();
        assert_eq!(last["event"], "COMMENT");
        assert_eq!(last["comments"][0]["line"], 7);

        // A line outside the diff goes in the body, and still asks for changes.
        let dir = tempfile::tempdir().unwrap();
        let posted = logging_gh(dir.path(), "\"line\"")
            .post_review(url, &review)
            .await
            .unwrap();
        assert!(posted.requested_changes);
        let last: serde_json::Value =
            serde_json::from_str(sent(dir.path()).last().unwrap()).unwrap();
        assert_eq!(last["body"], "Round 1\n\n`src/a.rs:7`: Off by one");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn posts_comments_statuses_and_drafts() {
        let _guard = HOLD_TEST.lock().unwrap_or_else(|e| e.into_inner());
        quark_gh::reset_holds_for_tests();
        let url = "https://github.com/a/b/pull/1";
        let dir = tempfile::tempdir().unwrap();
        let gh = logging_gh(dir.path(), "never");
        assert_eq!(
            gh.post_comment(url, "hello").await.unwrap(),
            "https://github.com/a/b/pull/1#x"
        );
        let status = NewStatus {
            context: "quark/verify".into(),
            state: StatusState::Failure,
            description: "é".repeat(200),
        };
        gh.set_status(url, "abc", &status).await.unwrap();
        gh.set_draft(url, true).await.unwrap();
        gh.dismiss_review(url, 7, "Fixed").await.unwrap();
        let log = sent(dir.path());
        assert!(log[0].contains("repos/a/b/issues/1/comments"));
        assert!(log[2].contains("repos/a/b/statuses/abc"));
        let body: serde_json::Value = serde_json::from_str(&log[3]).unwrap();
        assert_eq!(body["state"], "failure");
        assert_eq!(body["description"].as_str().unwrap().chars().count(), 140);
        assert_eq!(log[4], format!("pr ready {url} --undo"));
        assert!(log[6].contains("-X PUT repos/a/b/pulls/1/reviews/7/dismissals"));
    }

    /// The rate-limit hold is global: tests that touch it run serially.
    static HOLD_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn unchanged_pull_request_skips_comment_reads() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                 pr) echo '{{\"number\":1,\"title\":\"t\",\"state\":\"OPEN\",\"isDraft\":false,\
                 \"author\":{{\"login\":\"a\"}},\"headRefName\":\"f\",\"baseRefName\":\"main\",\
                 \"headRefOid\":\"abc\",\"mergeable\":\"MERGEABLE\",\"reviewDecision\":\"\",\
                 \"additions\":0,\"deletions\":0,\"changedFiles\":0,\
                 \"createdAt\":\"2026-10-02T00:00:00Z\",\"updatedAt\":\"2026-10-02T01:00:00Z\",\
                 \"mergedAt\":null,\"closedAt\":null,\"statusCheckRollup\":[],\"reviews\":[]}}';;\n\
                 api) echo '[]';;\nesac\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        // Eight open pull requests, read three times each (three 30 s
        // refreshes): before, 96 gh calls (24 pr views + 72 api reads);
        // after, 48 (24 pr views + 24 api reads: the three comment
        // lists, once each, not on every refresh). Reactions are not
        // read at all: no pull request is watched here.
        for n in 1..=8 {
            let url = format!("https://github.com/a/b/pull/{n}");
            for _ in 0..3 {
                assert_eq!(gh.pull_request(&url).await.unwrap().comments, Some(vec![]));
            }
        }
        let lines = sent(dir.path());
        assert_eq!(lines.iter().filter(|l| l.starts_with("pr ")).count(), 24);
        assert_eq!(lines.iter().filter(|l| l.starts_with("api ")).count(), 24);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_watched_pull_request_rereads_reactions_when_the_thumbs_up_count_moves() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let count = dir.path().join("count");
        std::fs::write(&count, "0").unwrap();
        let script = dir.path().join("gh");
        // `updatedAt` never moves; the thumbs-up count goes 0, 0, 1.
        // The second read is cached; the third re-reads the reactions
        // because the count in the `pr view` answer moved.
        // Real answers from `gh pr view --json reactionGroups`:
        // no reactions is `[]`, a thumbs up is THUMBS_UP.
        let groups_json = r#"[{"content":"THUMBS_UP","users":{"totalCount":1}}]"#;
        let json = r#"{"number":1,"title":"t","state":"OPEN","isDraft":false,"author":{"login":"a"},"headRefName":"f","baseRefName":"main","headRefOid":"abc","mergeable":"MERGEABLE","reviewDecision":"","additions":0,"deletions":0,"changedFiles":0,"createdAt":"2026-10-02T00:00:00Z","updatedAt":"2026-10-02T01:00:00Z","mergedAt":null,"closedAt":null,"statusCheckRollup":[],"reviews":[],"reactionGroups":GROUPS}"#;
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                 pr) n=$(cat {count}); n=$((n + 1)); echo $n > {count}; if [ $n -ge 3 ]; then groups='{groups_json}'; else groups='[]'; fi; printf '%s' '{json}' | sed \"s|GROUPS|$groups|\";;\n\
                 api) echo '[]';;\nesac\n",
                log = log.display(),
                count = count.display(),
                json = json,
                groups_json = groups_json,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, true);
        let _ = gh.pull_request(url).await.unwrap();
        let _ = gh.pull_request(url).await.unwrap();
        let _ = gh.pull_request(url).await.unwrap();
        let lines = sent(dir.path());
        // Two comment reads (first, then the moved thumbs-up count),
        // each with the reactions list: 2 x 4 api calls.
        assert_eq!(lines.iter().filter(|l| l.starts_with("api ")).count(), 8);
    }

    /// Live, read-only: the new reading code through `&dyn Forge`
    /// against real pull requests. PR 828 is merged, so its comments
    /// are never re-read (final states); its thumbs up is still
    /// visible in `reactionGroups` (see `thumbs_up_count`'s test
    /// data, taken from the real answer). PR 840 is open and
    /// carries Codex review threads.
    #[tokio::test]
    #[ignore = "needs the real GitHub"]
    async fn real_github_cooldown_reads() {
        let gh = GhForge::new("gh");
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(
            "https://github.com/quark-systems/quark/pull/828",
            true,
            true,
        );
        let merged = forge
            .pull_request("https://github.com/quark-systems/quark/pull/828")
            .await
            .unwrap();
        assert!(merged.state.is_final());
        assert_eq!(merged.reactions, None);
        forge.watch_cooldown(
            "https://github.com/quark-systems/quark/pull/840",
            true,
            true,
        );
        let open = forge
            .pull_request("https://github.com/quark-systems/quark/pull/840")
            .await
            .unwrap();
        assert!(open.reactions.is_some());
        assert!(open.thread_resolved.as_ref().is_some_and(|t| !t.is_empty()));
        eprintln!("828 reactions: {:?}", merged.reactions);
        eprintln!("840 reactions: {:?}", open.reactions);
        eprintln!("840 thread_resolved: {:?}", open.thread_resolved);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn failed_reactions_and_thread_reads_are_retried_at_most_every_five_minutes() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        // `updatedAt` never moves and the reactions and GraphQL
        // reads always fail: the first read fills the comment
        // cache with those parts missing, and the next reads must
        // not re-read all comment lists for it.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\nfor a in \"$@\"; do case \"$a\" in *graphql*|*reactions*) exit 1;; esac; done\ncase \"$1\" in\n\
                 pr) echo '{{\"number\":1,\"title\":\"t\",\"state\":\"OPEN\",\"isDraft\":false,\"author\":{{\"login\":\"a\"}},\"headRefName\":\"f\",\"baseRefName\":\"main\",\"headRefOid\":\"abc\",\"mergeable\":\"MERGEABLE\",\"reviewDecision\":\"\",\"additions\":0,\"deletions\":0,\"changedFiles\":0,\"createdAt\":\"2026-10-02T00:00:00Z\",\"updatedAt\":\"2026-10-02T01:00:00Z\",\"mergedAt\":null,\"closedAt\":null,\"statusCheckRollup\":[],\"reviews\":[],\"reactionGroups\":[]}}';;\n\
                 api) case \"$*\" in *pulls/1/comments*) echo '[{{\"id\":10,\"node_id\":\"RC_10\",\"user\":{{\"login\":\"rev\"}},\"body\":\"Why?\",\"pull_request_review_id\":100,\"path\":\"src/a.rs\",\"line\":7,\"original_line\":5,\"side\":\"RIGHT\",\"commit_id\":\"abc\",\"created_at\":\"2026-10-02T10:30:00Z\"}}]';; *pulls/1/reviews*) echo '[{{\"id\":100,\"node_id\":\"PRR_100\"}}]';; *) echo '[]';; esac;;\nesac\n",
                log = log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, true);
        let first = forge.pull_request(url).await.unwrap();
        assert_eq!(first.reactions, None);
        assert_eq!(first.thread_resolved, None);
        let _ = forge.pull_request(url).await.unwrap();
        let _ = forge.pull_request(url).await.unwrap();
        let lines = sent(dir.path());
        assert_eq!(lines.iter().filter(|l| l.starts_with("pr ")).count(), 3);
        // One comment read only: the failed parts are not retried
        // within the five minutes.
        assert_eq!(lines.iter().filter(|l| l.starts_with("api ")).count(), 5);
    }

    const PR_JSON: &str = r#"{"number":1,"title":"t","state":"OPEN","isDraft":false,"author":{"login":"a"},"headRefName":"f","baseRefName":"main","headRefOid":"abc","mergeable":"MERGEABLE","reviewDecision":"","additions":0,"deletions":0,"changedFiles":0,"createdAt":"2026-10-02T00:00:00Z","updatedAt":"2026-10-02T01:00:00Z","mergedAt":null,"closedAt":null,"statusCheckRollup":[],"reviews":[],"reactionGroups":[]}"#;
    const INLINE_JSON: &str = r#"[{"id":10,"node_id":"RC_10","user":{"login":"rev"},"body":"Why?","pull_request_review_id":100,"path":"src/a.rs","line":7,"original_line":5,"side":"RIGHT","commit_id":"abc","created_at":"2026-10-02T10:30:00Z"}]"#;
    const REVIEWS_JSON: &str = r#"[{"id":100,"node_id":"PRR_100"}]"#;

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn thread_resolution_reads_past_the_first_page() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        // Page 1 has a next page; the resolved thread is on page 2,
        // reached only with its endCursor.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) echo '{pr}';;\n\
                  api) for a in \"$@\"; do case \"$a\" in *after=CURSOR1*) echo '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"reviewThreads\":{{\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[{{\"isResolved\":true,\"comments\":{{\"nodes\":[{{\"id\":\"RC_2\"}}]}}}}]}}}}}}}}}}' ; exit 0;; esac; done\n\
                  case \"$*\" in\n\
                    *pulls/1/comments*) echo '{inline}';;\n\
                    *pulls/1/reviews*) echo '{reviews}';;\n\
                    *graphql*) echo '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"reviewThreads\":{{\"pageInfo\":{{\"hasNextPage\":true,\"endCursor\":\"CURSOR1\"}},\"nodes\":[{{\"isResolved\":false,\"comments\":{{\"nodes\":[{{\"id\":\"RC_1\"}}]}}}}]}}}}}}}}}}';;\n\
                    *) echo '[]';;\n\
                  esac;;\nesac\n",
                log = log.display(),
                pr = PR_JSON,
                inline = INLINE_JSON,
                reviews = REVIEWS_JSON,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, false);
        let pr = forge.pull_request(url).await.unwrap();
        assert_eq!(
            pr.thread_resolved,
            Some(vec![
                ThreadResolved {
                    thread_id: "RC_1".into(),
                    resolved: false
                },
                ThreadResolved {
                    thread_id: "RC_2".into(),
                    resolved: true
                },
            ])
        );
        assert_eq!(
            sent(dir.path())
                .iter()
                .filter(|l| l.contains("graphql"))
                .count(),
            2
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn thread_resolution_failed_later_page_keeps_stored() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        // First page succeeds with a next page; the second fails.
        // A partial answer must not replace what is stored: None.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) echo '{pr}';;\n\
                  api) for a in \"$@\"; do case \"$a\" in *after=CURSOR1*) exit 1;; esac; done\n\
                  case \"$*\" in\n\
                    *pulls/1/comments*) echo '{inline}';;\n\
                    *pulls/1/reviews*) echo '{reviews}';;\n\
                    *graphql*) echo '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"reviewThreads\":{{\"pageInfo\":{{\"hasNextPage\":true,\"endCursor\":\"CURSOR1\"}},\"nodes\":[{{\"isResolved\":false,\"comments\":{{\"nodes\":[{{\"id\":\"RC_1\"}}]}}}}]}}}}}}}}}}';;\n\
                    *) echo '[]';;\n\
                  esac;;\nesac\n",
                log = log.display(),
                pr = PR_JSON,
                inline = INLINE_JSON,
                reviews = REVIEWS_JSON,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, false);
        assert_eq!(forge.pull_request(url).await.unwrap().thread_resolved, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn thread_resolution_uses_the_pull_requests_host() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) echo '{pr}';;\n\
                  api) case \"$*\" in\n\
                    *pulls/1/comments*) echo '{inline}';;\n\
                    *pulls/1/reviews*) echo '{reviews}';;\n\
                    *graphql*) echo '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"reviewThreads\":{{\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}}}}}}}}}}';;\n\
                    *) echo '[]';;\n\
                  esac;;\nesac\n",
                log = log.display(),
                pr = PR_JSON,
                inline = INLINE_JSON,
                reviews = REVIEWS_JSON,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://ghe.example.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, false);
        let pr = forge.pull_request(url).await.unwrap();
        assert_eq!(pr.thread_resolved, Some(vec![]));
        let lines = sent(dir.path());
        assert!(
            lines
                .iter()
                .any(|l| l.contains("--hostname ghe.example.com") && l.contains("graphql")),
            "graphql read must use the pull request's host: {lines:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn reactions_parse_error_is_not_read_not_empty() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("gh");
        // Reactions answer with unparseable output but exit 0.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) echo '{pr}';;\n\
                  api) case \"$*\" in *reactions*) echo 'not json';; *) echo '[]';; esac;;\nesac\n",
                log = log.display(),
                pr = PR_JSON,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, false, true);
        assert_eq!(forge.pull_request(url).await.unwrap().reactions, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn failed_reactions_after_thumbs_up_move_are_retried_at_most_every_five_minutes() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let count = dir.path().join("count");
        std::fs::write(&count, "0").unwrap();
        let script = dir.path().join("gh");
        // `updatedAt` never moves; the thumbs-up count goes 0, 1, 1.
        // The first reactions read succeeds (storing 0); later ones
        // fail, so the new count is never stored and the move stays
        // true: the re-read happens once (second refresh), not on
        // every refresh.
        let groups_json = r#"[{"content":"THUMBS_UP","users":{"totalCount":1}}]"#;
        let json = r#"{"number":1,"title":"t","state":"OPEN","isDraft":false,"author":{"login":"a"},"headRefName":"f","baseRefName":"main","headRefOid":"abc","mergeable":"MERGEABLE","reviewDecision":"","additions":0,"deletions":0,"changedFiles":0,"createdAt":"2026-10-02T00:00:00Z","updatedAt":"2026-10-02T01:00:00Z","mergedAt":null,"closedAt":null,"statusCheckRollup":[],"reviews":[],"reactionGroups":GROUPS}"#;
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) n=$(cat {count}); n=$((n + 1)); echo $n > {count}; if [ $n -ge 2 ]; then groups='{groups_json}'; else groups='[]'; fi; printf '%s' '{json}' | sed \"s|GROUPS|$groups|\";;\n\
                  api) for a in \"$@\"; do case \"$a\" in *reactions*) if [ $(cat {count}) -gt 1 ]; then exit 1; fi;; esac; done; echo '[]';;\nesac\n",
                log = log.display(),
                count = count.display(),
                json = json,
                groups_json = groups_json,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, false, true);
        assert_eq!(
            forge.pull_request(url).await.unwrap().reactions,
            Some(vec![])
        );
        for _ in 0..3 {
            assert_eq!(forge.pull_request(url).await.unwrap().reactions, None);
        }
        let lines = sent(dir.path());
        assert_eq!(lines.iter().filter(|l| l.starts_with("pr ")).count(), 4);
        // Two comment reads only (first, then the moved count):
        // 2 x 4 api calls (three lists + the failed reactions read).
        assert_eq!(lines.iter().filter(|l| l.starts_with("api ")).count(), 8);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn two_thumbs_up_moves_within_five_minutes_both_reread() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let count = dir.path().join("count");
        std::fs::write(&count, "0").unwrap();
        let script = dir.path().join("gh");
        // `updatedAt` never moves; the thumbs-up count goes 0, 1, 2
        // and every reactions read succeeds. Each move must re-read,
        // not only the first: the retry delay follows a failed read.
        let groups1 = r#"[{"content":"THUMBS_UP","users":{"totalCount":1}}]"#;
        let groups2 = r#"[{"content":"THUMBS_UP","users":{"totalCount":2}}]"#;
        let json = r#"{"number":1,"title":"t","state":"OPEN","isDraft":false,"author":{"login":"a"},"headRefName":"f","baseRefName":"main","headRefOid":"abc","mergeable":"MERGEABLE","reviewDecision":"","additions":0,"deletions":0,"changedFiles":0,"createdAt":"2026-10-02T00:00:00Z","updatedAt":"2026-10-02T01:00:00Z","mergedAt":null,"closedAt":null,"statusCheckRollup":[],"reviews":[],"reactionGroups":GROUPS}"#;
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) n=$(cat {count}); n=$((n + 1)); echo $n > {count}; if [ $n -ge 3 ]; then groups='{groups2}'; elif [ $n -ge 2 ]; then groups='{groups1}'; else groups='[]'; fi; printf '%s' '{json}' | sed \"s|GROUPS|$groups|\";;\n\
                  api) echo '[]';;\nesac\n",
                log = log.display(),
                count = count.display(),
                json = json,
                groups1 = groups1,
                groups2 = groups2,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, false, true);
        for _ in 0..3 {
            assert_eq!(
                forge.pull_request(url).await.unwrap().reactions,
                Some(vec![])
            );
        }
        // Three comment reads: first, then each moved count.
        assert_eq!(
            sent(dir.path())
                .iter()
                .filter(|l| l.starts_with("api "))
                .count(),
            12
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_failed_thread_read_does_not_throttle_a_thumbs_up_reread() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let count = dir.path().join("count");
        std::fs::write(&count, "0").unwrap();
        let script = dir.path().join("gh");
        // Both watches on. The GraphQL thread read always fails,
        // but reactions succeed; the thumbs-up count then moves
        // 0 to 1 with `updatedAt` unchanged. The thread failure
        // must not suppress the reactions re-read.
        let groups1 = r#"[{"content":"THUMBS_UP","users":{"totalCount":1}}]"#;
        let json = r#"{"number":1,"title":"t","state":"OPEN","isDraft":false,"author":{"login":"a"},"headRefName":"f","baseRefName":"main","headRefOid":"abc","mergeable":"MERGEABLE","reviewDecision":"","additions":0,"deletions":0,"changedFiles":0,"createdAt":"2026-10-02T00:00:00Z","updatedAt":"2026-10-02T01:00:00Z","mergedAt":null,"closedAt":null,"statusCheckRollup":[],"reviews":[],"reactionGroups":GROUPS}"#;
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                  pr) n=$(cat {count}); n=$((n + 1)); echo $n > {count}; if [ $n -ge 2 ]; then groups='{groups1}'; else groups='[]'; fi; printf '%s' '{json}' | sed \"s|GROUPS|$groups|\";;\n\
                  api) for a in \"$@\"; do case \"$a\" in *graphql*) exit 1;; esac; done; case \"$*\" in *pulls/1/comments*) echo '{inline}';; *pulls/1/reviews*) echo '{reviews}';; *) echo '[]';; esac;;\nesac\n",
                log = log.display(),
                count = count.display(),
                json = json,
                groups1 = groups1,
                inline = INLINE_JSON,
                reviews = REVIEWS_JSON,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let forge: &dyn Forge = &gh;
        forge.watch_cooldown(url, true, true);
        let first = forge.pull_request(url).await.unwrap();
        assert_eq!(first.reactions, Some(vec![]));
        assert_eq!(first.thread_resolved, None);
        let second = forge.pull_request(url).await.unwrap();
        assert_eq!(second.reactions, Some(vec![]));
        assert_eq!(second.thread_resolved, None);
        // Two full reads (3 lists + reactions + the failed GraphQL
        // read each): the moved count re-read despite the thread
        // failure on the first read.
        assert_eq!(
            sent(dir.path())
                .iter()
                .filter(|l| l.starts_with("api "))
                .count(),
            10
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_rest_hold_does_not_hold_back_fresh_pr_state() {
        let _guard = HOLD_TEST.lock().unwrap();
        quark_gh::reset_holds_for_tests();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let count = dir.path().join("count");
        std::fs::write(&count, "0").unwrap();
        let script = dir.path().join("gh");
        // `pr view` moves to a new updatedAt on the second call; every
        // `api` call is refused with a rate limit, which puts a hold on.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$1\" in\n\
                 pr) n=$(cat {count}); n=$((n+1)); echo \"$n\" > {count}\n\
                 if [ \"$n\" -ge 2 ]; then upd=2026-10-02T02:00:00Z; else upd=2026-10-02T01:00:00Z; fi\n\
                 echo \"{{\\\"number\\\":1,\\\"title\\\":\\\"t\\\",\\\"state\\\":\\\"OPEN\\\",\\\"isDraft\\\":false,\\\"author\\\":{{\\\"login\\\":\\\"a\\\"}},\\\"headRefName\\\":\\\"f\\\",\\\"baseRefName\\\":\\\"main\\\",\\\"headRefOid\\\":\\\"abc\\\",\\\"mergeable\\\":\\\"MERGEABLE\\\",\\\"reviewDecision\\\":\\\"\\\",\\\"additions\\\":0,\\\"deletions\\\":0,\\\"changedFiles\\\":0,\\\"createdAt\\\":\\\"2026-10-02T00:00:00Z\\\",\\\"updatedAt\\\":\\\"$upd\\\",\\\"mergedAt\\\":null,\\\"closedAt\\\":null,\\\"statusCheckRollup\\\":[],\\\"reviews\\\":[]}}\";;\n\
                 api) echo 'gh: HTTP 403: API rate limit exceeded for user ID 1' >&2; exit 1;;\nesac\n",
                log = log.display(),
                count = count.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhForge::new(script.display().to_string());
        let url = "https://github.com/a/b/pull/1";
        let first = gh.pull_request(url).await.unwrap();
        assert_eq!(first.updated_at.as_deref(), Some("2026-10-02T01:00:00Z"));
        let started = std::time::Instant::now();
        let second = gh.pull_request(url).await.unwrap();
        // Fresh state, fast: the comment read fails at once on the hold
        // instead of sleeping, and no second api call is made.
        assert_eq!(second.updated_at.as_deref(), Some("2026-10-02T02:00:00Z"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let lines = sent(dir.path());
        assert_eq!(lines.iter().filter(|l| l.starts_with("pr ")).count(), 2);
        // One refused comment read plus its one header probe; the
        // second refresh made no api call at all, failing at once.
        assert_eq!(lines.iter().filter(|l| l.starts_with("api ")).count(), 2);
    }

    #[test]
    fn quarks_own_statuses_are_not_checks() {
        let failed = |name: &str| Check {
            name: name.into(),
            status: CheckStatus::Failure,
            conclusion: Some("failure".into()),
            details_url: None,
            started_at: None,
            completed_at: None,
        };
        assert_eq!(checks_state(&[failed("quark/verify")]), ChecksState::None);
        assert_eq!(
            checks_state(&[failed("quark/verify"), failed("ci")]),
            ChecksState::Failing
        );
    }

    #[test]
    fn parses_repository_pages() {
        let page = |name: &str| {
            format!(
                r#"[{{"full_name":"{name}","private":true,"archived":false,"description":null,
                "pushed_at":"2026-10-09T12:00:00Z","ssh_url":"git@github.com:{name}.git",
                "clone_url":"https://github.com/{name}.git","stargazers_count":3}}]"#
            )
        };
        let out = format!("{}\n{}", page("a/one"), page("b/two"));
        let repos = parse_gh_repos(out.as_bytes()).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[1].full_name, "b/two");
        assert_eq!(repos[0].ssh_url, "git@github.com:a/one.git");
        assert!(repos[0].private && repos[0].description.is_none());
        assert!(parse_gh_repos(b"{").is_err());
    }

    #[test]
    fn an_app_token_lists_its_installations_repositories() {
        let out = r#"{"total_count":1,"repositories":[{"full_name":"org/one","private":false,
            "archived":false,"description":"d","pushed_at":"2026-10-09T12:00:00Z",
            "ssh_url":"git@github.com:org/one.git","clone_url":"https://github.com/org/one.git",
            "stargazers_count":0}]}"#;
        let repos = parse_installation_repos(out.as_bytes()).unwrap();
        assert_eq!(repos[0].full_name, "org/one");
        assert!(is_app_token_refusal(&ForgeError::Command(
            "gh: Resource not accessible by integration (HTTP 403)".into()
        )));
        assert!(!is_app_token_refusal(&ForgeError::Command(
            "HTTP 404".into()
        )));
    }

    #[test]
    fn parses_rest_comments_and_links_them_to_reviews() {
        let issue =
            br#"[{"id": 1, "node_id": "IC_1", "user": {"login": "matt"}, "body": "Looks good",
            "created_at": "2026-10-02T10:00:00Z", "updated_at": "2026-10-02T11:00:00Z",
            "html_url": "https://github.com/a/b/pull/1#issuecomment-1"}]
            [{"id": 2, "node_id": "IC_2", "user": null, "body": null}]"#;
        let inline = br#"[{"id": 10, "node_id": "RC_10", "user": {"login": "rev"}, "body": "Why?",
            "pull_request_review_id": 100, "path": "src/a.rs", "line": 7, "original_line": 5,
            "side": "RIGHT", "commit_id": "abc", "created_at": "2026-10-02T10:30:00Z"},
            {"id": 11, "node_id": "RC_11", "user": {"login": "matt"}, "body": "Because.",
            "pull_request_review_id": 101, "path": "src/a.rs", "line": null, "original_line": 5,
            "side": "LEFT", "in_reply_to_id": 10}]"#;
        let reviews = br#"[{"id": 100, "node_id": "PRR_100"}]"#;
        let c = parse_gh_comments(issue, inline, reviews).unwrap();
        assert_eq!(c.len(), 4);
        assert_eq!(
            (c[0].id.as_str(), c[0].kind, c[0].author.as_deref()),
            ("IC_1", PrCommentKind::Conversation, Some("matt"))
        );
        assert_eq!(c[0].updated_at.as_deref(), Some("2026-10-02T11:00:00Z"));
        assert_eq!((c[1].body.as_str(), c[1].author.as_deref()), ("", None));
        assert_eq!(c[2].kind, PrCommentKind::Inline);
        assert_eq!(c[2].review_id.as_deref(), Some("PRR_100"));
        assert_eq!((c[2].line, c[2].side), (Some(7), Some(DiffSide::New)));
        assert_eq!(c[3].in_reply_to.as_deref(), Some("RC_10"));
        assert_eq!(
            c[3].review_id.as_deref(),
            Some("101"),
            "an unlisted review keeps its number"
        );
        assert_eq!((c[3].line, c[3].side), (None, Some(DiffSide::Old)));
        assert!(parse_gh_comments(b"{", b"", b"").is_err());
    }

    #[test]
    fn only_a_readable_repository_says_a_pull_request_does_not_exist() {
        let read = |m: &str| no_such_pull_request("u", ForgeError::Command(m.into()));
        assert!(matches!(
            read("GraphQL: Could not resolve to a PullRequest with the number of 226. (repository.pullRequest)"),
            ForgeError::NotFound(_)
        ));
        assert!(matches!(
            read("GraphQL: Could not resolve to a Repository with the name 'o/r'. (repository)"),
            ForgeError::Command(_)
        ));
    }

    #[test]
    fn parses_pull_request_urls() {
        let r = PrRef::parse("https://github.com/quark-systems/quark/pull/16").unwrap();
        assert_eq!(
            (r.provider, r.host.as_str(), r.repo.as_str(), r.number),
            ("github", "github.com", "quark-systems/quark", 16)
        );
        let r = PrRef::parse("https://gitlab.com/g/sub/repo/-/merge_requests/3").unwrap();
        assert_eq!(
            (r.provider, r.repo.as_str(), r.number),
            ("gitlab", "g/sub/repo", 3)
        );
        assert!(PrRef::parse("http://github.com/a/b/pull/1").is_none());
        assert!(PrRef::parse("https://github.com/a/b/issues/1").is_none());
        assert!(PrRef::parse("https://github.com/a/b/pull/0").is_none());
        assert!(PrRef::parse("https://github.com/a/b/c/pull/1").is_none());
    }

    #[test]
    fn parses_gh_view() {
        let pr = parse_gh_view(
            br#"{
            "number": 16, "title": "PR center", "state": "OPEN", "isDraft": false,
            "author": {"login": "mattsanchez"}, "headRefName": "f", "baseRefName": "main",
            "headRefOid": "abc", "mergeable": "MERGEABLE", "reviewDecision": "",
            "additions": 10, "deletions": 2, "changedFiles": 3,
            "createdAt": "2026-10-02T00:00:00Z", "updatedAt": "2026-10-02T01:00:00Z",
            "mergedAt": null, "closedAt": null,
            "statusCheckRollup": [
              {"__typename": "CheckRun", "name": "test", "workflowName": "CI",
               "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://x",
               "startedAt": "2026-10-02T00:00:00Z", "completedAt": "2026-10-02T00:05:00Z"},
              {"__typename": "CheckRun", "name": "lint", "workflowName": "CI",
               "status": "IN_PROGRESS", "conclusion": "", "completedAt": "0001-01-01T00:00:00Z"},
              {"__typename": "StatusContext", "context": "deploy", "state": "FAILURE",
               "targetUrl": "https://y"}
            ],
            "reviews": [
              {"id": "R1", "author": {"login": "a"}, "state": "APPROVED", "body": "ok",
               "submittedAt": "2026-10-02T02:00:00Z", "commit": {"oid": "abc"}}
            ]
        }"#,
        )
        .unwrap();
        assert_eq!(pr.state, PullRequestState::Open);
        assert_eq!(pr.mergeable, Mergeability::Mergeable);
        assert_eq!(pr.review_decision, ReviewDecision::None);
        assert_eq!(pr.checks.len(), 3);
        assert_eq!(pr.checks[0].name, "CI / test");
        assert_eq!(pr.checks[0].status, CheckStatus::Success);
        assert_eq!(pr.checks[1].status, CheckStatus::Pending);
        assert_eq!(pr.checks[1].completed_at, None);
        assert_eq!(pr.checks[2].status, CheckStatus::Failure);
        assert_eq!(pr.checks_state(), ChecksState::Failing);
        assert_eq!(pr.reviews[0].state, ReviewState::Approved);
        assert_eq!(pr.reviews[0].commit.as_deref(), Some("abc"));

        let draft = parse_gh_view(br#"{"title":"t","state":"OPEN","isDraft":true}"#).unwrap();
        assert_eq!(draft.state, PullRequestState::Draft);
        assert_eq!(draft.checks_state(), ChecksState::None);
    }

    #[test]
    fn rolls_checks_up() {
        let c = |status| Check {
            name: format!("{status:?}"),
            status,
            conclusion: None,
            details_url: None,
            started_at: None,
            completed_at: None,
        };
        assert_eq!(
            checks_state(&[c(CheckStatus::Success), c(CheckStatus::Neutral)]),
            ChecksState::Passing
        );
        assert_eq!(
            checks_state(&[c(CheckStatus::Success), c(CheckStatus::Pending)]),
            ChecksState::Pending
        );
        assert_eq!(
            checks_state(&[c(CheckStatus::Pending), c(CheckStatus::Cancelled)]),
            ChecksState::Pending
        );
        // A cancelled check on the current head is its own state: not
        // failing, not passing.
        assert_eq!(
            checks_state(&[c(CheckStatus::Success), c(CheckStatus::Cancelled)]),
            ChecksState::Cancelled
        );
        assert_eq!(
            checks_state(&[c(CheckStatus::Cancelled), c(CheckStatus::Failure)]),
            ChecksState::Failing
        );
    }

    #[test]
    fn a_newer_run_overtaking_a_cancelled_one_decides() {
        let rollup = |entries: &str| {
            format!(
                r#"{{"title":"t","state":"OPEN","isDraft":false,"statusCheckRollup":[{entries}]}}"#
            )
        };
        let run = |conclusion: &str, completed: &str| {
            format!(
                r#"{{"__typename":"CheckRun","name":"rust","workflowName":"CI","status":"COMPLETED","conclusion":"{conclusion}","detailsUrl":"https://x","startedAt":"2026-10-02T00:00:00Z","completedAt":"{completed}"}}"#
            )
        };
        // The cancelled run is the older one, whichever order the rollup
        // lists them in: the newer success decides.
        for entries in [
            format!(
                "{},{}",
                run("CANCELLED", "2026-10-02T00:05:00Z"),
                run("SUCCESS", "2026-10-02T00:10:00Z")
            ),
            format!(
                "{},{}",
                run("SUCCESS", "2026-10-02T00:10:00Z"),
                run("CANCELLED", "2026-10-02T00:05:00Z")
            ),
        ] {
            let pr = parse_gh_view(rollup(&entries).as_bytes()).unwrap();
            assert_eq!(pr.checks.len(), 1);
            assert_eq!(pr.checks[0].status, CheckStatus::Success);
            assert_eq!(pr.checks_state(), ChecksState::Passing);
        }
        // A cancellation newer than the last success stands.
        let pr = parse_gh_view(
            rollup(&format!(
                "{},{}",
                run("SUCCESS", "2026-10-02T00:05:00Z"),
                run("CANCELLED", "2026-10-02T00:10:00Z")
            ))
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(pr.checks[0].status, CheckStatus::Cancelled);
        assert_eq!(pr.checks_state(), ChecksState::Cancelled);
    }

    #[test]
    fn a_rerun_in_progress_wins_over_the_finished_run_it_replaced() {
        let rollup = |entries: &str| {
            format!(
                r#"{{"title":"t","state":"OPEN","isDraft":false,"statusCheckRollup":[{entries}]}}"#
            )
        };
        let finished = |conclusion: &str, completed: &str| {
            format!(
                r#"{{"__typename":"CheckRun","name":"rust","workflowName":"CI","status":"COMPLETED","conclusion":"{conclusion}","detailsUrl":"https://x","startedAt":"2026-10-02T00:00:00Z","completedAt":"{completed}"}}"#
            )
        };
        let rerun = r#"{"__typename":"CheckRun","name":"rust","workflowName":"CI","status":"IN_PROGRESS","conclusion":"","detailsUrl":"https://x","startedAt":"2026-10-02T01:00:00Z","completedAt":"0001-01-01T00:00:00Z"}"#;
        // After a success, a cancelled run and a failure alike: the
        // unfinished re-run decides, in either list order.
        for prior in ["SUCCESS", "CANCELLED", "FAILURE"] {
            for entries in [
                format!("{},{}", finished(prior, "2026-10-02T00:05:00Z"), rerun),
                format!("{},{}", rerun, finished(prior, "2026-10-02T00:05:00Z")),
            ] {
                let pr = parse_gh_view(rollup(&entries).as_bytes()).unwrap();
                assert_eq!(pr.checks.len(), 1, "{prior}");
                assert_eq!(
                    pr.checks[0].status,
                    CheckStatus::Pending,
                    "{prior} in {entries}"
                );
                assert_eq!(pr.checks_state(), ChecksState::Pending, "{prior}");
            }
        }
    }

    #[test]
    fn cuts_one_file_out_of_a_patch() {
        let patch = "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-a\n+b\n\
                     diff --git a/old.rs b/new.rs\nsimilarity index 90%\n";
        assert_eq!(
            file_patch(patch, "x.rs").unwrap(),
            "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-a\n+b\n"
        );
        assert!(file_patch(patch, "new.rs").unwrap().contains("similarity"));
        assert!(file_patch(patch, "old.rs").unwrap().contains("similarity"));
        assert_eq!(file_patch(patch, "y.rs"), None);
    }
}
