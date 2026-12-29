//! Pull requests, checks, reviews, verification gates and evidence.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Where a pull request is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Open,
    /// Open but marked as a draft.
    Draft,
    Merged,
    /// Closed without merging.
    Closed,
}

impl PullRequestState {
    pub fn as_str(self) -> &'static str {
        match self {
            PullRequestState::Open => "open",
            PullRequestState::Draft => "draft",
            PullRequestState::Merged => "merged",
            PullRequestState::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<PullRequestState> {
        match s {
            "open" => Some(PullRequestState::Open),
            "draft" => Some(PullRequestState::Draft),
            "merged" => Some(PullRequestState::Merged),
            "closed" => Some(PullRequestState::Closed),
            _ => None,
        }
    }

    /// Merged and closed pull requests no longer change.
    pub fn is_final(self) -> bool {
        matches!(self, PullRequestState::Merged | PullRequestState::Closed)
    }
}

/// A forge login without a bot suffix, as written, e.g.
/// `chatgpt-codex-connector[bot]` becomes `chatgpt-codex-connector`.
/// GitHub names the same bot `chatgpt-codex-connector` in some reads
/// and `chatgpt-codex-connector[bot]` in others.
pub fn login_base(login: &str) -> &str {
    login
        .strip_suffix("[bot]")
        .or_else(|| login.strip_suffix("[BOT]"))
        .unwrap_or(login)
}

/// Whether two forge logins name the same account, ignoring a `[bot]`
/// suffix and case, so a setting written either way matches either
/// form the forge uses.
pub fn same_login(a: &str, b: &str) -> bool {
    login_base(a).eq_ignore_ascii_case(login_base(b))
}

/// Whether the forge can merge the head into the base without conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    /// Not computed yet, or not reported.
    Unknown,
}

/// One state for all of a pull request's checks on its current head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChecksState {
    /// Every check finished and none failed.
    Passing,
    /// At least one check failed.
    Failing,
    /// None failed and at least one has not finished.
    Pending,
    /// None failed or still running, but at least one check was
    /// cancelled before it finished: it says nothing about the change,
    /// and the pull request does not merge until it runs again.
    Cancelled,
    /// No check has reported on the head.
    None,
}

/// What reviewers decided, as the forge sums it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    /// An approving review is required and has not been given.
    ReviewRequired,
    /// The repo requires no review and none decided.
    None,
}

/// The state of one check on a pull request's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// Queued or running.
    Pending,
    Success,
    Failure,
    /// Finished without passing or failing (neutral, skipped).
    Neutral,
    Cancelled,
}

/// One CI check or commit status on a pull request's current head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Check {
    /// Unique per pull request; for GitHub Actions, `workflow / job`.
    pub name: String,
    pub status: CheckStatus,
    /// The forge's own conclusion, e.g. `timed_out`, when it says more than `status`.
    pub conclusion: Option<String>,
    /// Link to the run or its log.
    pub details_url: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

/// What a review said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    /// Started and not submitted yet.
    Pending,
}

/// One submitted review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Review {
    /// The forge's review id.
    pub id: String,
    /// Forge login of the reviewer.
    pub author: Option<String>,
    pub state: ReviewState,
    /// Markdown; may be empty.
    pub body: String,
    pub submitted_at: Option<String>,
    /// Head commit the review was left on.
    pub commit: Option<String>,
}

/// Where a verification gate, or a case in it, stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GateState {
    Pending,
    Running,
    Passed,
    Failed,
    Skipped,
}

/// The verification gates of ADR-15, run in this order before a PR opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GateKind {
    /// The repo's own checks (lint, tests) through the engine's validation.
    Checks,
    /// Playwright journeys declared for the repo in `project.yaml`.
    Journeys,
    /// Holdout tests from the Project repo, never shown to workers. Cases
    /// carry only a category and pass or fail.
    Holdout,
    /// The review loop's Verify step: an agent used the running app through
    /// the repo's verification driver. One case for each feature it tried.
    Verify,
}

/// What a gate artifact is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// A Playwright `trace.zip`; opens in the Playwright trace viewer.
    Trace,
    Screenshot,
    Video,
    Log,
    /// A rendered report, e.g. Playwright's HTML report.
    Report,
}

/// A file a gate produced, served by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EvidenceArtifact {
    /// Stable for the same file of the same pull request.
    pub id: String,
    pub kind: ArtifactKind,
    /// File name, e.g. `trace.zip`.
    pub name: String,
    pub content_type: String,
    pub size_bytes: Option<u64>,
    /// `/v1/pull-requests/{id}/evidence/artifacts/{artifact_id}`.
    pub url: String,
}

/// One case of a gate: a journey, a repo check, or a holdout category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GateCase {
    pub name: String,
    pub state: GateState,
    pub duration_ms: Option<u64>,
    /// Why it failed; absent for holdout cases.
    pub message: Option<String>,
    pub artifacts: Vec<EvidenceArtifact>,
}

/// One verification gate's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Gate {
    pub kind: GateKind,
    pub state: GateState,
    pub summary: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub cases: Vec<GateCase>,
}

