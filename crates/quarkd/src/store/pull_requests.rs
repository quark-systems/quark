//! The PR center's projection: `pull_requests`, `checks` and `reviews`.
//!
//! Which pull requests exist comes from the tasks (the engine records the URL
//! each task opened); everything else is what the forge last reported. Each
//! change emits `pr.updated`, `check.updated` or `review.updated` in the same
//! transaction.

use std::collections::HashSet;

use base64::Engine as _;
use quark_systems::{
    Check, CheckStatus, CheckUpdated, ChecksState, CommentUpdated, DiffSide, EventType, Evidence,
    MergeWait, MergeWaitKind, Mergeability, PrComment, PrCommentKind, PrConversation,
    PrConversationEntry, PrEntryKind, PrThread, PullRequest, PullRequestRemoved, PullRequestState,
    Review, ReviewDecision, ReviewState, ReviewUpdated, Task, TaskState, TranscriptEntry,
    TranscriptRole,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::{
    append_event, finish_task, new_id, task_from_row, Result, Store, StoreError, TaskTarget,
    TASK_SELECT,
};
use crate::forge::{ForgePr, PrRef};
use crate::now_rfc3339;

/// A pull request the PR center reads from its forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrSyncTarget {
    pub id: String,
    pub project_id: String,
    pub url: String,
    pub state: PullRequestState,
    /// Never read from the forge yet.
    pub never_synced: bool,
}

/// A pull request with the task that owns it, for comments and merges.
#[derive(Debug, Clone, PartialEq)]
pub struct PrOwner {
    pub pull_request: PullRequest,
    /// The owning task's engine coordinates; `None` when no task owns it.
    pub task: Option<TaskTarget>,
}

/// One wait row as stored, including `from_sha`, which the
/// app-facing [`MergeWait`] does not carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeWaitRow {
    pub kind: MergeWaitKind,
    pub text: String,
    pub since: Option<String>,
    pub until: Option<String>,
    pub head_sha: Option<String>,
    pub from_sha: Option<String>,
}

/// When a pull request's merge cooldown began: the first forge read
/// that saw it out of draft on `head_sha`. A head Quark itself
/// rebased keeps the epoch, with `from_sha` the head it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCooldown {
    pub head_sha: Option<String>,
    pub from_sha: Option<String>,
    /// RFC 3339 epoch start.
    pub since: String,
}

/// What the store knows about a pull request's approved head, from
/// [`Store::approved_head`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedHead {
    /// The head the pull request was marked ready at (or the last
    /// head the coordinator released). While `unknown`, the head
    /// at Quark's first look at the ready pull request.
    pub head_sha: Option<String>,
    /// The approved head's content id, once read.
    pub patch_id: Option<String>,
    /// Quark has seen the pull request as a draft.
    pub seen_draft: bool,
    /// The approved head could not be told: a push landed between
    /// the marking and Quark's first look at the ready pull request.
    pub unknown: bool,
    /// The held head the coordinator was told of, if any.
    pub told_head_sha: Option<String>,
    /// A head already judged a different change from the approved
    /// head, as `(approved head, judged head)`.
    pub judged: Option<(String, String)>,
}

/// What the store knows about telling the engine of a merge, from
/// [`Store::merge_tell_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeTellState {
    /// Told already, in the `landed` state it is in now.
    pub told: bool,
    /// Told in the other `landed` state, when one was recorded.
    pub other: Option<bool>,
    /// The pull request had already merged when the hold rules arrived.
    pub pre_feature: bool,
    /// The task has another pull request the forge has read and still
    /// shows open or in draft. A pull request never read from the forge
    /// does not count; it may not exist at all.
    pub has_open_sibling: bool,
}

/// A merged pull request the Project's coordinator opened itself and has
/// not yet been told merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorMerge {
    pub id: String,
    pub project_id: String,
    pub url: String,
    /// The Project's workspace root; `None` when it has none attached.
    pub workspace_path: Option<String>,
}

/// A task in review whose every pull request was closed unmerged.
#[derive(Debug, Clone, PartialEq)]
pub struct AbandonedTask {
    pub task: TaskTarget,
    pub urls: Vec<String>,
}

/// SQL, for the pull request row aliased `$a`: its base branch is a merge
/// target. The repository's default branch always is. In a repo whose
/// Project lets it merge into any branch (see
/// [`quark_systems::MergeTargets`], mirrored in the `merge_targets` table as
/// a `*` row), so is every other branch except one a task's pull request is
/// on: that is a stack, which merges from the bottom up. A pull request no
/// task owns, such as an integration branch's promotion pull request, does
/// not make its branch a stack. Expects `$a.base_ref` and
/// `$a.default_branch` not NULL.
macro_rules! is_target {
    ($a:literal) => {
        concat!(
            "(",
            $a,
            ".base_ref = ",
            $a,
            ".default_branch OR (EXISTS (SELECT 1 FROM merge_targets mt
                WHERE mt.project_id = ",
            $a,
            ".project_id AND mt.repo = ",
            $a,
            ".repo AND mt.branch = '*' AND mt.allowed = 1)
              AND NOT EXISTS (SELECT 1 FROM pull_requests sh
                WHERE sh.project_id = ",
            $a,
            ".project_id AND sh.repo = ",
            $a,
            ".repo AND sh.head_ref = ",
            $a,
            ".base_ref AND sh.task_id IS NOT NULL)))"
        )
    };
}

/// SQL: the branch a pull request stacked on `$below` lands on once
/// `$below` merges: `$below`'s base when that is a merge target, otherwise
/// `$a`'s default branch.
macro_rules! landing_branch {
    ($a:literal, $below:literal) => {
        concat!(
            "(CASE WHEN ",
            $below,
            ".base_ref IS NOT NULL AND ",
            $below,
            ".default_branch IS NOT NULL AND ",
            is_target!($below),
            " THEN ",
            $below,
            ".base_ref ELSE ",
            $a,
            ".default_branch END)"
        )
    };
}

/// The SQL of [`LANDED`], as a literal so [`TASK_LANDED`] can reuse it.
macro_rules! landed_sql {
    () => {
        concat!(
            "(pr.state = 'merged' AND (pr.default_branch IS NULL
    OR pr.base_ref IS NULL OR ",
            is_target!("pr"),
            "
    OR EXISTS (SELECT 1 FROM pull_requests parent
        WHERE parent.project_id = pr.project_id AND parent.repo = pr.repo
          AND parent.head_ref = pr.base_ref AND parent.state = 'merged'
          AND parent.base_ref IS NOT NULL AND parent.default_branch IS NOT NULL
          AND ",
            is_target!("parent"),
            "
          AND parent.merged_at >= pr.merged_at)))"
        )
    };
}

/// SQL: the pull request `pr` merged and its change reached a merge target
/// (the default branch, or another branch its Project allows). A merge
/// into another branch lands only when that branch's own pull request
/// merged into a target at or after it; merged before, it never carries
/// the change. A row whose default branch was never read counts as landed.
pub(super) const LANDED: &str = landed_sql!();

/// SQL: every pull request the task `tasks` reported landed or was closed
/// unmerged, and at least one landed. A task that opened several, such as a
/// stack, is done only once the last of them lands. Pull requests are
/// matched by URL, not by which task owns them: a task that worked on
/// another task's pull request (a review, a rebase) is done when it lands.
/// One the PR center has not recorded yet counts as not landed. A task
/// whose worker is still on it (`running`, `needs_decision`) has not landed:
/// a pull request it named mid-task can merge before the rest of its work
/// is done; its `done` puts it in review, and it lands from there.
pub(super) const TASK_LANDED: &str = concat!(
    "(tasks.state NOT IN ('running', 'needs_decision') AND NOT EXISTS (SELECT 1 FROM task_pull_requests tp JOIN pull_requests pr
        ON pr.project_id = tasks.project_id AND pr.url = tp.url
        WHERE tp.task_id = tasks.id AND pr.leftovers IS NOT NULL AND pr.leftovers <> '')
      AND EXISTS (SELECT 1 FROM task_pull_requests tp JOIN pull_requests pr
        ON pr.project_id = tasks.project_id AND pr.url = tp.url
        WHERE tp.task_id = tasks.id AND ",
    landed_sql!(),
    ") AND NOT EXISTS (SELECT 1 FROM task_pull_requests tp LEFT JOIN pull_requests pr
        ON pr.project_id = tasks.project_id AND pr.url = tp.url
        WHERE tp.task_id = tasks.id
          AND (pr.id IS NULL OR (pr.state <> 'closed' AND NOT ",
    landed_sql!(),
    "))))"
);

/// SQL, with `below` a pull request whose head is `pr`'s base: `pr` is
/// stacked off the default branch, `below` was closed without merging, and
/// no pull request of that branch merged or is still open.
const BELOW_CLOSED: &str = concat!(
    "pr.default_branch IS NOT NULL AND pr.base_ref IS NOT NULL
    AND NOT ",
    is_target!("pr"),
    " AND below.state = 'closed'
    AND NOT EXISTS (SELECT 1 FROM pull_requests other
        WHERE other.project_id = pr.project_id AND other.repo = pr.repo
          AND other.head_ref = pr.base_ref AND other.id <> pr.id
          AND other.state IN ('open', 'draft', 'merged'))"
);

/// SQL: the pull request `pr` merged into another branch and its change
/// will not reach the default branch: no pull request of that branch is
/// still open to carry it there.
const STRANDED: &str = concat!(
    "(pr.state = 'merged' AND pr.default_branch IS NOT NULL
    AND pr.base_ref IS NOT NULL AND NOT ",
    is_target!("pr"),
    "
    AND NOT EXISTS (SELECT 1 FROM pull_requests parent
        WHERE parent.project_id = pr.project_id AND parent.repo = pr.repo
          AND parent.head_ref = pr.base_ref
          AND (parent.state IN ('open', 'draft')
               OR (parent.state = 'merged' AND parent.base_ref IS NOT NULL
                   AND parent.default_branch IS NOT NULL AND ",
    is_target!("parent"),
    "
                   AND parent.merged_at >= pr.merged_at))))"
);

/// A merged pull request whose change missed the default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedMerge {
    pub id: String,
    pub project_id: String,
    pub url: String,
    /// The branch it merged into.
    pub base: String,
    pub default_branch: String,
    /// The owning task's engine id, when a task owns it.
    pub task: Option<String>,
    pub workspace_path: Option<String>,
}

/// An open pull request whose base branch's own pull request was closed
/// without merging, and none merged or is still open: its base was
/// abandoned. Quark flags it and leaves the fix to a person or the
/// coordinator (Matt, 2026-12-03), since its branch still carries the
/// closed pull request's commits.
#[derive(Debug, Clone, PartialEq)]
pub struct BaseClosed {
    pub owner: PrOwner,
    pub base: String,
    /// The closed pull request below it.
    pub below: String,
    pub default_branch: String,
}

/// An open pull request whose base branch's own pull request already
/// merged, so it would merge into a branch nothing carries any further.
#[derive(Debug, Clone, PartialEq)]
pub struct Retarget {
    pub owner: PrOwner,
    pub base: String,
    pub default_branch: String,
}

const PR_COLUMNS: &str = "id, project_id, task_id, url, provider, repo, number, title, author, \
    state, head_ref, base_ref, head_sha, mergeable, checks_state, review_decision, additions, \
    deletions, changed_files, opened_at, updated_at, merged_at, closed_at, synced_at, sync_error, \
    evidence, body, missing";

/// How long checks may take to show up on a head Quark brought up to date.
const CHECKS_START: time::Duration = time::Duration::minutes(10);

impl Store {
    /// Records a pull request row for every task that reports one, links it
    /// to its task, and returns the pull requests worth reading from the
    /// forge: every one that is not merged or closed, was never read, or is
    /// missing (its number may be given to a pull request later).
    pub fn ensure_pull_requests(&self) -> Result<Vec<PrSyncTarget>> {
        self.write(|tx, events| {
            let sources: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT t.id, t.project_id, tp.url FROM task_pull_requests tp
                     JOIN tasks t ON t.id = tp.task_id
                     ORDER BY t.created_at, t.id, tp.created_at, tp.rowid",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for (task_id, project_id, url) in sources {
                let Some(r) = PrRef::parse(&url) else {
                    continue;
                };
                let existing: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT id, task_id FROM pull_requests WHERE project_id = ?1 AND url = ?2",
                        params![project_id, url],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                match existing {
                    Some((_, Some(_))) => {}
                    Some((id, None)) => {
                        tx.execute(
                            "UPDATE pull_requests SET task_id = ?2 WHERE id = ?1",
                            params![id, task_id],
                        )?;
                        emit_pr(tx, events, &id)?;
                    }
                    None => {
                        let id = new_id("pr");
                        tx.execute(
                            "INSERT INTO pull_requests (id, project_id, task_id, url, provider,
                                 repo, number, state, mergeable, checks_state, review_decision,
                                 created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', 'unknown', 'none',
                                 'none', ?8)",
                            params![
                                id,
                                project_id,
                                task_id,
                                url,
                                r.provider,
                                r.repo,
                                r.number as i64,
                                now_rfc3339()
                            ],
                        )?;
                        quark_telemetry::capture(quark_telemetry::events::pr_opened(
                            &project_id,
                            r.provider,
                            "worker",
                        ));
                        emit_pr(tx, events, &id)?;
                    }
                }
            }
            let mut stmt = tx.prepare(
                "SELECT id, project_id, url, state, synced_at IS NULL FROM pull_requests
                 WHERE state IN ('open', 'draft') OR synced_at IS NULL OR missing = 1
                 ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(PrSyncTarget {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    url: r.get(2)?,
                    state: PullRequestState::parse(&r.get::<_, String>(3)?)
                        .unwrap_or(PullRequestState::Open),
                    never_synced: r.get(4)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records what the forge reported for a pull request. Emits
    /// `check.updated` and `review.updated` for each check and review that
    /// appeared or changed, then `pr.updated` when anything changed.
    pub fn apply_forge_pr(&self, id: &str, pr: &ForgePr) -> Result<PullRequest> {
        let (new, ended) = self.write(|tx, events| {
            let old = get_pr(tx, id)?;
            let checks_state = pr.checks_state();
            tx.execute(
                "UPDATE pull_requests SET title = ?2, author = ?3, state = ?4, head_ref = ?5,
                     base_ref = ?6, head_sha = ?7, mergeable = ?8, checks_state = ?9,
                     review_decision = ?10, additions = ?11, deletions = ?12,
                     changed_files = ?13, opened_at = ?14, updated_at = ?15, merged_at = ?16,
                     closed_at = ?17, synced_at = ?18, sync_error = NULL, missing = 0, body = ?19,
                     default_branch = COALESCE(?20, default_branch)
                 WHERE id = ?1",
                params![
                    id,
                    pr.title,
                    pr.author,
                    pr.state.as_str(),
                    pr.head_ref,
                    pr.base_ref,
                    pr.head_sha,
                    enum_str(&pr.mergeable)?,
                    enum_str(&checks_state)?,
                    enum_str(&pr.review_decision)?,
                    pr.additions.map(|n| n as i64),
                    pr.deletions.map(|n| n as i64),
                    pr.changed_files.map(|n| n as i64),
                    pr.opened_at,
                    pr.updated_at,
                    pr.merged_at,
                    pr.closed_at,
                    now_rfc3339(),
                    pr.body,
                    pr.default_branch,
                ],
            )?;

            // A pull request Quark has seen as a draft remembers the
            // head it was marked ready at. Back in draft it has none
            // again; merged drops the row, closed keeps it, so a
            // reopened pull request is still held. A marking on a
            // head different from the one stored as draft is
            // unknown first: only a later answer, applied while
            // the row is still in that state, may call it approved.
            if pr.state == PullRequestState::Merged {
                tx.execute(
                    "DELETE FROM pr_approved_heads WHERE pull_request_id = ?1",
                    [id],
                )?;
            } else if pr.state == PullRequestState::Draft {
                tx.execute(
                    "INSERT INTO pr_approved_heads (pull_request_id, head_sha, patch_id, seen_draft, unknown, told_head_sha, judged_approved_sha, judged_head_sha)
                     VALUES (?1, NULL, NULL, 1, 0, NULL, NULL, NULL)
                     ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = NULL, patch_id = NULL,
                         seen_draft = 1, unknown = 0, told_head_sha = NULL,
                         judged_approved_sha = NULL, judged_head_sha = NULL",
                    [id],
                )?;
            } else if old.state == PullRequestState::Draft {
                let unknown = pr.head_sha != old.head_sha;
                tx.execute(
                    "INSERT INTO pr_approved_heads (pull_request_id, head_sha, patch_id, seen_draft, unknown, told_head_sha, judged_approved_sha, judged_head_sha)
                     VALUES (?1, ?2, NULL, 1, ?3, NULL, NULL, NULL)
                     ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = excluded.head_sha,
                         patch_id = NULL, seen_draft = 1, unknown = excluded.unknown,
                         told_head_sha = NULL, judged_approved_sha = NULL, judged_head_sha = NULL",
                    params![id, pr.head_sha, unknown as i64],
                )?;
            }

            // Checks belong to the current head: ones that no longer report
            // are dropped.
            let names: Vec<&str> = pr.checks.iter().map(|c| c.name.as_str()).collect();
            for gone in old
                .checks
                .iter()
                .filter(|c| !names.contains(&c.name.as_str()))
            {
                tx.execute(
                    "DELETE FROM checks WHERE pull_request_id = ?1 AND name = ?2",
                    params![id, gone.name],
                )?;
            }
            for check in &pr.checks {
                if old.checks.iter().any(|c| c == check) {
                    continue;
                }
                tx.execute(
                    "INSERT INTO checks (pull_request_id, name, status, conclusion, details_url,
                         started_at, completed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (pull_request_id, name) DO UPDATE SET status = excluded.status,
                         conclusion = excluded.conclusion, details_url = excluded.details_url,
                         started_at = excluded.started_at, completed_at = excluded.completed_at",
                    params![
                        id,
                        check.name,
                        enum_str(&check.status)?,
                        check.conclusion,
                        check.details_url,
                        check.started_at,
                        check.completed_at
                    ],
                )?;
                append_event(
                    tx,
                    events,
                    Some(&old.project_id),
                    EventType::CheckUpdated,
                    serde_json::to_value(CheckUpdated {
                        pull_request_id: id.to_string(),
                        task_id: old.task_id.clone(),
                        head_sha: pr.head_sha.clone(),
                        check: check.clone(),
                    })?,
                )?;
            }

            let ids: Vec<&str> = pr.reviews.iter().map(|r| r.id.as_str()).collect();
            for gone in old.reviews.iter().filter(|r| !ids.contains(&r.id.as_str())) {
                tx.execute(
                    "DELETE FROM reviews WHERE pull_request_id = ?1 AND id = ?2",
                    params![id, gone.id],
                )?;
            }
            for review in &pr.reviews {
                if old.reviews.iter().any(|r| r == review) {
                    continue;
                }
                tx.execute(
                    "INSERT INTO reviews (pull_request_id, id, author, state, body, submitted_at,
                         commit_sha)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (pull_request_id, id) DO UPDATE SET author = excluded.author,
                         state = excluded.state, body = excluded.body,
                         submitted_at = excluded.submitted_at, commit_sha = excluded.commit_sha",
                    params![
                        id,
                        review.id,
                        review.author,
                        enum_str(&review.state)?,
                        review.body,
                        review.submitted_at,
                        review.commit
                    ],
                )?;
                append_event(
                    tx,
                    events,
                    Some(&old.project_id),
                    EventType::ReviewUpdated,
                    serde_json::to_value(ReviewUpdated {
                        pull_request_id: id.to_string(),
                        task_id: old.task_id.clone(),
                        review: review.clone(),
                    })?,
                )?;
            }

            if let Some(comments) = &pr.comments {
                apply_comments(tx, events, &old, comments)?;
            }
            if let Some(reactions) = &pr.reactions {
                tx.execute(
                    "DELETE FROM pr_reactions WHERE pull_request_id = ?1",
                    [id],
                )?;
                for reaction in reactions {
                    tx.execute(
                        "INSERT INTO pr_reactions (pull_request_id, user, content, created_at)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (pull_request_id, user, content) DO UPDATE SET created_at = excluded.created_at",
                        params![id, reaction.user, reaction.content, reaction.created_at],
                    )?;
                }
            }
            if let Some(resolved) = &pr.thread_resolved {
                tx.execute(
                    "DELETE FROM pr_thread_resolved WHERE pull_request_id = ?1",
                    [id],
                )?;
                for thread in resolved {
                    tx.execute(
                        "INSERT INTO pr_thread_resolved (pull_request_id, thread_id, resolved)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT (pull_request_id, thread_id) DO UPDATE SET resolved = excluded.resolved",
                        params![id, thread.thread_id, thread.resolved as i64],
                    )?;
                }
            }
            apply_merge_cooldown(tx, &old, pr)?;

            // A wait belongs to one open head: it goes when the pull
            // request merges or closes, or when its head moves. A
            // brought-up-to-date wait is decided by the stored
            // commits: at the new commit it keeps while checks are
            // pending or none have started and goes once they end;
            // still at the commit it was rebased from, it keeps;
            // any other commit, it goes.
            if pr.state.is_final() {
                tx.execute(
                    "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                )?;
            } else {
                let wait: Option<(String, Option<String>, Option<String>)> = tx
                    .query_row(
                        "SELECT kind, head_sha, from_sha FROM pr_merge_waits WHERE pull_request_id = ?1",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let drop = match &wait {
                    None => pr.head_sha != old.head_sha,
                    Some((kind, stored, from)) if kind == "brought_up_to_date" => {
                        if pr.head_sha.as_deref() == Some(stored.as_deref().unwrap_or("")) {
                            !matches!(
                                pr.checks_state(),
                                ChecksState::Pending | ChecksState::None
                            )
                        } else {
                            pr.head_sha.as_deref() != from.as_deref()
                        }
                    }
                    Some(_) => pr.head_sha != old.head_sha,
                };
                if drop {
                    tx.execute(
                        "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                        [id],
                    )?;
                }
            }
            let new = get_pr(tx, id)?;
            // A merge finishes the task that opened the pull request once
            // every other pull request it opened landed too (or was closed).
            // The snapshot projection does the same for merges it sees later.
            if new.state.is_final() {
                if let Some(task_id) = &new.task_id {
                    let task = tx
                        .query_row(
                            &format!("{TASK_SELECT} WHERE id = ?1 AND {TASK_LANDED}"),
                            [task_id],
                            task_from_row,
                        )
                        .optional()?;
                    // An InReview task waits for `finish_landed`: the PR
                    // center marks leftovers (unanswered messages, unpushed
                    // commits) between the sync and that call, and a task
                    // with leftovers must not be finished here.
                    if let Some(task) = task.filter(|t| t.state != TaskState::InReview) {
                        finish_task(tx, events, &task)?;
                    }
                }
            }
            if !same_apart_from_sync_time(&old, &new) {
                append_event(
                    tx,
                    events,
                    Some(&new.project_id),
                    EventType::PrUpdated,
                    serde_json::to_value(&new)?,
                )?;
            }
            let ended = new.state.is_final() && !old.state.is_final();
            Ok((new, ended))
        })?;
        if ended {
            quark_telemetry::capture(pr_finished(&new));
        }
        Ok(new)
    }

    /// The merge cooldown's epoch for `id`, if one is running.
    pub fn merge_cooldown(&self, id: &str) -> Result<Option<MergeCooldown>> {
        self.read(|c| {
            Ok(c
                .query_row(
                    "SELECT head_sha, from_sha, since FROM pr_merge_cooldowns WHERE pull_request_id = ?1",
                    [id],
                    |r| {
                        Ok(MergeCooldown {
                            head_sha: r.get(0)?,
                            from_sha: r.get(1)?,
                            since: r.get(2)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    /// The head a pull request Quark saw as a draft was marked ready
    /// at, if it has one; `patch_id` is the approved head's
    /// content id once Quark has read its diff.
    pub fn approved_head(&self, id: &str) -> Result<Option<ApprovedHead>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT head_sha, patch_id, seen_draft, unknown, told_head_sha,
                        judged_approved_sha, judged_head_sha
                 FROM pr_approved_heads WHERE pull_request_id = ?1",
                [id],
                |r| {
                    let judged: Option<(String, String)> = match (r.get(5)?, r.get(6)?) {
                        (Some(a), Some(h)) => Some((a, h)),
                        _ => None,
                    };
                    Ok(ApprovedHead {
                        head_sha: r.get(0)?,
                        patch_id: r.get(1)?,
                        seen_draft: r.get::<_, i64>(2)? != 0,
                        unknown: r.get::<_, i64>(3)? != 0,
                        told_head_sha: r.get(4)?,
                        judged,
                    })
                },
            )
            .optional()?)
        })
    }

    /// Records the content id of `id`'s approved head, read while
    /// the pull request still sits on it. Applies only while the
    /// row still names `head` as approved and has no id yet.
    pub fn set_approved_patch_id(&self, id: &str, head: &str, patch_id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pr_approved_heads SET patch_id = ?3
                 WHERE pull_request_id = ?1 AND head_sha = ?2 AND patch_id IS NULL AND unknown = 0",
                params![id, head, patch_id],
            )?;
            Ok(())
        })
    }

    /// Turns an unknown approval (written by the forge read that
    /// first saw the ready pull request) into an approval of
    /// `approved`. Applies only while the row is still unknown
    /// for the first-look `seen_head`: a new draft or a further
    /// push in between must not be overwritten by the answer.
    pub fn resolve_approved_unknown(
        &self,
        id: &str,
        seen_head: &str,
        approved: &str,
        patch_id: Option<&str>,
    ) -> Result<bool> {
        self.write(|tx, _| {
            let changed = tx.execute(
                "UPDATE pr_approved_heads SET head_sha = ?3, patch_id = ?4, unknown = 0,
                        told_head_sha = NULL, judged_approved_sha = NULL, judged_head_sha = NULL
                 WHERE pull_request_id = ?1 AND unknown = 1 AND head_sha = ?2",
                params![id, seen_head, approved, patch_id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Records that the coordinator was told of a hold on `head`.
    pub fn set_approved_told(&self, id: &str, head: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pr_approved_heads SET told_head_sha = ?2 WHERE pull_request_id = ?1",
                params![id, head],
            )?;
            Ok(())
        })
    }

    /// Remembers that `head` was judged a different change from
    /// the approved `approved` head, so a held pass asks GitHub
    /// nothing again until one of them changes.
    pub fn record_approved_judged(&self, id: &str, approved: &str, head: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pr_approved_heads SET judged_approved_sha = ?2, judged_head_sha = ?3
                 WHERE pull_request_id = ?1 AND head_sha = ?2 AND unknown = 0",
                params![id, approved, head],
            )?;
            Ok(())
        })
    }

    /// Releases `head` of `id`: it becomes the approved head, so
    /// a rebase Quark does from it merges, and a further push is
    /// held again. Clears any approved-head wait on it.
    pub fn release_approved_head(&self, id: &str, head: &str) -> Result<bool> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "UPDATE pr_approved_heads SET head_sha = ?2, patch_id = NULL, unknown = 0,
                        told_head_sha = NULL, judged_approved_sha = NULL, judged_head_sha = NULL
                 WHERE pull_request_id = ?1 AND seen_draft = 1",
                params![id, head],
            )?;
            if changed > 0 {
                tx.execute(
                    "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1
                     AND kind IN ('approved_head_changed', 'approved_head_unknown')",
                    [id],
                )?;
                emit_pr(tx, events, id)?;
            }
            Ok(changed > 0)
        })
    }