/// Verification gate results for a pull request (ADR-15): repo checks,
/// Playwright journeys and holdout tests, with traces and screenshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Evidence {
    /// The commit the gates ran on.
    pub head_sha: Option<String>,
    pub state: GateState,
    /// True when the pull request's head has moved past `head_sha`.
    pub stale: bool,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub gates: Vec<Gate>,
}

/// A pull request opened by one of a Project's tasks, with its checks and
/// reviews as last read from the forge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequest {
    pub id: String,
    pub project_id: String,
    /// The task that opened it.
    pub task_id: Option<String>,
    pub url: String,
    /// `github` or `gitlab`.
    pub provider: String,
    /// Repository path, e.g. `quark-systems/quark`.
    pub repo: String,
    pub number: u64,
    /// Absent until the forge has been read.
    pub title: Option<String>,
    /// The description, Markdown; empty when it has none, absent until the
    /// forge has been read.
    #[serde(default)]
    pub body: Option<String>,
    /// Forge login of the author.
    pub author: Option<String>,
    pub state: PullRequestState,
    pub head_ref: Option<String>,
    pub base_ref: Option<String>,
    /// Head commit the checks and mergeability refer to.
    pub head_sha: Option<String>,
    pub mergeable: Mergeability,
    pub checks_state: ChecksState,
    pub review_decision: ReviewDecision,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    pub checks: Vec<Check>,
    pub reviews: Vec<Review>,
    /// Verification gate results (ADR-15); absent until the gates report.
    pub evidence: Option<Evidence>,
    /// The review loop's rounds, oldest first; empty where it is off.
    #[serde(default)]
    pub rounds: Vec<crate::ReviewRound>,
    /// When the forge reports the PR was opened, updated, merged and closed.
    pub opened_at: Option<String>,
    pub updated_at: Option<String>,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    /// When the daemon last read the forge successfully.
    pub synced_at: Option<String>,
    /// Why the last forge read failed, until one succeeds.
    pub sync_error: Option<String>,
    /// The forge says the repository has no pull request with this number.
    /// Its `state` is `closed`, so it holds no task in review.
    #[serde(default)]
    pub missing: bool,
    /// Why automatic merging is waiting on this pull request, when the
    /// Project has standing approval on. Absent when nothing waits, and
    /// from daemons that do not report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_wait: Option<MergeWait>,
}

/// Why an automatic merge is waiting, in machine-readable form. The
/// `text` says the same thing in plain words; an app that does not know
/// a kind still shows the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeWaitKind {
    /// A message the worker has not answered.
    UnansweredMessage,
    /// Commits the worker has not pushed.
    UnpushedCommits,
    /// Whether the worker has unanswered messages or unpushed commits
    /// could not be checked.
    CheckUnknown,
    /// The worker's host could not be asked about unpushed commits.
    HostUnasked,
    /// The last try brought the pull request up to date and is checking
    /// again before merging.
    BroughtUpToDate,
    /// The last try found the base branch failing.
    MainFailing,
    /// GitHub did not answer the last try.
    GithubUnavailable,
    /// Something else went wrong while merging the last try.
    MergeError,
    /// The last try was refused for good, for the reason in `text`.
    Refused,
    /// GitHub is limiting requests, so nothing is tried until `until`.
    RateLimited,
    /// The Project's cooldown after a pull request leaves draft (and
    /// after any new head) has not run out yet; nothing is tried
    /// until `until`.
    Cooldown,
    /// A review comment on the current head is still unanswered: no
    /// new push, no reply in its threads and no answered message.
    /// Nothing happens at a time, so this wait carries no `until`.
    ReviewUnanswered,
    /// A pull request Quark saw as a draft was marked ready at one
    /// head and a different head was pushed afterwards, with a
    /// different change. Nothing happens at a time: it merges once
    /// the coordinator releases the new head (or the worker pushes
    /// the approved change back), or you can merge by hand.
    ApprovedHeadChanged,
    /// A pull request Quark saw as a draft was marked ready, but the
    /// head that was approved could not be compared with the head
    /// that is there now (GitHub did not answer, the diff was too
    /// large, or a push landed between the marking and Quark's
    /// first look at the ready pull request). Nothing happens at a
    /// time: Quark checks again, and it merges once the heads can
    /// be compared and are the same change, or once the coordinator
    /// releases the head, or you can merge by hand.
    ApprovedHeadUnknown,
}

/// Why automatic merging waits on a pull request, and since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MergeWait {
    pub kind: MergeWaitKind,
    /// Plain words: what waits, and what the person can do.
    pub text: String,
    /// When this wait first appeared, RFC 3339.
    pub since: Option<String>,
    /// When trying resumes, RFC 3339; only for `rate_limited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The head the wait refers to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

/// Payload of `pr.removed`: a pull request taken out of the PR center.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestRemoved {
    pub pull_request_id: String,
    pub task_id: Option<String>,
    pub url: String,
}

/// Payload of `check.updated`: one check that appeared or changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CheckUpdated {
    pub pull_request_id: String,
    pub task_id: Option<String>,
    pub head_sha: Option<String>,
    pub check: Check,
}