    /// Clears only the approved-head waits on `id`, leaving any
    /// other hold (unanswered message, unpushed commits) with its
    /// start, so its report time still passes.
    pub fn clear_approved_waits(&self, id: &str) -> Result<bool> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1
                 AND kind IN ('approved_head_changed', 'approved_head_unknown')",
                [id],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(changed > 0)
        })
    }

    /// The reactions the forge last reported for `id`.
    pub fn reactions_for(&self, id: &str) -> Result<Vec<crate::forge::PrReaction>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT user, content, created_at FROM pr_reactions WHERE pull_request_id = ?1",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok(crate::forge::PrReaction {
                    user: r.get(0)?,
                    content: r.get(1)?,
                    created_at: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Which inline threads of `id` the forge last reported resolved,
    /// keyed by the first comment's id.
    pub fn thread_resolved(&self, id: &str) -> Result<std::collections::HashMap<String, bool>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT thread_id, resolved FROM pr_thread_resolved WHERE pull_request_id = ?1",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records why reading a pull request failed. Emits `pr.updated` only
    /// when the reason changed.
    pub fn set_pr_sync_error(&self, id: &str, error: &str) -> Result<()> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "UPDATE pull_requests SET sync_error = ?2 WHERE id = ?1 AND sync_error IS NOT ?2",
                params![id, error],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(())
        })
    }

    /// Records that the forge has no such pull request. The first time only
    /// the reason is kept, since a forge can lag behind a pull request just
    /// opened; when the next read says so too it is marked `missing` and
    /// closed, so it stops holding its tasks in review. A later read that
    /// finds it undoes this.
    pub fn set_pr_missing(&self, id: &str, error: &str) -> Result<()> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "UPDATE pull_requests SET missing = 1, state = 'closed'
                 WHERE id = ?1 AND sync_error = ?2 AND missing = 0 AND state <> 'merged'",
                params![id, error],
            )? + tx.execute(
                "UPDATE pull_requests SET sync_error = ?2 WHERE id = ?1 AND sync_error IS NOT ?2",
                params![id, error],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(())
        })
    }

    /// A pull request with every task that names it, its owner included.
    pub fn pull_request_tasks(&self, id: &str) -> Result<(PullRequest, Vec<TaskTarget>)> {
        self.read(|c| {
            let pr = get_pr(c, id)?;
            let mut stmt = c.prepare(
                "SELECT t.project_id, t.engine_id, p.workspace_path
                 FROM tasks t JOIN projects p ON p.id = t.project_id
                 WHERE t.id = ?1 OR (t.project_id = ?2 AND EXISTS (
                     SELECT 1 FROM task_pull_requests tp WHERE tp.task_id = t.id AND tp.url = ?3))
                 ORDER BY t.created_at, t.id",
            )?;
            let tasks = stmt
                .query_map(params![pr.task_id, pr.project_id, pr.url], |r| {
                    Ok(TaskTarget {
                        project_id: r.get(0)?,
                        engine_id: r.get(1)?,
                        workspace_path: r.get(2)?,
                    })
                })?
                .collect::<std::result::Result<_, _>>()?;
            Ok((pr, tasks))
        })
    }

    /// The Project's pull request at `url`.
    pub fn pull_request_by_url(&self, project_id: &str, url: &str) -> Result<PullRequest> {
        self.read(|c| {
            let id: String = c
                .query_row(
                    "SELECT id FROM pull_requests WHERE project_id = ?1 AND url = ?2",
                    params![project_id, url],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            get_pr(c, &id)
        })
    }

    /// Takes a pull request out of the PR center and off every task that
    /// names it, for good: those tasks naming it again does not bring it
    /// back. Nothing changes on the forge. Emits `pr.removed`, and
    /// `task.state_changed` for each task whose own link it was.
    pub fn remove_pull_request(&self, id: &str) -> Result<()> {
        self.write(|tx, events| {
            let pr = get_pr(tx, id)?;
            tx.execute(
                "INSERT OR IGNORE INTO removed_task_pull_requests (task_id, url, removed_at)
                 SELECT t.id, ?2, ?4 FROM tasks t
                 WHERE t.id = ?3 OR (t.project_id = ?1 AND EXISTS (
                     SELECT 1 FROM task_pull_requests tp WHERE tp.task_id = t.id AND tp.url = ?2))",
                params![pr.project_id, pr.url, pr.task_id, now_rfc3339()],
            )?;
            tx.execute(
                "DELETE FROM task_pull_requests WHERE url = ?2
                   AND task_id IN (SELECT id FROM tasks WHERE project_id = ?1)",
                params![pr.project_id, pr.url],
            )?;
            tx.execute(
                "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                [id],
            )?;
            tx.execute("DELETE FROM pull_requests WHERE id = ?1", [id])?;
            let linked: Vec<Task> = {
                let mut stmt = tx.prepare(&format!(
                    "{TASK_SELECT} WHERE project_id = ?1 AND pull_request_url = ?2"
                ))?;
                let rows = stmt.query_map(params![pr.project_id, pr.url], task_from_row)?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for mut task in linked {
                task.pull_request_url = tx
                    .query_row(
                        "SELECT url FROM task_pull_requests WHERE task_id = ?1
                         ORDER BY rowid DESC LIMIT 1",
                        [&task.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                tx.execute(
                    "UPDATE tasks SET pull_request_url = ?2 WHERE id = ?1",
                    params![task.id, task.pull_request_url],
                )?;
                append_event(
                    tx,
                    events,
                    Some(&task.project_id),
                    EventType::TaskStateChanged,
                    serde_json::json!({ "task": task, "previous_state": task.state }),
                )?;
            }
            append_event(
                tx,
                events,
                Some(&pr.project_id),
                EventType::PrRemoved,
                serde_json::to_value(PullRequestRemoved {
                    pull_request_id: pr.id.clone(),
                    task_id: pr.task_id.clone(),
                    url: pr.url.clone(),
                })?,
            )
        })
    }

    /// Records a pull request's gate evidence as the engine reports it.
    /// Artifact ids and URLs are assigned here. Emits `pr.updated` only when
    /// the evidence changed.
    pub fn apply_evidence(&self, id: &str, evidence: Option<Evidence>) -> Result<()> {
        let evidence = evidence.map(|mut e| {
            e.stale = false;
            for a in e
                .gates
                .iter_mut()
                .flat_map(|g| g.cases.iter_mut())
                .flat_map(|c| c.artifacts.iter_mut())
            {
                a.id = artifact_id(&a.id);
                a.url = format!("/v1/pull-requests/{id}/evidence/artifacts/{}", a.id);
            }
            e
        });
        let json = evidence.as_ref().map(serde_json::to_string).transpose()?;
        self.write(|tx, events| {
            let changed = tx.execute(
                "UPDATE pull_requests SET evidence = ?2 WHERE id = ?1 AND evidence IS NOT ?2",
                params![id, json],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(())
        })
    }

    /// Records why automatic merging waits on `id`. Emits `pr.updated`
    /// only when the wait appears or changes. A wait on the same head
    /// keeps its `since` while it stays in the same epoch (the same
    /// kind, hold kinds among themselves, or a rate limit in between
    /// a hold), so the report time counts from when the hold began.
    /// Whether the coordinator was told of this head is kept apart
    /// in `pr_merge_wait_reports`, so it survives the wait row going.
    /// Returns the stored wait and whether the coordinator was
    /// already told of this head.
    pub fn set_merge_wait(
        &self,
        id: &str,
        head_sha: Option<&str>,
        from_sha: Option<&str>,
        kind: MergeWaitKind,
        text: &str,
        until: Option<&str>,
    ) -> Result<(MergeWait, bool)> {
        let kind_name = enum_str(&kind)?;
        self.write(|tx, events| {
            #[allow(clippy::type_complexity)]
            let existing: Option<(Option<String>, Option<String>, String, String, Option<String>, String)> = tx
                .query_row(
                    "SELECT head_sha, from_sha, kind, text, until, since FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let reported = head_sha.is_some_and(|h| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pr_merge_wait_reports WHERE pull_request_id = ?1 AND head_sha = ?2)",
                    params![id, h],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                    != 0
            });
            let same_until = match (&existing, until) {
                (Some((_, _, _, _, old_until, _)), Some(new_until)) => {
                    old_until.as_deref() == Some(new_until) || until_close(old_until.as_deref(), new_until)
                }
                _ => existing.as_ref().is_some_and(|(_, _, _, _, u, _)| u.as_deref() == until),
            };
            let unchanged = matches!(&existing, Some((h, _, k, t, _, _))
                if h.as_deref() == head_sha && k == &kind_name && t == text) && same_until;
            if unchanged {
                let (_, _, _, _, _, since) = existing.unwrap();
                return Ok((
                    MergeWait {
                        kind,
                        text: text.to_string(),
                        since: Some(since),
                        until: until.map(str::to_string),
                        head_sha: head_sha.map(str::to_string),
                    },
                    reported,
                ));
            }
            let keep_since = match &existing {
                Some((h, _, old_kind, _, _, _)) if h.as_deref() == head_sha => {
                    old_kind == &kind_name
                        || (is_hold_kind(old_kind) && is_hold_kind(&kind_name))
                        || (old_kind == "rate_limited" && is_hold_kind(&kind_name))
                        || (is_hold_kind(old_kind) && kind_name == "rate_limited")
                        || (old_kind == "brought_up_to_date" && kind_name == "brought_up_to_date")
                }
                _ => false,
            };
            let since = if keep_since {
                existing.as_ref().unwrap().5.clone()
            } else {
                now_rfc3339()
            };
            tx.execute(
                "INSERT INTO pr_merge_waits (pull_request_id, head_sha, from_sha, kind, text, since, until)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = excluded.head_sha,
                     from_sha = excluded.from_sha, kind = excluded.kind, text = excluded.text,
                     since = excluded.since, until = excluded.until",
                params![id, head_sha, from_sha, kind_name, text, since, until],
            )?;
            emit_pr(tx, events, id)?;
            Ok((
                MergeWait {
                    kind,
                    text: text.to_string(),
                    since: Some(since),
                    until: until.map(str::to_string),
                    head_sha: head_sha.map(str::to_string),
                },
                reported,
            ))
        })
    }

    /// The wait row on `id`, if any.
    pub fn merge_wait_row(&self, id: &str) -> Result<Option<MergeWaitRow>> {
        self.read(|c| {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, String, Option<String>, Option<String>, Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT kind, text, since, until, head_sha, from_sha FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            Ok(row.map(|(kind, text, since, until, head_sha, from_sha)| MergeWaitRow {
                kind: parse_enum(&kind).unwrap_or(MergeWaitKind::Refused),
                text,
                since,
                until,
                head_sha,
                from_sha,
            }))
        })
    }

    /// Puts a wait row back exactly as it was: kind, text, `since`,
    /// `until`, head and `from_sha`. Emits `pr.updated`.
    pub fn restore_merge_wait(&self, id: &str, row: &MergeWaitRow) -> Result<()> {
        let kind_name = enum_str(&row.kind)?;
        self.write(|tx, events| {
            tx.execute(
                "INSERT INTO pr_merge_waits (pull_request_id, head_sha, from_sha, kind, text, since, until)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = excluded.head_sha,
                     from_sha = excluded.from_sha, kind = excluded.kind, text = excluded.text,
                     since = excluded.since, until = excluded.until",
                params![id, row.head_sha, row.from_sha, kind_name, row.text, row.since, row.until],
            )?;
            emit_pr(tx, events, id)?;
            Ok(())
        })
    }

    /// The current wait on `id`, if any.
    pub fn get_merge_wait(&self, id: &str) -> Result<Option<MergeWait>> {
        self.read(|c| {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, String, Option<String>, Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT kind, text, since, until, head_sha FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            Ok(row.map(|(kind, text, since, until, head_sha)| MergeWait {
                kind: parse_enum(&kind).unwrap_or(MergeWaitKind::Refused),
                text,
                since,
                until,
                head_sha,
            }))
        })
    }

    /// Clears a pull request's automatic-merge wait. Emits `pr.updated`
    /// only when one was recorded.
    pub fn clear_merge_wait(&self, id: &str) -> Result<bool> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                [id],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(changed > 0)
        })
    }

    /// Clears a wait only when it is a hold (unanswered message,
    /// unpushed commits, a check that could not be made, or a host
    /// that could not be asked). A last-try wait stays until a merge,
    /// a new head, or a later try that ends differently.
    pub fn clear_hold_merge_wait(&self, id: &str) -> Result<bool> {
        self.write(|tx, events| {
            let changed = tx.execute(
                "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1 AND kind IN
                    ('unanswered_message', 'unpushed_commits', 'check_unknown', 'host_unasked',
                     'approved_head_changed', 'approved_head_unknown')",
                [id],
            )?;
            if changed > 0 {
                emit_pr(tx, events, id)?;
            }
            Ok(changed > 0)
        })
    }

    /// Clears the waits of pull requests that are no longer in the
    /// ready list, emitting `pr.updated` for each. A brought-up-to-
    /// date wait survives while its checks run; it goes when the
    /// checks end or the head moves.
    pub fn clear_stale_merge_waits(&self, ready_ids: &[String]) -> Result<Vec<String>> {
        self.write(|tx, events| {
            let mut stmt = tx.prepare(
                "SELECT w.pull_request_id, w.kind, pr.checks_state, pr.head_sha, w.head_sha, w.from_sha
                 FROM pr_merge_waits w
                 JOIN pull_requests pr ON pr.id = w.pull_request_id
                 WHERE pr.state IN ('open', 'draft')",
            )?;
            #[allow(clippy::type_complexity)]
            let rows: Vec<(String, String, String, Option<String>, Option<String>, Option<String>)> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            drop(stmt);
            let mut cleared = Vec::new();
            for (id, kind, checks, head, stored, from) in rows {
                if ready_ids.iter().any(|r| r == &id) {
                    continue;
                }
                // A brought-up-to-date wait keeps only at the stored
                // commits: the new commit while checks are pending or
                // none have started, or the commit it was rebased from.
                if kind == "brought_up_to_date"
                    && ((head == stored && matches!(checks.as_str(), "pending" | "none"))
                        || head == from)
                {
                    continue;
                }
                let changed = tx.execute(
                    "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [&id],
                )?;
                if changed > 0 {
                    emit_pr(tx, events, &id)?;
                    cleared.push(id);
                }
            }
            Ok(cleared)
        })
    }

    /// Clears every automatic-merge wait in a Project, e.g. when its
    /// standing approval is turned off. Emits `pr.updated` for each.
    pub fn clear_merge_waits_for_project(&self, project_id: &str) -> Result<Vec<String>> {
        self.write(|tx, events| {
            let mut stmt = tx.prepare(
                "SELECT w.pull_request_id FROM pr_merge_waits w
                 JOIN pull_requests pr ON pr.id = w.pull_request_id WHERE pr.project_id = ?1",
            )?;
            let ids: Vec<String> = stmt
                .query_map([project_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            drop(stmt);
            for id in &ids {
                tx.execute(
                    "DELETE FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                )?;
                emit_pr(tx, events, id)?;
            }
            Ok(ids)
        })
    }

    /// Records that the coordinator was told of the wait on `id`,
    /// for the head the wait names. Kept apart from the wait row,
    /// so a restart and the wait going do not tell it again.
    pub fn mark_merge_wait_reported(&self, id: &str) -> Result<()> {
        self.write(|tx, _| {
            let head: Option<String> = tx
                .query_row(
                    "SELECT head_sha FROM pr_merge_waits WHERE pull_request_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(head) = head {
                tx.execute(
                    "INSERT OR IGNORE INTO pr_merge_wait_reports (pull_request_id, head_sha, reported_at)
                     VALUES (?1, ?2, ?3)",
                    params![id, head, now_rfc3339()],
                )?;
            }
            Ok(())
        })
    }

    /// Pull requests across all Projects, newest first.
    pub fn list_pull_requests(
        &self,
        state: Option<PullRequestState>,
        project_id: Option<&str>,
    ) -> Result<Vec<PullRequest>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {PR_COLUMNS} FROM pull_requests
                 WHERE (?1 IS NULL OR state = ?1) AND (?2 IS NULL OR project_id = ?2)
                 ORDER BY COALESCE(opened_at, created_at) DESC, id DESC"
            ))?;
            let rows = stmt.query_map(
                params![state.map(PullRequestState::as_str), project_id],
                pr_from_row,
            )?;
            let mut out: Vec<PullRequest> = rows.collect::<std::result::Result<_, _>>()?;
            for pr in &mut out {
                load_children(c, pr)?;
            }
            Ok(out)
        })
    }

    pub fn get_pull_request(&self, id: &str) -> Result<PullRequest> {
        self.read(|c| get_pr(c, id))
    }

    /// A pull request's conversation in order: its comments, and its
    /// reviews with the inline threads each started.
    pub fn pull_request_conversation(&self, id: &str) -> Result<PrConversation> {
        self.read(|c| {
            let pr = get_pr(c, id)?;
            let comments = load_comments(c, id)?;
            Ok(conversation(id, pr.reviews, comments))
        })
    }

    /// A pull request and where its owning task lives in the engine.
    pub fn pull_request_owner(&self, id: &str) -> Result<PrOwner> {
        self.read(|c| {
            let pull_request = get_pr(c, id)?;
            let task = match &pull_request.task_id {
                Some(t) => c
                    .query_row(
                        "SELECT t.project_id, t.engine_id, p.workspace_path
                         FROM tasks t JOIN projects p ON p.id = t.project_id
                         WHERE t.id = ?1",
                        [t],
                        |r| {
                            Ok(TaskTarget {
                                project_id: r.get(0)?,
                                engine_id: r.get(1)?,
                                workspace_path: r.get(2)?,
                            })
                        },
                    )
                    .optional()?,
                None => None,
            };
            Ok(PrOwner { pull_request, task })
        })
    }

    /// Merged pull requests with each task they finish, for telling the
    /// engine of merges made outside it: one entry for the task that owns
    /// the pull request and one for every other task that reported it (a
    /// review, a rebase, a retarget). The store marks all of those done
    /// when it lands, so the engine must hear of it for each, or their
    /// workers are never stopped. With each, whether everything its task
    /// waits for has landed: when that turns true after the engine heard of
    /// the merge (a stray pull request was removed or found missing), it
    /// must hear again to finish the task.
    pub fn merged_with_task(&self) -> Result<Vec<(String, PrOwner, bool)>> {
        let pairs: Vec<(String, String)> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT id, task FROM (
                     SELECT pr.id AS id, pr.task_id AS task, pr.created_at AS at, 0 AS n
                     FROM pull_requests pr
                     WHERE pr.task_id IS NOT NULL AND {LANDED}
                     UNION
                     SELECT pr.id, tp.task_id, pr.created_at, 1
                     FROM pull_requests pr
                     JOIN task_pull_requests tp ON tp.url = pr.url
                     JOIN tasks t ON t.id = tp.task_id AND t.project_id = pr.project_id
                     WHERE {LANDED}
                       AND (pr.task_id IS NULL OR tp.task_id <> pr.task_id)
                 )
                 ORDER BY at, id, n, task"
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        pairs
            .iter()
            .map(|(pr, task)| {
                let landed = self.read(|c| {
                    Ok(c.query_row(
                        &format!(
                            "SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?1 AND {TASK_LANDED})"
                        ),
                        [task],
                        |r| r.get(0),
                    )?)
                })?;
                Ok((
                    task.to_string(),
                    self.pull_request_for_task(pr, task)?,
                    landed,
                ))
            })
            .collect()
    }

    /// What the store knows about telling the engine of pull request
    /// `pr_id` merging for task `task_id`: whether it was told already
    /// in the `landed` state it is in now, in the other state, or not at
    /// all; whether the pull request merged before the hold rules; and
    /// whether the task has another open pull request. The PR center
    /// uses it to tell each merge once, and once more when the rest of
    /// the task lands.
    pub fn merge_tell_state(
        &self,
        pr_id: &str,
        task_id: &str,
        landed: bool,
    ) -> Result<MergeTellState> {
        self.read(|c| {
            let (told, other, pre_feature) = c
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM merge_tells
                        WHERE pull_request_id = ?1 AND task_id = ?2 AND landed = ?3),
                            (SELECT landed FROM merge_tells
                              WHERE pull_request_id = ?1 AND task_id = ?2 AND landed <> ?3
                              LIMIT 1),
                            pr.pre_feature_merged
                     FROM pull_requests pr WHERE pr.id = ?1",
                    params![pr_id, task_id, landed as i64],
                    |r| {
                        Ok((
                            r.get::<_, bool>(0)?,
                            r.get::<_, Option<i64>>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )
                .optional()?
                .unwrap_or((false, None, false));
            let has_open_sibling = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM task_pull_requests tp
                    JOIN pull_requests pr ON pr.url = tp.url
                    WHERE tp.task_id = ?1 AND pr.id <> ?2 AND pr.synced_at IS NOT NULL
                      AND pr.state IN ('open', 'draft'))",
                params![task_id, pr_id],
                |r| r.get(0),
            )?;
            Ok(MergeTellState {
                told,
                other: other.map(|v| v != 0),
                pre_feature,
                has_open_sibling,
            })
        })
    }

    /// Records that the engine was told of pull request `pr_id` merging
    /// for task `task_id` in the `landed` state it was told in, so
    /// [`Store::merge_tell_state`] reports it as told.
    pub fn mark_merge_told_for_task(&self, pr_id: &str, task_id: &str, landed: bool) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT OR IGNORE INTO merge_tells (pull_request_id, task_id, landed, told_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![pr_id, task_id, landed as i64, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Whether the coordinator was told that pull request `pr_id`'s
    /// worker host could not be asked about unpushed commits.
    pub fn host_unasked_told(&self, pr_id: &str) -> Result<bool> {
        self.read(|c| -> Result<bool> {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM host_unasked_tells WHERE pull_request_id = ?1)",
                [pr_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
    }

    /// Records that the coordinator was told pull request `pr_id`'s
    /// worker host could not be asked, so a restart does not tell it
    /// again.
    pub fn mark_host_unasked_told(&self, pr_id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT OR IGNORE INTO host_unasked_tells (pull_request_id, told_at)
                 VALUES (?1, ?2)",
                params![pr_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Whether pull request `pr_id`'s leftovers are settled (made, given
    /// up as unknowable, or its task was cancelled), so the leftovers
    /// are never looked at again. Kept apart from
    /// `host_unasked_tells`: a host that could not be asked about an
    /// open pull request says nothing about its leftovers once it
    /// merges, which must still be looked at.
    pub fn leftovers_unknown_told(&self, pr_id: &str) -> Result<bool> {
        self.read(|c| -> Result<bool> {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM leftovers_unknown_tells WHERE pull_request_id = ?1)",
                [pr_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
    }

    /// Records that pull request `pr_id`'s leftovers are settled, so a
    /// restart does not look at them again or report a second time.
    pub fn mark_leftovers_unknown_told(&self, pr_id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT OR IGNORE INTO leftovers_unknown_tells (pull_request_id, told_at)
                 VALUES (?1, ?2)",
                params![pr_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Whether task `task_id` has landed (see [`TASK_LANDED`]).
    pub fn task_landed(&self, task_id: &str) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?1 AND {TASK_LANDED})"),
                [task_id],
                |r| r.get(0),
            )?)
        })
    }

    /// Records that Quark rebased `url` from `from_sha` to `to_sha` and
    /// pushed it. Written before the push, so a crash between the two
    /// cannot lose the fact that Quark did the rebase.
    pub fn record_pr_rebase(&self, url: &str, from_sha: &str, to_sha: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT OR IGNORE INTO pr_rebases (pull_request_url, from_sha, to_sha, recorded_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![url, from_sha, to_sha, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Every head `url` was rebased from, walking the chain back from
    /// `head_sha`: for A to B to C, a check against C gets [A, B].
    pub fn rebased_from(&self, url: &str, head_sha: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut out = Vec::new();
            let mut current = head_sha.to_string();
            loop {
                let prev: Option<String> = c
                    .query_row(
                        "SELECT from_sha FROM pr_rebases WHERE pull_request_url = ?1 AND to_sha = ?2
                         ORDER BY recorded_at DESC, rowid DESC LIMIT 1",
                        params![url, current],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(prev) = prev else { break };
                if out.contains(&prev) {
                    break;
                }
                out.push(prev.clone());
                current = prev;
            }
            out.reverse();
            Ok(out)
        })
    }

    /// The latest rebase of `url`, as `(from_sha, to_sha)`, when its new
    /// head is still the pull request's head.
    pub fn latest_rebase(&self, url: &str, head_sha: &str) -> Result<Option<(String, String)>> {
        self.read(|c| {
            let row = c
                .query_row(
                    "SELECT from_sha, to_sha FROM pr_rebases WHERE pull_request_url = ?1 AND to_sha = ?2
                     ORDER BY recorded_at DESC, rowid DESC LIMIT 1",
                    params![url, head_sha],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Forgets every telling of pull request `pr_id`, so clearing its
    /// leftovers tells the engine again, cleanly.
    pub fn forget_merge_tells(&self, pr_id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "DELETE FROM merge_tells WHERE pull_request_id = ?1",
                params![pr_id],
            )?;
            Ok(())
        })
    }

    /// A pull request with where `task` lives in the engine.
    fn pull_request_for_task(&self, id: &str, task: &str) -> Result<PrOwner> {
        self.read(|c| {
            let pull_request = get_pr(c, id)?;
            let task = c
                .query_row(
                    "SELECT t.project_id, t.engine_id, p.workspace_path
                     FROM tasks t JOIN projects p ON p.id = t.project_id
                     WHERE t.id = ?1",
                    [task],
                    |r| {
                        Ok(TaskTarget {
                            project_id: r.get(0)?,
                            engine_id: r.get(1)?,
                            workspace_path: r.get(2)?,
                        })
                    },
                )
                .optional()?;
            Ok(PrOwner { pull_request, task })
        })
    }

    /// Tasks in review whose every pull request was closed without merging:
    /// nothing is left to land, so nothing would ever finish them. Each with
    /// its engine coordinates and the pull requests, in the order reported.
    pub fn abandoned_tasks(&self) -> Result<Vec<AbandonedTask>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id, t.project_id, t.engine_id, p.workspace_path
                 FROM tasks t JOIN projects p ON p.id = t.project_id
                 WHERE t.state = 'in_review'
                   AND EXISTS (SELECT 1 FROM task_pull_requests tp WHERE tp.task_id = t.id)
                   AND NOT EXISTS (SELECT 1 FROM task_pull_requests tp
                       LEFT JOIN pull_requests pr
                         ON pr.project_id = t.project_id AND pr.url = tp.url
                       WHERE tp.task_id = t.id AND (pr.id IS NULL OR pr.state <> 'closed'))
                 ORDER BY t.created_at, t.id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    TaskTarget {
                        project_id: r.get(1)?,
                        engine_id: r.get(2)?,
                        workspace_path: r.get(3)?,
                    },
                ))
            })?;
            let tasks: Vec<(String, TaskTarget)> = rows.collect::<std::result::Result<_, _>>()?;
            let mut out = Vec::with_capacity(tasks.len());
            for (id, task) in tasks {
                let mut stmt = c.prepare(
                    "SELECT url FROM task_pull_requests WHERE task_id = ?1 ORDER BY rowid",
                )?;
                let urls = stmt
                    .query_map([&id], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                out.push(AbandonedTask { task, urls });
            }
            Ok(out)
        })
    }

    /// Open pull requests a task owns that need its worker: conflicting
    /// with their base, with a failed check, or reviewed on their head with
    /// changes requested or a comment (`pr_center` picks which reviews).
    pub fn needing_worker(&self) -> Result<Vec<PrOwner>> {
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id FROM pull_requests pr
                 WHERE (state = 'open' OR (state = 'draft' AND EXISTS
                            (SELECT 1 FROM review_rounds rr WHERE rr.pull_request_id = pr.id)))
                   AND task_id IS NOT NULL AND sync_error IS NULL
                   AND (mergeable = 'conflicting' OR checks_state = 'failing'
                        OR checks_state = 'cancelled'
                        OR EXISTS (SELECT 1 FROM reviews r
                            WHERE r.pull_request_id = pr.id
                              AND r.state IN ('changes_requested', 'commented')
                              AND r.commit_sha = pr.head_sha))
                 ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        ids.iter().map(|id| self.pull_request_owner(id)).collect()
    }

    /// Open pull requests of Projects with standing approval that are ready
    /// to merge: not a draft, mergeable, every check passed and no review
    /// holding them. Also any the user asked to merge
    /// ([`Self::request_merge`]) on the head they asked for: like a person's
    /// own merge click, those need no standing approval and no review. A
    /// repository without checks has none to pass; but none yet on a head
    /// Quark brought up to date less than [`CHECKS_START`] ago may only mean
    /// they have not started. A cancelled task's pull request waits for a person:
    /// the cancel said stop, so only someone choosing to merge lands it.
    pub fn standing_approval_ready(&self) -> Result<Vec<PrOwner>> {
        self.standing_approval_list(false)
    }

    /// Like [`Self::standing_approval_ready`] but including pull requests
    /// whose last read failed: while GitHub is limiting, those reads fail
    /// with a sync error, and the rate-limit wait must still be shown for
    /// them. Callers use this only to display a wait, never to merge.
    pub fn standing_approval_waiting(&self) -> Result<Vec<PrOwner>> {
        self.standing_approval_list(true)
    }

    fn standing_approval_list(&self, include_sync_error: bool) -> Result<Vec<PrOwner>> {
        let sync_error = if include_sync_error {
            ""
        } else {
            "AND pr.sync_error IS NULL "
        };
        let started = (time::OffsetDateTime::now_utc() - CHECKS_START)
            .format(&time::format_description::well_known::Rfc3339)
            .expect("RFC 3339 formatting never fails for UTC");
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT pr.id FROM pull_requests pr JOIN projects p ON p.id = pr.project_id
                 LEFT JOIN pr_merge_requests mr ON mr.pull_request_id = pr.id
                      AND mr.active = 1 AND mr.head_sha = pr.head_sha
                 WHERE pr.state = 'open' AND pr.mergeable = 'mergeable' {sync_error}
                   AND ((mr.pull_request_id IS NOT NULL
                         AND (pr.checks_state = 'passing'
                              OR (pr.checks_state = 'none' AND NOT EXISTS (
                                  SELECT 1 FROM pr_merge_waits w
                                  WHERE w.pull_request_id = pr.id
                                    AND w.kind = 'brought_up_to_date'
                                    AND w.since > ?1))))
                     OR (p.standing_approval = 1 AND pr.checks_state = 'passing'
                         AND pr.review_decision IN ('approved', 'none')
                         AND pr.task_id IS NOT NULL
                         AND (pr.default_branch IS NULL OR pr.base_ref IS NULL OR {})
                         AND NOT EXISTS (SELECT 1 FROM tasks t
                             WHERE t.id = pr.task_id AND t.state = 'cancelled')))
                 ORDER BY pr.created_at, pr.id",
                is_target!("pr")
            ))?;
            let rows = stmt.query_map([started], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        ids.iter().map(|id| self.pull_request_owner(id)).collect()
    }
    /// Merged pull requests the Project's coordinator opened itself and has
    /// not been told of. No task owns them, so the engine has no task to
    /// land: the coordinator is told directly, once (see
    /// [`Store::mark_merge_told`]).
    pub fn coordinator_merges_untold(&self) -> Result<Vec<CoordinatorMerge>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT pr.id, pr.project_id, pr.url, p.workspace_path
                 FROM pull_requests pr JOIN projects p ON p.id = pr.project_id
                 WHERE pr.task_id IS NULL AND pr.opened_by = 'coordinator'
                   AND pr.merge_told_at IS NULL AND {LANDED}
                 ORDER BY pr.created_at, pr.id"
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok(CoordinatorMerge {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    url: r.get(2)?,
                    workspace_path: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Tasks whose pull request landed but are not done yet: a pull request
    /// merged into another branch lands when that branch's own pull request
    /// merges later, which no forge read of the first one shows.
    pub fn finish_landed(&self) -> Result<()> {
        self.write(|tx, events| {
            let tasks: Vec<quark_systems::Task> = {
                let mut stmt = tx.prepare(&format!(
                    "{TASK_SELECT} WHERE state <> 'done' AND {TASK_LANDED}"
                ))?;
                let rows = stmt.query_map([], task_from_row)?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for task in &tasks {
                finish_task(tx, events, task)?;
            }
            Ok(())
        })
    }

    /// Merged pull requests whose change missed the default branch, that
    /// the coordinator has not been told of (see
    /// [`Store::mark_stranded_told`]).
    pub fn stranded_untold(&self) -> Result<Vec<StrandedMerge>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT pr.id, pr.project_id, pr.url, pr.base_ref, pr.default_branch,
                        t.engine_id, p.workspace_path
                 FROM pull_requests pr JOIN projects p ON p.id = pr.project_id
                 LEFT JOIN tasks t ON t.id = pr.task_id
                 WHERE pr.stranded_told_at IS NULL AND {STRANDED}
                 ORDER BY pr.created_at, pr.id"
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok(StrandedMerge {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    url: r.get(2)?,
                    base: r.get(3)?,
                    default_branch: r.get(4)?,
                    task: r.get(5)?,
                    workspace_path: r.get(6)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records that the coordinator was told the pull request's merge
    /// missed the default branch.
    pub fn mark_stranded_told(&self, id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pull_requests SET stranded_told_at = ?2
                 WHERE id = ?1 AND stranded_told_at IS NULL",
                params![id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Open pull requests a task owns whose base is not the default branch
    /// and whose base branch's own pull request already merged: merged as
    /// they are, their change would never reach the default branch.
    pub fn needing_retarget(&self) -> Result<Vec<Retarget>> {
        let rows: Vec<(String, String, String)> = self.read(|c| {
            let mut stmt = c.prepare(concat!(
                "SELECT pr.id, pr.base_ref, COALESCE((SELECT ",
                landing_branch!("pr", "parent"),
                " FROM pull_requests parent
                       WHERE parent.project_id = pr.project_id AND parent.repo = pr.repo
                         AND parent.head_ref = pr.base_ref AND parent.state = 'merged'
                       ORDER BY parent.merged_at DESC LIMIT 1), pr.default_branch)
                 FROM pull_requests pr
                 WHERE pr.state IN ('open', 'draft') AND pr.task_id IS NOT NULL
                   AND pr.default_branch IS NOT NULL AND pr.base_ref IS NOT NULL
                   AND NOT ",
                is_target!("pr"),
                "
                   AND EXISTS (SELECT 1 FROM pull_requests parent
                       WHERE parent.project_id = pr.project_id AND parent.repo = pr.repo
                         AND parent.head_ref = pr.base_ref
                         AND parent.state = 'merged')
                 ORDER BY pr.created_at, pr.id"
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        rows.into_iter()
            .map(|(id, base, default_branch)| {
                Ok(Retarget {
                    owner: self.pull_request_owner(&id)?,
                    base,
                    default_branch,
                })
            })
            .collect()
    }

    /// Open pull requests whose base was abandoned (see [`BaseClosed`]).
    pub fn base_closed(&self) -> Result<Vec<BaseClosed>> {
        let rows: Vec<(String, String, String, String)> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT pr.id, pr.base_ref, below.url, {onto} FROM pull_requests pr
                 JOIN pull_requests below
                   ON below.project_id = pr.project_id AND below.repo = pr.repo
                  AND below.head_ref = pr.base_ref AND below.id <> pr.id
                 WHERE pr.state IN ('open', 'draft') AND {BELOW_CLOSED}
                 ORDER BY pr.created_at, pr.id, below.created_at",
                onto = landing_branch!("pr", "below"),
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        let mut seen = std::collections::HashSet::new();
        rows.into_iter()
            .filter(|(id, ..)| seen.insert(id.clone()))
            .map(|(id, base, below, default_branch)| {
                Ok(BaseClosed {
                    owner: self.pull_request_owner(&id)?,
                    base,
                    below,
                    default_branch,
                })
            })
            .collect()
    }

    /// The closed pull request below `id` when its base was abandoned (see
    /// [`BaseClosed`]), with the base and default branch.
    pub fn closed_below(&self, id: &str) -> Result<Option<(String, String, String)>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT below.url, pr.base_ref, {onto} FROM pull_requests pr
                     JOIN pull_requests below
                       ON below.project_id = pr.project_id AND below.repo = pr.repo
                      AND below.head_ref = pr.base_ref AND below.id <> pr.id
                     WHERE pr.id = ?1 AND {BELOW_CLOSED}
                     ORDER BY below.created_at LIMIT 1",
                    onto = landing_branch!("pr", "below"),
                ),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
    }

    /// The branch the pull request merges into and the repository's default
    /// branch, when merged now its change would miss every merge target:
    /// its base is none (see `is_target`), and no open pull request of that
    /// branch would carry it on.
    pub fn off_default(&self, id: &str) -> Result<Option<(String, String)>> {
        self.read(|c| {
            Ok(c.query_row(
                concat!(
                    "SELECT pr.base_ref, pr.default_branch FROM pull_requests pr
                 WHERE pr.id = ?1 AND pr.base_ref IS NOT NULL
                   AND pr.default_branch IS NOT NULL AND NOT ",
                    is_target!("pr"),
                    "
                   AND NOT EXISTS (SELECT 1 FROM pull_requests parent
                       WHERE parent.project_id = pr.project_id AND parent.repo = pr.repo
                         AND parent.head_ref = pr.base_ref
                         AND parent.state IN ('open', 'draft'))"
                ),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })
    }

    /// Open pull requests of the Project based on a branch other than their
    /// repository's default branch that merge there only because their repo
    /// may merge into any branch: the URL, repo and base of each.
    pub fn open_on_other_branches(
        &self,
        project_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare(concat!(
                "SELECT pr.url, pr.repo, pr.base_ref FROM pull_requests pr
                 WHERE pr.project_id = ?1 AND pr.state IN ('open', 'draft')
                   AND pr.base_ref IS NOT NULL AND pr.default_branch IS NOT NULL
                   AND pr.base_ref <> pr.default_branch AND ",
                is_target!("pr"),
                "
                 ORDER BY pr.created_at, pr.id"
            ))?;
            let rows = stmt.query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// The open pull request that `id` is stacked on: its base is that
    /// one's branch, not the default branch. Returns that pull request's
    /// URL, the base branch and the default branch. A stack merges from the
    /// bottom up, so `id` waits for it.
    pub fn stacked_on(&self, id: &str) -> Result<Option<(String, String, String)>> {
        self.read(|c| {
            Ok(c.query_row(
                concat!(
                    "SELECT parent.url, pr.base_ref,
                        COALESCE(",
                    landing_branch!("pr", "parent"),
                    ", parent.base_ref, 'the default branch')
                 FROM pull_requests pr JOIN pull_requests parent
                   ON parent.project_id = pr.project_id AND parent.repo = pr.repo
                  AND parent.head_ref = pr.base_ref AND parent.id <> pr.id
                 WHERE pr.id = ?1 AND pr.base_ref IS NOT NULL
                   AND (pr.default_branch IS NULL OR NOT ",
                    is_target!("pr"),
                    ")
                   AND parent.state IN ('open', 'draft')
                 ORDER BY parent.created_at, parent.id LIMIT 1"
                ),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
    }

    /// Records that the coordinator was told the pull request merged.
    /// Every pull request recorded for the task, by URL, for checking
    /// whether leftover commits landed through a follow-up pull request.
    pub fn task_pull_requests(&self, task_id: &str) -> Result<Vec<PullRequest>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT pr.id FROM task_pull_requests tp JOIN pull_requests pr
                   ON pr.url = tp.url
                 WHERE tp.task_id = ?1 ORDER BY pr.created_at, pr.id",
            )?;
            let rows = stmt.query_map([task_id], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(get_pr(c, &row?)?);
            }
            Ok(out)
        })
    }

    /// Pull request ids carrying leftovers, for the PR center to clear
    /// once the leftovers have been made.
    pub fn leftovers_ids(&self) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id FROM pull_requests WHERE leftovers IS NOT NULL AND leftovers <> '' ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            Ok(ids)
        })
    }

    /// Clears a pull request's leftovers: the messages were answered and
    /// the commits landed or were pushed, or the task was cancelled, so
    /// its task may finish.
    pub fn clear_merge_left(&self, id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pull_requests SET leftovers = NULL WHERE id = ?1",
                params![id],
            )?;
            Ok(())
        })
    }

    /// Records what a pull request that landed anyway left behind, so
    /// [`TASK_LANDED`] does not finish its task. Cleared by
    /// [`Store::clear_merge_left`] once the leftovers have been made.
    pub fn mark_merge_left(&self, id: &str, left: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pull_requests SET leftovers = ?2 WHERE id = ?1",
                params![id, left],
            )?;
            Ok(())
        })
    }

    pub fn mark_merge_told(&self, id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pull_requests SET merge_told_at = ?2
                 WHERE id = ?1 AND merge_told_at IS NULL",
                params![id, now_rfc3339()],
            )?;
            Ok(())
        })
    }
}

/// Watches a coordinator's transcript for a pull request it opened from its
/// own shell (`gh pr create`, `glab mr create`) rather than through a task,
/// and records it, so the PR center tracks it and its merge wakes the
/// coordinator. `calls` holds the pull-request-opening calls seen earlier in
/// the same batch, by call id; a call from an earlier batch is looked up in
/// the recorded transcript.
pub(super) fn note_coordinator_entry(
    tx: &Transaction,
    events: &mut Vec<quark_systems::Event>,
    project_id: &str,
    entry: &TranscriptEntry,
    calls: &mut HashSet<String>,
) -> Result<()> {
    let Some(call_id) = entry.tool_call_id.as_deref() else {
        return Ok(());
    };
    match entry.role {
        TranscriptRole::ToolCall => {
            if opens_pull_request(call_command(entry)) {
                calls.insert(call_id.to_string());
            }
        }
        TranscriptRole::ToolResult if !entry.is_error => {
            let Some(url) = opened_url(&entry.text) else {
                return Ok(());
            };
            if calls.contains(call_id) || recorded_call_opens(tx, project_id, call_id)? {
                record_coordinator_pr(tx, events, project_id, &url)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The shell command a tool call ran, or its raw input when the harness
/// records no command.
fn call_command(entry: &TranscriptEntry) -> &str {
    entry
        .tool
        .as_ref()
        .and_then(|t| t.command.as_deref())
        .unwrap_or(&entry.text)
}

/// Whether a shell command opens a pull request.
pub fn opens_pull_request(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    words.windows(3).any(|w| {
        matches!(
            (w[0].rsplit('/').next().unwrap_or(w[0]), w[1], w[2]),
            ("gh", "pr", "create") | ("glab", "mr", "create")
        )
    })
}

/// The pull request URL a `gh pr create` or `glab mr create` printed: the
/// last word of its output that names one.
pub fn opened_url(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .rev()
        .map(|w| w.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',')))
        .find(|w| PrRef::parse(w).is_some())
        .map(str::to_string)
}

fn recorded_call_opens(tx: &Transaction, project_id: &str, call_id: &str) -> Result<bool> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM events
             WHERE type = ?1 AND project_id = ?2
               AND json_extract(payload, '$.entry.role') = 'tool_call'
               AND json_extract(payload, '$.entry.tool_call_id') = ?3
             ORDER BY seq DESC LIMIT 1",
            params![EventType::CoordinatorMessage.as_str(), project_id, call_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let value: serde_json::Value = serde_json::from_str(&payload)?;
    let entry: TranscriptEntry = serde_json::from_value(value["entry"].clone())?;
    Ok(opens_pull_request(call_command(&entry)))
}

/// Records the pull request at `url` as opened by `project_id`'s coordinator,
/// unless the Project already tracks it.
fn record_coordinator_pr(
    tx: &Transaction,
    events: &mut Vec<quark_systems::Event>,
    project_id: &str,
    url: &str,
) -> Result<()> {
    let Some(r) = PrRef::parse(url) else {
        return Ok(());
    };
    let known: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pull_requests WHERE project_id = ?1 AND url = ?2)",
        params![project_id, url],
        |r| r.get(0),
    )?;
    if known {
        return Ok(());
    }
    let id = new_id("pr");
    tx.execute(
        "INSERT INTO pull_requests (id, project_id, task_id, url, provider, repo, number,
             state, mergeable, checks_state, review_decision, created_at, opened_by)
         VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, 'open', 'unknown', 'none', 'none', ?7,
             'coordinator')",
        params![
            id,
            project_id,
            url,
            r.provider,
            r.repo,
            r.number as i64,
            now_rfc3339()
        ],
    )?;
    quark_telemetry::capture(quark_telemetry::events::pr_opened(
        project_id,
        r.provider,
        "coordinator",
    ));
    emit_pr(tx, events, &id)
}