/// Payload of `review.updated`: one review that appeared or changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewUpdated {
    pub pull_request_id: String,
    pub task_id: Option<String>,
    pub review: Review,
}

/// A unified diff of a pull request, or of one of its files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestDiff {
    pub pull_request_id: String,
    /// The file this diff covers; absent for the whole pull request.
    pub path: Option<String>,
    pub patch: String,
    /// True when `patch` was cut at the size limit.
    pub truncated: bool,
}

/// The files of a pull request that conflict with its base branch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestConflicts {
    pub pull_request_id: String,
    /// Paths a merge into the base would leave conflicted, as the head names
    /// them; empty when the forge reports no conflict.
    pub files: Vec<String>,
    /// Why the files could not be listed though the forge reports a
    /// conflict: no local clone of the repo, or git could not fetch or merge.
    pub unknown_reason: Option<String>,
}

/// Which side of a diff a line comment is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    /// The changed version (added or context lines).
    New,
    /// The base version (removed lines).
    Old,
}

/// Where on a pull request a comment was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrCommentKind {
    /// On the conversation, not on a line.
    Conversation,
    /// On a line of the diff, in a review.
    Inline,
}

/// One comment on a pull request, as the forge last reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrComment {
    /// The forge's comment id.
    pub id: String,
    pub kind: PrCommentKind,
    /// Forge login of the author.
    pub author: Option<String>,
    /// Markdown.
    pub body: String,
    pub created_at: Option<String>,
    /// Later than `created_at` once the comment was edited.
    pub updated_at: Option<String>,
    /// The comment on the forge.
    pub url: Option<String>,
    /// Inline: the review it was left in (a `Review.id`).
    pub review_id: Option<String>,
    /// Inline: the file, as it appears in the diff.
    pub path: Option<String>,
    /// Inline: the line on `side` in the current diff; absent once the line
    /// is gone from it (outdated).
    pub line: Option<u64>,
    /// Inline: the line on `side` in the diff the comment was left on.
    pub original_line: Option<u64>,
    pub side: Option<DiffSide>,
    /// Inline: the commit the comment was left on.
    pub commit: Option<String>,
    /// Inline: the comment this one replies to.
    pub in_reply_to: Option<String>,
}

/// Payload of `comment.updated`: one comment that appeared, changed or was
/// deleted on the forge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CommentUpdated {
    pub pull_request_id: String,
    pub task_id: Option<String>,
    pub comment: PrComment,
    /// The comment is gone from the forge.
    #[serde(default)]
    pub deleted: bool,
}

/// Inline comments on one line, oldest first: the first starts the thread
/// and the rest reply to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrThread {
    /// The first comment's id.
    pub id: String,
    pub path: String,
    /// The line in the current diff; absent when outdated.
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub side: DiffSide,
    pub commit: Option<String>,
    /// The line is gone from the current diff.
    pub outdated: bool,
    pub comments: Vec<PrComment>,
}

/// What one entry of a pull request's conversation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrEntryKind {
    /// A comment on the conversation: `comment`.
    Comment,
    /// A review: `review`, with the inline threads it started in `threads`.
    Review,
    /// An inline thread whose review the forge did not list: `threads`
    /// holds it alone.
    Thread,
}

/// One entry of a pull request's conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrConversationEntry {
    pub kind: PrEntryKind,
    /// When it was posted; entries are in this order.
    pub at: Option<String>,
    pub comment: Option<PrComment>,
    pub review: Option<Review>,
    #[serde(default)]
    pub threads: Vec<PrThread>,
}

/// A pull request's conversation as last read from its forge, oldest
/// first: comments, and reviews with their inline threads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrConversation {
    pub pull_request_id: String,
    pub entries: Vec<PrConversationEntry>,
}

/// A review comment for the worker that owns the pull request. It is
/// delivered to the worker as a steering message, not posted on the forge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestComment {
    pub text: String,
    /// File the comment is about, as it appears in the diff.
    pub path: Option<String>,
    /// Line in `path` on `side`; requires `path`.
    pub line: Option<u64>,
    /// Default `new`.
    pub side: Option<DiffSide>,
}

/// Which version of a pull request's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrFileSide {
    /// Before the change: the file where the head branched from the base.
    Base,
    /// After the change: the file at the head commit.
    Head,
}

/// How to merge a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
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
}

/// Request body for `POST /v1/pull-requests/{id}:merge`; may be empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MergePullRequest {
    /// The first method the repository allows, preferring squash, then a merge commit, then rebase; GitLab uses the project's own setting. A method the repository disallows is refused.
    pub method: Option<MergeMethod>,
}

/// A repository the forge account can reach, offered when adding
/// repositories to a Project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ForgeRepository {
    /// `owner/name`.
    pub full_name: String,
    pub private: bool,
    pub archived: bool,
    pub description: Option<String>,
    /// Last push, RFC 3339.
    pub pushed_at: Option<String>,
    /// SSH clone URL, e.g. `git@github.com:owner/name.git`.
    pub ssh_url: String,
    /// HTTPS clone URL.
    pub clone_url: String,
}