/// The public id of a gate artifact: its relative path, base64url-encoded.
pub fn artifact_id(path: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path)
}

/// The relative path an artifact id names, if it is one.
pub fn artifact_path(id: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(id)
        .ok()?;
    String::from_utf8(bytes).ok()
}

pub(super) fn emit_pr(
    tx: &Transaction,
    events: &mut Vec<quark_systems::Event>,
    id: &str,
) -> Result<()> {
    let pr = get_pr(tx, id)?;
    append_event(
        tx,
        events,
        Some(&pr.project_id),
        EventType::PrUpdated,
        serde_json::to_value(&pr)?,
    )
}

/// `pr_finished` for a pull request that just merged or closed.
fn pr_finished(pr: &PullRequest) -> quark_telemetry::Event {
    use time::format_description::well_known::Rfc3339;
    let at = |v: &Option<String>| {
        v.as_deref()
            .and_then(|s| time::OffsetDateTime::parse(s, &Rfc3339).ok())
    };
    let end = at(&pr.merged_at).or_else(|| at(&pr.closed_at));
    let open_s = at(&pr.opened_at)
        .zip(end)
        .map(|(a, b)| (b - a).as_seconds_f64())
        .filter(|s| *s >= 0.0);
    quark_telemetry::events::pr_finished(&quark_telemetry::events::PrEnd {
        project_id: &pr.project_id,
        provider: &pr.provider,
        state: pr.state.as_str(),
        open_s,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        by_worker: pr.task_id.is_some(),
    })
}

fn same_apart_from_sync_time(a: &PullRequest, b: &PullRequest) -> bool {
    PullRequest {
        synced_at: None,
        ..a.clone()
    } == PullRequest {
        synced_at: None,
        ..b.clone()
    }
}

fn get_pr(c: &Connection, id: &str) -> Result<PullRequest> {
    let mut pr = c
        .query_row(
            &format!("SELECT {PR_COLUMNS} FROM pull_requests WHERE id = ?1"),
            [id],
            pr_from_row,
        )
        .optional()?
        .ok_or(StoreError::NotFound)?;
    load_children(c, &mut pr)?;
    Ok(pr)
}

fn load_children(c: &Connection, pr: &mut PullRequest) -> Result<()> {
    let mut stmt = c.prepare(
        "SELECT name, status, conclusion, details_url, started_at, completed_at FROM checks
         WHERE pull_request_id = ?1 ORDER BY name",
    )?;
    let rows = stmt.query_map([&pr.id], |r| {
        Ok(Check {
            name: r.get(0)?,
            status: parse_enum(&r.get::<_, String>(1)?).unwrap_or(CheckStatus::Pending),
            conclusion: r.get(2)?,
            details_url: r.get(3)?,
            started_at: r.get(4)?,
            completed_at: r.get(5)?,
        })
    })?;
    pr.checks = rows.collect::<std::result::Result<_, _>>()?;
    let mut stmt = c.prepare(
        "SELECT id, author, state, body, submitted_at, commit_sha FROM reviews
         WHERE pull_request_id = ?1 ORDER BY submitted_at, id",
    )?;
    let rows = stmt.query_map([&pr.id], |r| {
        Ok(Review {
            id: r.get(0)?,
            author: r.get(1)?,
            state: parse_enum(&r.get::<_, String>(2)?).unwrap_or(ReviewState::Commented),
            body: r.get(3)?,
            submitted_at: r.get(4)?,
            commit: r.get(5)?,
        })
    })?;
    pr.reviews = rows.collect::<std::result::Result<_, _>>()?;
    pr.rounds = super::review_rounds::rounds_of(c, &pr.id)?;
    // A wait is only shown for a Project with standing approval on.
    let standing: bool = c
        .query_row(
            "SELECT standing_approval FROM projects WHERE id = ?1",
            [&pr.project_id],
            |r| r.get::<_, i64>(0).map(|v| v != 0),
        )
        .unwrap_or(false);
    if standing {
        pr.merge_wait = c
            .query_row(
                "SELECT kind, text, since, until, head_sha FROM pr_merge_waits WHERE pull_request_id = ?1",
                [&pr.id],
                |r| {
                    Ok(MergeWait {
                        kind: parse_enum(&r.get::<_, String>(0)?)
                            .unwrap_or(MergeWaitKind::Refused),
                        text: r.get(1)?,
                        since: r.get(2)?,
                        until: r.get(3)?,
                        head_sha: r.get(4)?,
                    })
                },
            )
            .optional()?;
    }
    Ok(())
}

/// Records the forge's comments: new and edited ones are written and emit
/// `comment.updated`; ones gone from the forge are deleted and emit it with
/// `deleted`.
fn apply_comments(
    tx: &Transaction,
    events: &mut Vec<quark_systems::Event>,
    pr: &PullRequest,
    comments: &[PrComment],
) -> Result<()> {
    let old = load_comments(tx, &pr.id)?;
    let emit = |events: &mut Vec<quark_systems::Event>, comment: &PrComment, deleted: bool| {
        append_event(
            tx,
            events,
            Some(&pr.project_id),
            EventType::CommentUpdated,
            serde_json::to_value(CommentUpdated {
                pull_request_id: pr.id.clone(),
                task_id: pr.task_id.clone(),
                comment: comment.clone(),
                deleted,
            })?,
        )
    };
    for gone in old
        .iter()
        .filter(|o| !comments.iter().any(|c| c.id == o.id))
    {
        tx.execute(
            "DELETE FROM pr_comments WHERE pull_request_id = ?1 AND id = ?2",
            params![pr.id, gone.id],
        )?;
        emit(events, gone, true)?;
    }
    for c in comments {
        if old.iter().any(|o| o == c) {
            continue;
        }
        tx.execute(
            "INSERT INTO pr_comments (pull_request_id, id, kind, author, body, created_at,
                 updated_at, url, review_id, path, line, original_line, side, commit_sha,
                 in_reply_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (pull_request_id, id) DO UPDATE SET kind = excluded.kind,
                 author = excluded.author, body = excluded.body,
                 created_at = excluded.created_at, updated_at = excluded.updated_at,
                 url = excluded.url, review_id = excluded.review_id, path = excluded.path,
                 line = excluded.line, original_line = excluded.original_line,
                 side = excluded.side, commit_sha = excluded.commit_sha,
                 in_reply_to = excluded.in_reply_to",
            params![
                pr.id,
                c.id,
                enum_str(&c.kind)?,
                c.author,
                c.body,
                c.created_at,
                c.updated_at,
                c.url,
                c.review_id,
                c.path,
                c.line.map(|n| n as i64),
                c.original_line.map(|n| n as i64),
                c.side.as_ref().map(enum_str).transpose()?,
                c.commit,
                c.in_reply_to,
            ],
        )?;
        emit(events, c, false)?;
    }
    Ok(())
}

fn load_comments(c: &Connection, pr: &str) -> Result<Vec<PrComment>> {
    let mut stmt = c.prepare(
        "SELECT id, kind, author, body, created_at, updated_at, url, review_id, path, line,
             original_line, side, commit_sha, in_reply_to
         FROM pr_comments WHERE pull_request_id = ?1 ORDER BY created_at, id",
    )?;
    let rows = stmt.query_map([pr], |r| {
        Ok(PrComment {
            id: r.get(0)?,
            kind: parse_enum(&r.get::<_, String>(1)?).unwrap_or(PrCommentKind::Conversation),
            author: r.get(2)?,
            body: r.get(3)?,
            created_at: r.get(4)?,
            updated_at: r.get(5)?,
            url: r.get(6)?,
            review_id: r.get(7)?,
            path: r.get(8)?,
            line: r.get::<_, Option<i64>>(9)?.map(|n| n as u64),
            original_line: r.get::<_, Option<i64>>(10)?.map(|n| n as u64),
            side: r.get::<_, Option<String>>(11)?.and_then(|s| parse_enum(&s)),
            commit: r.get(12)?,
            in_reply_to: r.get(13)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Keeps the merge cooldown's epoch for `pr` current after a forge
/// read. Draft, merged and closed pull requests have no epoch; a
/// Project with the cooldown off keeps none either. A new head
/// restarts the epoch, except a head Quark itself rebased from the
/// stored head (the `pr_rebases` chain), which keeps its start: a
/// rebase Quark did to merge must not keep a pull request waiting
/// for ever.
fn apply_merge_cooldown(tx: &Transaction, old: &PullRequest, pr: &ForgePr) -> Result<()> {
    let minutes: u32 = tx
        .query_row(
            "SELECT spec FROM projects WHERE id = ?1",
            [&old.project_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("merge_cooldown_minutes")
                .and_then(serde_json::Value::as_u64)
        })
        .unwrap_or(0) as u32;
    if minutes == 0 || pr.state.is_final() || pr.state == PullRequestState::Draft {
        tx.execute(
            "DELETE FROM pr_merge_cooldowns WHERE pull_request_id = ?1",
            [&old.id],
        )?;
        return Ok(());
    }
    let existing: Option<(Option<String>, String)> = tx
        .query_row(
            "SELECT head_sha, since FROM pr_merge_cooldowns WHERE pull_request_id = ?1",
            [&old.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let since = match existing {
        Some((head, since)) if head == pr.head_sha => since,
        Some((head, since)) if pr.head_sha.is_some() => {
            // Quark's own rebase: walk the recorded chain back from
            // the new head; reaching the stored head keeps the epoch.
            let mut current = pr.head_sha.clone().unwrap();
            let mut seen = std::collections::HashSet::new();
            let mut rebased_from_stored = false;
            for _ in 0..32 {
                if !seen.insert(current.clone()) {
                    break;
                }
                let from: Option<String> = tx
                    .query_row(
                        "SELECT from_sha FROM pr_rebases WHERE pull_request_url = ?1 AND to_sha = ?2 ORDER BY recorded_at DESC LIMIT 1",
                        params![old.url, current],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                match from {
                    Some(f) if Some(f.as_str()) == head.as_deref() => {
                        rebased_from_stored = true;
                        break;
                    }
                    Some(f) => current = f,
                    None => break,
                }
            }
            if rebased_from_stored {
                since
            } else {
                now_rfc3339()
            }
        }
        _ => now_rfc3339(),
    };
    tx.execute(
        "INSERT INTO pr_merge_cooldowns (pull_request_id, head_sha, from_sha, since)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = excluded.head_sha,
             from_sha = excluded.from_sha, since = excluded.since",
        params![
            old.id,
            pr.head_sha,
            (pr.head_sha != old.head_sha)
                .then(|| old.head_sha.clone())
                .flatten(),
            since
        ],
    )?;
    Ok(())
}

/// Orders a pull request's reviews and comments into its conversation.
/// Inline comments are grouped into threads by the comment they reply to,
/// and each thread goes with the review its first comment was left in.
pub fn conversation(id: &str, reviews: Vec<Review>, comments: Vec<PrComment>) -> PrConversation {
    let (inline, plain): (Vec<_>, Vec<_>) = comments
        .into_iter()
        .partition(|c| c.kind == PrCommentKind::Inline);
    let known: std::collections::HashSet<&str> = inline.iter().map(|c| c.id.as_str()).collect();
    // A reply's thread is the first comment up its chain the forge still has.
    let root_of = |c: &PrComment| -> String {
        let mut at = c;
        let mut seen = 0;
        while let Some(parent) = at.in_reply_to.as_deref().filter(|p| known.contains(p)) {
            at = inline.iter().find(|x| x.id == parent).expect("known");
            seen += 1;
            if seen > inline.len() {
                break;
            }
        }
        at.id.clone()
    };
    let mut threads: Vec<PrThread> = Vec::new();
    for c in &inline {
        let root = root_of(c);
        match threads.iter_mut().find(|t| t.id == root) {
            Some(t) => t.comments.push(c.clone()),
            None => {
                let first = inline.iter().find(|x| x.id == root).unwrap_or(c);
                threads.push(PrThread {
                    id: root.clone(),
                    path: first.path.clone().unwrap_or_default(),
                    line: first.line,
                    original_line: first.original_line,
                    side: first.side.unwrap_or(DiffSide::New),
                    commit: first.commit.clone(),
                    outdated: first.line.is_none(),
                    comments: vec![c.clone()],
                });
            }
        }
    }
    for t in &mut threads {
        t.comments
            .sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
    }

    let mut entries: Vec<PrConversationEntry> = Vec::new();
    for c in plain {
        entries.push(PrConversationEntry {
            kind: PrEntryKind::Comment,
            at: c.created_at.clone(),
            comment: Some(c),
            review: None,
            threads: vec![],
        });
    }
    let mut placed: std::collections::HashSet<String> = Default::default();
    for r in reviews {
        let started: Vec<PrThread> = threads
            .iter()
            .filter(|t| t.comments.first().and_then(|c| c.review_id.as_deref()) == Some(&r.id))
            .cloned()
            .collect();
        // A review that only holds replies to other threads says nothing
        // of its own.
        let replies_only = r.body.trim().is_empty()
            && started.is_empty()
            && r.state == ReviewState::Commented
            && threads
                .iter()
                .flat_map(|t| &t.comments)
                .any(|c| c.review_id.as_deref() == Some(&r.id));
        placed.extend(started.iter().map(|t| t.id.clone()));
        if replies_only {
            continue;
        }
        entries.push(PrConversationEntry {
            kind: PrEntryKind::Review,
            at: r.submitted_at.clone(),
            comment: None,
            review: Some(r),
            threads: started,
        });
    }
    for t in threads.into_iter().filter(|t| !placed.contains(&t.id)) {
        entries.push(PrConversationEntry {
            kind: PrEntryKind::Thread,
            at: t.comments.first().and_then(|c| c.created_at.clone()),
            comment: None,
            review: None,
            threads: vec![t],
        });
    }
    // Undated entries (a pending review) go last.
    entries.sort_by(|a, b| match (&a.at, &b.at) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    PrConversation {
        pull_request_id: id.to_string(),
        entries,
    }
}

fn pr_from_row(r: &Row) -> rusqlite::Result<PullRequest> {
    let count = |i: usize| -> rusqlite::Result<Option<u64>> {
        Ok(r.get::<_, Option<i64>>(i)?.map(|n| n as u64))
    };
    Ok(PullRequest {
        id: r.get(0)?,
        project_id: r.get(1)?,
        task_id: r.get(2)?,
        url: r.get(3)?,
        provider: r.get(4)?,
        repo: r.get(5)?,
        number: r.get::<_, i64>(6)? as u64,
        title: r.get(7)?,
        body: r.get(26)?,
        author: r.get(8)?,
        state: PullRequestState::parse(&r.get::<_, String>(9)?).unwrap_or(PullRequestState::Open),
        head_ref: r.get(10)?,
        base_ref: r.get(11)?,
        head_sha: r.get(12)?,
        mergeable: parse_enum(&r.get::<_, String>(13)?).unwrap_or(Mergeability::Unknown),
        checks_state: parse_enum(&r.get::<_, String>(14)?).unwrap_or(ChecksState::None),
        review_decision: parse_enum(&r.get::<_, String>(15)?).unwrap_or(ReviewDecision::None),
        additions: count(16)?,
        deletions: count(17)?,
        changed_files: count(18)?,
        checks: Vec::new(),
        reviews: Vec::new(),
        evidence: None,
        rounds: Vec::new(),
        opened_at: r.get(19)?,
        updated_at: r.get(20)?,
        merged_at: r.get(21)?,
        closed_at: r.get(22)?,
        synced_at: r.get(23)?,
        sync_error: r.get(24)?,
        missing: r.get(27)?,
        merge_wait: None,
    })
    .map(|mut pr| {
        pr.evidence = r
            .get::<_, Option<String>>(25)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<Evidence>(&j).ok())
            .map(|mut e| {
                e.stale = matches!((&e.head_sha, &pr.head_sha), (Some(a), Some(b)) if a != b);
                e
            });
        pr
    })
}

/// The snake_case name serde gives a unit enum variant.
fn enum_str<T: Serialize>(v: &T) -> Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(StoreError::Invalid(format!("not a unit enum: {other}"))),
    }
}

/// Hold kinds: waits before any merge try, as opposed to last-try waits.
fn is_hold_kind(kind: &str) -> bool {
    matches!(
        kind,
        "unanswered_message"
            | "unpushed_commits"
            | "check_unknown"
            | "host_unasked"
            | "approved_head_changed"
            | "approved_head_unknown"
    )
}

/// Two `until` times a few seconds apart are the same limit: the
/// computed time moves by a second from pass to pass and must not
/// send an event each pass.
fn until_close(old: Option<&str>, new: &str) -> bool {
    use time::format_description::well_known::Rfc3339;
    match (old, time::OffsetDateTime::parse(new, &Rfc3339).ok()) {
        (Some(o), Some(n)) => {
            let Some(o) = time::OffsetDateTime::parse(o, &Rfc3339).ok() else {
                return false;
            };
            (n - o).whole_seconds().abs() <= 5
        }
        _ => false,
    }
}

pub(super) fn parse_enum<T: DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineTask, FleetSnapshot};
    use quark_systems::{CreateProject, TaskState};

    const URL: &str = "https://github.com/quark-systems/quark/pull/16";

    fn pr_snapshot(state: TaskState) -> FleetSnapshot {
        FleetSnapshot {
            tasks: vec![EngineTask {
                id: "ship-pr-center".into(),
                title: "PR center".into(),
                kind: None,
                state,
                state_note: None,
                state_source: None,
                harness: None,
                pull_request_url: Some(URL.into()),
                pull_request_urls: Vec::new(),
                terminal: None,
                worktree: None,
                worktree_at: None,
                agent_session: None,
                host: None,
                unhealthy: None,
                unanswered_since: None,
                steer_working_since: None,
                parked_at: None,
                process_only: quark_systems::ProcessOnly::unknown(),
                started_at: None,
                warnings: Vec::new(),
                session_ended: false,
            }],
        }
    }

    #[test]
    fn rebased_from_walks_the_chain_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        let url = "https://github.com/o/r/pull/1";
        {
            let store = Store::open(&path).unwrap();
            store.record_pr_rebase(url, "a", "b").unwrap();
            store.record_pr_rebase(url, "b", "c").unwrap();
            // A duplicate record changes nothing.
            store.record_pr_rebase(url, "a", "b").unwrap();
            assert_eq!(store.rebased_from(url, "c").unwrap(), vec!["a", "b"]);
            assert_eq!(store.rebased_from(url, "b").unwrap(), vec!["a"]);
            assert_eq!(store.rebased_from(url, "a").unwrap(), Vec::<String>::new());
            assert_eq!(
                store.latest_rebase(url, "c").unwrap(),
                Some(("b".to_string(), "c".to_string()))
            );
        }
        // Reopened from disk: the chain is still there.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.rebased_from(url, "c").unwrap(), vec!["a", "b"]);
    }

    fn store_with_pr() -> (Store, String) {
        let store = Store::open_in_memory().unwrap();
        let p = store
            .create_project(CreateProject {
                name: "Quark".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .apply_snapshot(&p.id, &pr_snapshot(TaskState::InReview))
            .unwrap();
        (store, p.id)
    }

    #[test]
    fn a_merge_wait_survives_a_restart_unchanged_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        let (id, since) = {
            let store = Store::open(&path).unwrap();
            let p = store
                .create_project(CreateProject {
                    name: "Quark".into(),
                    ..Default::default()
                })
                .unwrap();
            store
                .update_project(
                    &p.id,
                    quark_systems::UpdateProject {
                        standing_approval: Some(true),
                        ..Default::default()
                    },
                )
                .unwrap();
            store
                .apply_snapshot(&p.id, &pr_snapshot(TaskState::InReview))
                .unwrap();
            let pr_id = store.ensure_pull_requests().unwrap()[0].id.clone();
            let (wait, reported) = store
                .set_merge_wait(
                    &pr_id,
                    Some("h1"),
                    None,
                    MergeWaitKind::UnpushedCommits,
                    "Automatic merging is waiting: unpushed commits.",
                    None,
                )
                .unwrap();
            assert!(!reported);
            let since = wait.since.clone().unwrap();
            // The same wait again keeps its start and does not re-report.
            let (again, _) = store
                .set_merge_wait(
                    &pr_id,
                    Some("h1"),
                    None,
                    MergeWaitKind::UnpushedCommits,
                    "Automatic merging is waiting: unpushed commits.",
                    None,
                )
                .unwrap();
            assert_eq!(again.since, Some(since.clone()));
            (pr_id, since)
        };
        // Reopened from disk: the wait, with its start, is still there.
        let store = Store::open(&path).unwrap();
        let pr = store.get_pull_request(&id).unwrap();
        assert_eq!(
            pr.merge_wait.as_ref().unwrap().kind,
            MergeWaitKind::UnpushedCommits
        );
        assert_eq!(pr.merge_wait.as_ref().unwrap().since, Some(since));
        assert!(store.clear_merge_wait(&id).unwrap());
        assert!(store.get_pull_request(&id).unwrap().merge_wait.is_none());
        assert!(!store.clear_merge_wait(&id).unwrap());
    }

    #[test]
    fn a_rate_limit_between_hold_reports_keeps_the_start_and_report() {
        let (store, project_id) = store_with_pr();
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    standing_approval: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        let pr_id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let (wait, reported) = store
            .set_merge_wait(
                &pr_id,
                Some("h1"),
                None,
                MergeWaitKind::UnansweredMessage,
                "a message is unanswered",
                None,
            )
            .unwrap();
        assert!(!reported);
        let since = wait.since.clone().unwrap();
        store.mark_merge_wait_reported(&pr_id).unwrap();
        // A rate limit overwrites the kind, then the hold returns.
        let _ = store.set_merge_wait(
            &pr_id,
            Some("h1"),
            None,
            MergeWaitKind::RateLimited,
            "GitHub is limiting requests",
            Some("2027-01-01T00:00:00Z"),
        );
        let (wait, reported) = store
            .set_merge_wait(
                &pr_id,
                Some("h1"),
                None,
                MergeWaitKind::UnansweredMessage,
                "a second message is unanswered",
                None,
            )
            .unwrap();
        assert!(reported, "the coordinator was already told of this head");
        assert_eq!(wait.since, Some(since));
    }

    #[test]
    fn a_told_mark_survives_the_wait_row_going() {
        let (store, _project_id) = store_with_pr();
        let pr_id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let _ = store.set_merge_wait(
            &pr_id,
            Some("h1"),
            None,
            MergeWaitKind::UnansweredMessage,
            "a message is unanswered",
            None,
        );
        store.mark_merge_wait_reported(&pr_id).unwrap();
        assert!(store.clear_merge_wait(&pr_id).unwrap());
        // The checks ran again on the same commit: the wait returns,
        // but the coordinator was already told of this head.
        let (_, reported) = store
            .set_merge_wait(
                &pr_id,
                Some("h1"),
                None,
                MergeWaitKind::UnansweredMessage,
                "a message is unanswered",
                None,
            )
            .unwrap();
        assert!(reported);
    }

    fn inline(id: &str, review: &str, reply_to: Option<&str>, at: &str) -> PrComment {
        PrComment {
            id: id.into(),
            kind: PrCommentKind::Inline,
            author: Some("rev".into()),
            body: format!("comment {id}"),
            created_at: Some(at.into()),
            updated_at: Some(at.into()),
            url: None,
            review_id: Some(review.into()),
            path: Some("src/a.rs".into()),
            line: Some(7),
            original_line: Some(7),
            side: Some(DiffSide::New),
            commit: Some("abc".into()),
            in_reply_to: reply_to.map(str::to_string),
        }
    }

    fn review(id: &str, state: ReviewState, body: &str, at: &str) -> Review {
        Review {
            id: id.into(),
            author: Some("rev".into()),
            state,
            body: body.into(),
            submitted_at: Some(at.into()),
            commit: Some("abc".into()),
        }
    }

    #[test]
    fn the_conversation_groups_inline_comments_into_threads_under_their_review() {
        let plain = PrComment {
            kind: PrCommentKind::Conversation,
            review_id: None,
            path: None,
            line: None,
            original_line: None,
            side: None,
            commit: None,
            ..inline("c1", "", None, "2026-10-02T09:00:00Z")
        };
        let mut lost = inline("t9", "r_gone", None, "2026-10-02T12:00:00Z");
        lost.line = None;
        let conv = conversation(
            "pr_1",
            vec![
                review(
                    "r1",
                    ReviewState::ChangesRequested,
                    "Two things.",
                    "2026-10-02T10:00:00Z",
                ),
                // Only a reply to r1's thread: not an entry of its own.
                review("r2", ReviewState::Commented, "", "2026-10-02T11:00:00Z"),
                review("r3", ReviewState::Approved, "", "2026-10-02T13:00:00Z"),
            ],
            vec![
                plain,
                inline("t1", "r1", None, "2026-10-02T10:00:00Z"),
                inline("t2", "r1", None, "2026-10-02T10:00:01Z"),
                inline("t1b", "r2", Some("t1"), "2026-10-02T11:00:00Z"),
                lost,
            ],
        );
        let kinds: Vec<_> = conv.entries.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                PrEntryKind::Comment,
                PrEntryKind::Review,
                PrEntryKind::Thread,
                PrEntryKind::Review
            ]
        );
        let r1 = &conv.entries[1];
        assert_eq!(r1.review.as_ref().unwrap().id, "r1");
        assert_eq!(r1.threads.len(), 2);
        let ids: Vec<_> = r1.threads[0]
            .comments
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["t1", "t1b"]);
        assert_eq!(
            (r1.threads[0].path.as_str(), r1.threads[0].line),
            ("src/a.rs", Some(7))
        );
        assert!(conv.entries[2].threads[0].outdated);
        assert_eq!(
            conv.entries[3].review.as_ref().unwrap().state,
            ReviewState::Approved
        );
    }

    fn forge_pr(check: CheckStatus) -> ForgePr {
        ForgePr {
            title: "PR center".into(),
            body: String::new(),
            comments: None,
            reactions: None,
            thread_resolved: None,
            default_branch: None,
            author: Some("claude".into()),
            state: PullRequestState::Open,
            head_ref: Some("f".into()),
            base_ref: Some("main".into()),
            head_sha: Some("abc".into()),
            mergeable: Mergeability::Mergeable,
            review_decision: ReviewDecision::None,
            additions: Some(1),
            deletions: Some(0),
            changed_files: Some(1),
            opened_at: Some("2026-10-02T00:00:00Z".into()),
            updated_at: None,
            merged_at: None,
            closed_at: None,
            checks: vec![Check {
                name: "CI / test".into(),
                status: check,
                conclusion: None,
                details_url: None,
                started_at: None,
                completed_at: None,
            }],
            reviews: vec![],
        }
    }

    fn types(store: &Store, after: i64) -> Vec<&'static str> {
        store
            .events_after(after, 100)
            .unwrap()
            .into_iter()
            .map(|e| e.event_type.as_str())
            .collect()
    }

    #[test]
    fn projects_task_pull_requests_and_forge_changes() {
        let (store, project_id) = store_with_pr();
        let before = store.last_seq().unwrap();
        let targets = store.ensure_pull_requests().unwrap();
        assert_eq!(targets.len(), 1);
        assert!(targets[0].never_synced);
        assert_eq!(types(&store, before), ["pr.updated"]);
        // Idempotent.
        let seq = store.last_seq().unwrap();
        store.ensure_pull_requests().unwrap();
        assert_eq!(store.last_seq().unwrap(), seq);

        let id = targets[0].id.clone();
        let pr = store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Pending))
            .unwrap();
        assert_eq!(pr.checks_state, ChecksState::Pending);
        assert_eq!(pr.repo, "quark-systems/quark");
        assert_eq!(pr.number, 16);
        assert_eq!(types(&store, seq), ["check.updated", "pr.updated"]);

        // An unchanged read emits nothing.
        let seq = store.last_seq().unwrap();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Pending))
            .unwrap();
        assert_eq!(store.last_seq().unwrap(), seq);

        let mut green = forge_pr(CheckStatus::Success);
        green.reviews.push(Review {
            id: "R1".into(),
            author: Some("mattsanchez".into()),
            state: ReviewState::Approved,
            body: String::new(),
            submitted_at: None,
            commit: Some("abc".into()),
        });
        store.apply_forge_pr(&id, &green).unwrap();
        assert_eq!(
            types(&store, seq),
            ["check.updated", "review.updated", "pr.updated"]
        );
        let listed = store
            .list_pull_requests(Some(PullRequestState::Open), Some(&project_id))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].checks_state, ChecksState::Passing);
        assert_eq!(listed[0].reviews.len(), 1);
        assert!(store
            .list_pull_requests(Some(PullRequestState::Merged), None)
            .unwrap()
            .is_empty());

        // A failed read is recorded once.
        let seq = store.last_seq().unwrap();
        store.set_pr_sync_error(&id, "gh: offline").unwrap();
        store.set_pr_sync_error(&id, "gh: offline").unwrap();
        assert_eq!(types(&store, seq), ["pr.updated"]);
        assert_eq!(
            store.get_pull_request(&id).unwrap().sync_error.as_deref(),
            Some("gh: offline")
        );

        // Merged pull requests are no longer read.
        let mut merged = green.clone();
        merged.state = PullRequestState::Merged;
        store.apply_forge_pr(&id, &merged).unwrap();
        assert!(store.get_pull_request(&id).unwrap().sync_error.is_none());
        assert!(store.ensure_pull_requests().unwrap().is_empty());
    }

    #[test]
    fn a_review_on_the_head_needs_the_worker() {
        let (store, _) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let mut pr = forge_pr(CheckStatus::Success);
        store.apply_forge_pr(&id, &pr).unwrap();
        assert!(store.needing_worker().unwrap().is_empty());
        let review = |commit: &str| Review {
            id: "R1".into(),
            author: Some("mattsanchez".into()),
            state: ReviewState::ChangesRequested,
            body: "Rename it.".into(),
            submitted_at: None,
            commit: Some(commit.into()),
        };
        // Left on an earlier head: the push since answered it.
        pr.reviews = vec![review("old")];
        store.apply_forge_pr(&id, &pr).unwrap();
        assert!(store.needing_worker().unwrap().is_empty());
        pr.reviews = vec![review("abc")];
        store.apply_forge_pr(&id, &pr).unwrap();
        let needing = store.needing_worker().unwrap();
        assert_eq!(needing.len(), 1);
        assert_eq!(needing[0].pull_request.reviews.len(), 1);
    }

    #[tokio::test]
    async fn a_merge_is_reported_once_with_no_title() {
        let t = crate::test_telemetry();
        let (store, project) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        let mine: Vec<_> = t
            .recent(500)
            .into_iter()
            .filter(|e| {
                e.properties
                    .get("project_id")
                    .is_some_and(|v| v == &project)
            })
            .collect();
        assert_eq!(mine.iter().filter(|e| e.event == "pr_opened").count(), 1);
        let ended: Vec<_> = mine.iter().filter(|e| e.event == "pr_finished").collect();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].properties["state"], "merged");
        assert_eq!(ended[0].properties["by_worker"], true);
    }

    fn merged_pr() -> ForgePr {
        ForgePr {
            state: PullRequestState::Merged,
            merged_at: Some("2026-10-03T00:00:00Z".into()),
            closed_at: Some("2026-10-03T00:00:00Z".into()),
            ..forge_pr(CheckStatus::Success)
        }
    }

    #[test]
    fn merge_cooldown_epoch_starts_on_leaving_draft_keeps_on_quarks_rebase_and_restarts_on_a_push()
    {
        let (store, project_id) = store_with_pr();
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    merge_cooldown_minutes: Some(5),
                    ..Default::default()
                },
            )
            .unwrap();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let url = store.get_pull_request(&id).unwrap().url;
        let mut draft = forge_pr(CheckStatus::Success);
        draft.state = PullRequestState::Draft;
        store.apply_forge_pr(&id, &draft).unwrap();
        assert!(store.merge_cooldown(&id).unwrap().is_none());
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        let epoch = store.merge_cooldown(&id).unwrap().unwrap();
        assert_eq!(epoch.head_sha.as_deref(), Some("abc"));
        let first_since = epoch.since.clone();
        // The same head keeps the epoch.
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        assert_eq!(
            store.merge_cooldown(&id).unwrap().unwrap().since,
            first_since
        );
        // Quark's own rebase keeps it too.
        store.record_pr_rebase(&url, "abc", "rebased").unwrap();
        let mut rebased = forge_pr(CheckStatus::Success);
        rebased.head_sha = Some("rebased".into());
        store.apply_forge_pr(&id, &rebased).unwrap();
        let epoch = store.merge_cooldown(&id).unwrap().unwrap();
        assert_eq!(epoch.head_sha.as_deref(), Some("rebased"));
        assert_eq!(epoch.since, first_since);
        // A new push restarts it.
        let mut pushed = forge_pr(CheckStatus::Success);
        pushed.head_sha = Some("pushed".into());
        store.apply_forge_pr(&id, &pushed).unwrap();
        let epoch = store.merge_cooldown(&id).unwrap().unwrap();
        assert_eq!(epoch.head_sha.as_deref(), Some("pushed"));
        assert_ne!(epoch.since, first_since);
        // Going back to draft, or turning the cooldown off, drops it.
        let mut redraft = pushed.clone();
        redraft.state = PullRequestState::Draft;
        store.apply_forge_pr(&id, &redraft).unwrap();
        assert!(store.merge_cooldown(&id).unwrap().is_none());
    }

    fn pr_task(store: &Store, project_id: &str) -> quark_systems::Task {
        let tasks = store.list_tasks(project_id).unwrap();
        assert_eq!(tasks.len(), 1);
        tasks.into_iter().next().unwrap()
    }

    fn in_review_snapshot() -> FleetSnapshot {
        let et = EngineTask {
            id: "ship-pr-center".into(),
            title: "PR center".into(),
            kind: None,
            state: TaskState::InReview,
            state_note: Some(format!("PR {URL}")),
            state_source: None,
            harness: None,
            pull_request_url: Some(URL.into()),
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            warnings: Vec::new(),
            session_ended: false,
        };
        FleetSnapshot { tasks: vec![et] }
    }

    fn state_events(store: &Store, after: i64) -> Vec<quark_systems::Event> {
        store
            .events_after(after, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::TaskStateChanged)
            .collect()
    }

    #[test]
    fn a_merge_noticed_while_the_engine_task_exists_finishes_the_task() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let before = store.last_seq().unwrap();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        // InReview tasks finish through finish_landed, as in a refresh.
        store.finish_landed().unwrap();
        let task = pr_task(&store, &project_id);
        assert_eq!(task.state, TaskState::Done);
        let events = state_events(&store, before);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["task"]["state"], "done");
        assert_eq!(events[0].payload["previous_state"], "in_review");

        // The engine still reports the finished task as in review until it
        // cleans the task up; that must not move the task back or repeat the
        // event on every refresh.
        let after = store.last_seq().unwrap();
        store
            .apply_snapshot(&project_id, &in_review_snapshot())
            .unwrap();
        store
            .apply_snapshot(&project_id, &in_review_snapshot())
            .unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
        assert!(state_events(&store, after).is_empty());
    }

    #[test]
    fn a_merge_while_the_worker_works_on_a_steer_waits_for_finish_landed() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        // The stored row is still Running: the done, the new steer and
        // the busy signal all fell between two refreshes, so the first
        // snapshot that sees the in-review task is already working on
        // a steer. It must land as InReview, not stay Running.
        let mut running = in_review_snapshot();
        running.tasks[0].state = TaskState::Running;
        store.apply_snapshot(&project_id, &running).unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Running);
        let mut working = in_review_snapshot();
        working.tasks[0].steer_working_since = Some(std::time::SystemTime::now());
        working.tasks[0].state_note = Some("Working on a new message.".into());
        store.apply_snapshot(&project_id, &working).unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::InReview);
        assert_eq!(
            pr_task(&store, &project_id).state_note.as_deref(),
            Some("Working on a new message.")
        );
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        // Not finished here: leftovers are marked between the sync and
        // finish_landed, as for any in-review task.
        assert_eq!(pr_task(&store, &project_id).state, TaskState::InReview);
        store.finish_landed().unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
    }

    #[test]
    fn an_engine_task_that_disappears_after_its_merge_is_done() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        // The engine cleaned the task up: it is gone from the snapshot.
        store
            .apply_snapshot(&project_id, &FleetSnapshot { tasks: vec![] })
            .unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
    }

    #[test]
    fn records_left_in_review_by_a_merge_correct_on_the_next_snapshot() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        // The state the app showed before this fix: merged PR, task still in
        // review with the worker's last status line, and never revisited.
        store
            .write(|tx, _| {
                tx.execute(
                    "UPDATE tasks SET state = 'in_review', state_note = ?1",
                    [format!("PR {URL}")],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::InReview);
        let before = store.last_seq().unwrap();
        store
            .apply_snapshot(&project_id, &FleetSnapshot { tasks: vec![] })
            .unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
        let events = state_events(&store, before);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["previous_state"], "in_review");
    }

    #[test]
    fn a_task_that_disappears_without_a_merged_pr_keeps_its_state() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        store
            .apply_snapshot(&project_id, &FleetSnapshot { tasks: vec![] })
            .unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::InReview);
    }

    #[test]
    fn a_task_that_worked_on_another_tasks_pull_request_is_done_when_it_lands() {
        let (store, project_id) = store_with_pr();
        // A review task reports the pull request the first task opened.
        let mut snap = in_review_snapshot();
        let mut review = snap.tasks[0].clone();
        review.id = "review-pr-16".into();
        review.title = "Review".into();
        snap.tasks.push(review);
        store.apply_snapshot(&project_id, &snap).unwrap();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store.apply_forge_pr(&id, &merged_pr()).unwrap();
        store.finish_landed().unwrap();
        // The engine still reports both in review.
        store.apply_snapshot(&project_id, &snap).unwrap();
        let tasks = store.list_tasks(&project_id).unwrap();
        assert_eq!(tasks.len(), 2);
        assert!(
            tasks.iter().all(|t| t.state == TaskState::Done),
            "{tasks:?}"
        );
    }

    #[test]
    fn a_stack_keeps_every_pull_request_and_finishes_when_the_last_lands() {
        const BOTTOM: &str = "https://github.com/quark-systems/quark/pull/20";
        const TOP: &str = "https://github.com/quark-systems/quark/pull/21";
        let (store, project_id) = store_with_pr();
        // The worker reported the stack, but the engine's newest is the top:
        // the bottom one is still tracked.
        let mut snap = in_review_snapshot();
        snap.tasks[0].pull_request_url = Some(TOP.into());
        snap.tasks[0].pull_request_urls = vec![BOTTOM.into(), TOP.into()];
        store.apply_snapshot(&project_id, &snap).unwrap();
        // A later snapshot with only the newest loses nothing.
        snap.tasks[0].pull_request_urls.clear();
        store.apply_snapshot(&project_id, &snap).unwrap();
        let targets = store.ensure_pull_requests().unwrap();
        let id = |url: &str| targets.iter().find(|t| t.url == url).unwrap().id.clone();
        let (first, bottom, top) = (id(URL), id(BOTTOM), id(TOP));
        let task = pr_task(&store, &project_id);
        for pr in [&first, &bottom, &top] {
            assert_eq!(
                store.get_pull_request(pr).unwrap().task_id.as_deref(),
                Some(task.id.as_str())
            );
        }

        let at = |head: &str, base: &str| ForgePr {
            head_ref: Some(head.into()),
            base_ref: Some(base.into()),
            default_branch: Some("main".into()),
            ..forge_pr(CheckStatus::Success)
        };
        // The first pull request was replaced by the stack and closed.
        store
            .apply_forge_pr(
                &first,
                &ForgePr {
                    state: PullRequestState::Closed,
                    ..at("old", "main")
                },
            )
            .unwrap();
        store
            .apply_forge_pr(&bottom, &at("feat-a", "main"))
            .unwrap();
        store.apply_forge_pr(&top, &at("feat-b", "feat-a")).unwrap();
        // The top waits for the bottom; the bottom stands on main.
        let (below, base, default_branch) = store.stacked_on(&top).unwrap().unwrap();
        assert_eq!((below.as_str(), base.as_str()), (BOTTOM, "feat-a"));
        assert_eq!(default_branch, "main");
        assert!(store.stacked_on(&bottom).unwrap().is_none());

        // The bottom merges: the task stays in review for the top, which
        // its worker is told to retarget.
        let merged = |head: &str, base: &str| ForgePr {
            state: PullRequestState::Merged,
            merged_at: Some("2026-10-03T00:00:00Z".into()),
            closed_at: Some("2026-10-03T00:00:00Z".into()),
            ..at(head, base)
        };
        store
            .apply_forge_pr(&bottom, &merged("feat-a", "main"))
            .unwrap();
        store.finish_landed().unwrap();
        store.apply_snapshot(&project_id, &snap).unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::InReview);
        let retarget = store.needing_retarget().unwrap();
        assert_eq!(retarget.len(), 1);
        assert_eq!(retarget[0].owner.pull_request.url, TOP);
        assert!(store.stacked_on(&top).unwrap().is_none());

        // Retargeted and merged: every pull request landed, so it is done.
        store
            .apply_forge_pr(&top, &merged("feat-b", "main"))
            .unwrap();
        store.finish_landed().unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
    }

    fn any_branch(store: &Store, project_id: &str, on: bool) {
        let mut targets = quark_systems::MergeTargets::default();
        if on {
            targets.any_branch.insert("quark-systems/quark".into());
        }
        store
            .update_project(
                project_id,
                quark_systems::UpdateProject {
                    merge_targets: Some(targets),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    #[test]
    fn a_repo_that_merges_into_any_branch_lands_there() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        let on = |base: &str| ForgePr {
            base_ref: Some(base.into()),
            default_branch: Some("main".into()),
            ..forge_pr(CheckStatus::Success)
        };
        store.apply_forge_pr(&id, &on("integration/x")).unwrap();
        // Off, only the default branch is a target.
        assert_eq!(
            store.off_default(&id).unwrap(),
            Some(("integration/x".into(), "main".into()))
        );
        assert!(store
            .open_on_other_branches(&project_id)
            .unwrap()
            .is_empty());

        any_branch(&store, &project_id, true);
        assert!(store.off_default(&id).unwrap().is_none());
        assert!(store
            .get_project(&project_id)
            .unwrap()
            .merge_targets
            .any_branch
            .contains("quark-systems/quark"));
        assert_eq!(
            store.open_on_other_branches(&project_id).unwrap(),
            vec![(
                URL.to_string(),
                "quark-systems/quark".to_string(),
                "integration/x".to_string()
            )]
        );
        // Standing approval merges it like one into the default branch.
        assert!(store.standing_approval_ready().unwrap().is_empty());
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    standing_approval: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.standing_approval_ready().unwrap().len(), 1);

        // Merged there, the change landed: the task is done and nothing is
        // stranded.
        store
            .apply_forge_pr(
                &id,
                &ForgePr {
                    state: PullRequestState::Merged,
                    merged_at: Some("2026-10-03T00:00:00Z".into()),
                    closed_at: Some("2026-10-03T00:00:00Z".into()),
                    ..on("integration/x")
                },
            )
            .unwrap();
        store.finish_landed().unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
        assert!(store.stranded_untold().unwrap().is_empty());
    }

    #[test]
    fn waiting_includes_a_sync_error_ready_does_not() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    standing_approval: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.standing_approval_ready().unwrap().len(), 1);
        store.set_pr_sync_error(&id, "rate limited").unwrap();
        assert!(store.standing_approval_ready().unwrap().is_empty());
        assert_eq!(store.standing_approval_waiting().unwrap().len(), 1);
    }

    #[test]
    fn a_stack_on_an_integration_branch_still_merges_bottom_up_and_moves_onto_it() {
        const BOTTOM: &str = "https://github.com/quark-systems/quark/pull/20";
        const TOP: &str = "https://github.com/quark-systems/quark/pull/21";
        const PROMOTION: &str = "https://github.com/quark-systems/quark/pull/30";
        let (store, project_id) = store_with_pr();
        any_branch(&store, &project_id, true);
        let mut snap = in_review_snapshot();
        snap.tasks[0].pull_request_url = Some(TOP.into());
        snap.tasks[0].pull_request_urls = vec![BOTTOM.into(), TOP.into()];
        store.apply_snapshot(&project_id, &snap).unwrap();
        let targets = store.ensure_pull_requests().unwrap();
        let id = |url: &str| targets.iter().find(|t| t.url == url).unwrap().id.clone();
        let (first, bottom, top) = (id(URL), id(BOTTOM), id(TOP));
        let at = |head: &str, base: &str| ForgePr {
            head_ref: Some(head.into()),
            base_ref: Some(base.into()),
            default_branch: Some("main".into()),
            ..forge_pr(CheckStatus::Success)
        };
        store
            .apply_forge_pr(
                &first,
                &ForgePr {
                    state: PullRequestState::Closed,
                    ..at("old", "main")
                },
            )
            .unwrap();
        // A person's promotion pull request of the integration branch, which
        // no task owns, does not make that branch a stack.
        store
            .write(|tx, events| record_coordinator_pr(tx, events, &project_id, PROMOTION))
            .unwrap();
        let promotion: String = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT id FROM pull_requests WHERE url = ?1",
                    [PROMOTION],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        store
            .apply_forge_pr(&promotion, &at("integration/x", "main"))
            .unwrap();
        store
            .apply_forge_pr(&bottom, &at("feat-a", "integration/x"))
            .unwrap();
        store.apply_forge_pr(&top, &at("feat-b", "feat-a")).unwrap();
        assert!(store.off_default(&bottom).unwrap().is_none());
        assert!(store.stacked_on(&bottom).unwrap().is_none());
        let (below, _, onto) = store.stacked_on(&top).unwrap().unwrap();
        assert_eq!((below.as_str(), onto.as_str()), (BOTTOM, "integration/x"));

        let merged = |head: &str, base: &str| ForgePr {
            state: PullRequestState::Merged,
            merged_at: Some("2026-10-03T00:00:00Z".into()),
            closed_at: Some("2026-10-03T00:00:00Z".into()),
            ..at(head, base)
        };
        store
            .apply_forge_pr(&bottom, &merged("feat-a", "integration/x"))
            .unwrap();
        let retarget = store.needing_retarget().unwrap();
        assert_eq!(retarget.len(), 1);
        assert_eq!(retarget[0].owner.pull_request.url, TOP);
        assert_eq!(retarget[0].default_branch, "integration/x");

        store
            .apply_forge_pr(&top, &merged("feat-b", "integration/x"))
            .unwrap();
        store.finish_landed().unwrap();
        assert_eq!(pr_task(&store, &project_id).state, TaskState::Done);
    }

    #[test]
    fn standing_approval_selects_green_pull_requests() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        assert!(store.standing_approval_ready().unwrap().is_empty());
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    standing_approval: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        let ready = store.standing_approval_ready().unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].task.as_ref().unwrap().engine_id, "ship-pr-center");

        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Failure))
            .unwrap();
        assert!(store.standing_approval_ready().unwrap().is_empty());
    }

    #[test]
    fn a_task_in_review_with_only_closed_pull_requests_is_abandoned() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        assert!(store.abandoned_tasks().unwrap().is_empty());
        let closed = ForgePr {
            state: PullRequestState::Closed,
            closed_at: Some("2026-10-03T00:00:00Z".into()),
            ..forge_pr(CheckStatus::Success)
        };
        store.apply_forge_pr(&id, &closed).unwrap();
        let abandoned = store.abandoned_tasks().unwrap();
        assert_eq!(abandoned.len(), 1);
        assert_eq!(abandoned[0].task.engine_id, "ship-pr-center");
        assert_eq!(abandoned[0].urls, vec![URL.to_string()]);
        // Once the task failed (or was cancelled), it is left alone.
        store
            .apply_snapshot(&project_id, &pr_snapshot(TaskState::Failed))
            .unwrap();
        assert!(store.abandoned_tasks().unwrap().is_empty());
    }

    #[test]
    fn standing_approval_leaves_a_cancelled_tasks_pull_request_to_a_person() {
        let (store, project_id) = store_with_pr();
        let id = store.ensure_pull_requests().unwrap()[0].id.clone();
        store
            .apply_forge_pr(&id, &forge_pr(CheckStatus::Success))
            .unwrap();
        store
            .update_project(
                &project_id,
                quark_systems::UpdateProject {
                    standing_approval: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.standing_approval_ready().unwrap().len(), 1);
        store
            .apply_snapshot(&project_id, &pr_snapshot(TaskState::Cancelled))
            .unwrap();
        assert!(store.standing_approval_ready().unwrap().is_empty());
    }
}
