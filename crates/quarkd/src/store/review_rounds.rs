//! The review loop's rounds ([`crate::review_loop`]). Each change emits
//! `pr.updated`, whose pull request lists them.

use quark_systems::{
    PullRequest, ReviewRound, RoundReview, RoundStage, RoundState, RoundVerification,
};
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::pull_requests::{emit_pr, parse_enum, PrOwner};
use super::{new_id, Result, Store, StoreError};
use crate::now_rfc3339;

const ROUND_SELECT: &str = "SELECT id, number, head_sha, carried, state, stages, report_url, error,
    started_at, completed_at, review,
    (SELECT t.id FROM tasks t JOIN pull_requests p ON p.project_id = t.project_id
      WHERE p.id = pull_request_id AND t.engine_id = review_task),
    accepted_by, verifications FROM review_rounds";

fn round_from_row(r: &Row) -> rusqlite::Result<ReviewRound> {
    let mut review: Option<RoundReview> = r
        .get::<_, Option<String>>(10)?
        .and_then(|j| serde_json::from_str(&j).ok());
    if let Some(review) = &mut review {
        review.task_id = r.get(11)?;
    }
    Ok(ReviewRound {
        id: r.get(0)?,
        number: r.get(1)?,
        head_sha: r.get(2)?,
        carried: r.get(3)?,
        state: parse_enum(&r.get::<_, String>(4)?).unwrap_or(RoundState::Error),
        stages: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        report_url: r.get(6)?,
        error: r.get(7)?,
        started_at: r.get(8)?,
        completed_at: r.get(9)?,
        review,
        accepted_by: r.get(12)?,
        verifications: serde_json::from_str(&r.get::<_, String>(13)?).unwrap_or_default(),
    })
}

/// A pull request's rounds, oldest first.
pub(super) fn rounds_of(c: &Connection, pull_request_id: &str) -> Result<Vec<ReviewRound>> {
    let mut stmt = c.prepare(&format!(
        "{ROUND_SELECT} WHERE pull_request_id = ?1 ORDER BY started_at, rowid"
    ))?;
    let rows = stmt.query_map([pull_request_id], round_from_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub(super) fn get_round(c: &Connection, id: &str) -> Result<ReviewRound> {
    c.query_row(
        &format!("{ROUND_SELECT} WHERE id = ?1"),
        [id],
        round_from_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

/// Most times a head is tried when the rounds on it cannot run.
const MAX_TRIES: u32 = 4;

impl Store {
    /// Open pull requests whose head has no verdict and whose worker has
    /// handed them in: the task is in review. One that conflicts waits for
    /// the worker's rebase, which brings a new head. A head whose round could
    /// not run is due again 5 minutes later, then 10, then 15.
    pub fn rounds_due(&self) -> Result<Vec<PrOwner>> {
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT pr.id FROM pull_requests pr JOIN tasks t ON t.id = pr.task_id
                 WHERE pr.state IN ('open', 'draft') AND t.state = 'in_review'
                   AND pr.head_sha IS NOT NULL AND pr.sync_error IS NULL
                   AND pr.mergeable <> 'conflicting'
                   AND NOT EXISTS (SELECT 1 FROM review_rounds r
                       WHERE r.pull_request_id = pr.id AND r.head_sha = pr.head_sha
                         AND (r.state <> 'error' OR r.tries >= {MAX_TRIES}
                              OR (julianday('now') - julianday(r.completed_at)) * 24 * 60
                                 < 5 * r.tries))
                 ORDER BY pr.created_at, pr.id"
            ))?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        ids.iter().map(|id| self.pull_request_owner(id)).collect()
    }

    /// Drafts whose rounds are over: the loop made them drafts, and nothing
    /// is left to make them ready when it is turned off.
    pub fn drafts_with_rounds(&self) -> Result<Vec<PrOwner>> {
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT pr.id FROM pull_requests pr WHERE pr.state = 'draft'
                   AND EXISTS (SELECT 1 FROM review_rounds r WHERE r.pull_request_id = pr.id)
                 ORDER BY pr.created_at, pr.id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        ids.iter().map(|id| self.pull_request_owner(id)).collect()
    }

    /// Drafts that passed on their head and that the forge has not marked
    /// ready yet.
    pub fn drafts_owed_ready(&self) -> Result<Vec<PullRequest>> {
        let ids: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT pr.id FROM pull_requests pr
                 JOIN review_rounds r ON r.pull_request_id = pr.id AND r.head_sha = pr.head_sha
                 WHERE pr.state = 'draft' AND r.ready_owed = 1
                 ORDER BY pr.created_at, pr.id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        ids.iter().map(|id| self.get_pull_request(id)).collect()
    }

    /// Notes whether the pull request, on its current head, is still to be
    /// marked ready.
    pub fn set_ready_owed(&self, pull_request_id: &str, owed: bool) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE review_rounds SET ready_owed = ?2
                 WHERE pull_request_id = ?1 AND head_sha =
                     (SELECT head_sha FROM pull_requests WHERE id = ?1)",
                params![pull_request_id, owed],
            )?;
            Ok(())
        })
    }

    /// Starts the round on `head`, or tries it again after an error.
    pub fn begin_round(
        &self,
        pull_request_id: &str,
        head: &str,
        patch_id: Option<&str>,
    ) -> Result<ReviewRound> {
        self.write(|tx, events| {
            let id: String = tx.query_row(
                "INSERT INTO review_rounds
                     (id, pull_request_id, number, head_sha, patch_id, state, started_at)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(number), 0) + 1 FROM review_rounds
                                  WHERE pull_request_id = ?2), ?3, ?4, 'running', ?5)
                 ON CONFLICT (pull_request_id, head_sha) DO UPDATE SET
                     state = 'running', tries = tries + 1, error = NULL, completed_at = NULL,
                     stages = '[]', review = NULL, review_task = NULL, verifications = '[]',
                     patch_id = excluded.patch_id, started_at = excluded.started_at
                 RETURNING id",
                params![
                    new_id("rnd"),
                    pull_request_id,
                    head,
                    patch_id,
                    now_rfc3339()
                ],
                |r| r.get(0),
            )?;
            emit_pr(tx, events, pull_request_id)?;
            get_round(tx, &id)
        })
    }

    /// The newest round that cleared the same change as `patch_id`.
    pub fn passed_round(
        &self,
        pull_request_id: &str,
        patch_id: &str,
    ) -> Result<Option<ReviewRound>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "{ROUND_SELECT} WHERE pull_request_id = ?1 AND patch_id = ?2
                       AND (state = 'passed' OR accepted_by IS NOT NULL) ORDER BY started_at DESC, rowid DESC LIMIT 1"
                ),
                [pull_request_id, patch_id],
                round_from_row,
            )
            .optional()?)
        })
    }

    /// Records that `head` has the change `round` cleared: its verdict holds
    /// and nothing runs again.
    pub fn carry_round(
        &self,
        pull_request_id: &str,
        round: &ReviewRound,
        head: &str,
        patch_id: &str,
    ) -> Result<ReviewRound> {
        self.write(|tx, events| {
            let id = new_id("rnd");
            let now = now_rfc3339();
            tx.execute(
                "INSERT INTO review_rounds (id, pull_request_id, number, head_sha, patch_id,
                     carried, state, stages, report_url, started_at, completed_at,
                     review, review_task, accepted_by, verifications)
                 SELECT ?1, ?2, ?3, ?4, ?5, 1, state, ?6, ?7, ?8, ?8, review, review_task,
                     accepted_by, verifications
                 FROM review_rounds WHERE id = ?9
                 ON CONFLICT (pull_request_id, head_sha) DO UPDATE SET
                     number = excluded.number, patch_id = excluded.patch_id, carried = 1,
                     state = excluded.state, stages = excluded.stages, error = NULL,
                     report_url = excluded.report_url, started_at = excluded.started_at,
                     completed_at = excluded.completed_at, review = excluded.review,
                     review_task = excluded.review_task, accepted_by = excluded.accepted_by,
                     verifications = excluded.verifications",
                params![
                    id,
                    pull_request_id,
                    round.number,
                    head,
                    patch_id,
                    serde_json::to_string(&round.stages)?,
                    round.report_url,
                    now,
                    round.id
                ],
            )?;
            emit_pr(tx, events, pull_request_id)?;
            tx.query_row(
                &format!("{ROUND_SELECT} WHERE pull_request_id = ?1 AND head_sha = ?2"),
                [pull_request_id, head],
                round_from_row,
            )
            .map_err(Into::into)
        })
    }

    /// Ends a round with its verdict, or with why it has none.
    pub fn finish_round(
        &self,
        id: &str,
        state: RoundState,
        stages: &[RoundStage],
        error: Option<&str>,
    ) -> Result<ReviewRound> {
        self.write(|tx, events| {
            let pr: String = tx
                .query_row(
                    "UPDATE review_rounds SET state = ?2, stages = ?3, error = ?4, completed_at = ?5
                     WHERE id = ?1 RETURNING pull_request_id",
                    params![
                        id,
                        state.as_str(),
                        serde_json::to_string(stages)?,
                        error,
                        now_rfc3339()
                    ],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            emit_pr(tx, events, &pr)?;
            get_round(tx, id)
        })
    }

    pub fn set_round_report(&self, id: &str, url: &str) -> Result<()> {
        self.write(|tx, events| {
            let pr: Option<String> = tx
                .query_row(
                    "UPDATE review_rounds SET report_url = ?2 WHERE id = ?1
                     RETURNING pull_request_id",
                    [id, url],
                    |r| r.get(0),
                )
                .optional()?;
            match pr {
                Some(pr) => emit_pr(tx, events, &pr),
                None => Ok(()),
            }
        })
    }

    /// Records how far a running round got: its steps so far, and its review
    /// with the reviewer's engine task.
    pub fn set_round_review(
        &self,
        id: &str,
        stages: &[RoundStage],
        review: &RoundReview,
        task: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, events| {
            let pr: Option<String> = tx
                .query_row(
                    "UPDATE review_rounds SET stages = ?2, review = ?3,
                         review_task = COALESCE(?4, review_task)
                     WHERE id = ?1 RETURNING pull_request_id",
                    params![
                        id,
                        serde_json::to_string(stages)?,
                        serde_json::to_string(review)?,
                        task
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            match pr {
                Some(pr) => emit_pr(tx, events, &pr),
                None => Ok(()),
            }
        })
    }

    /// Records how far a running round got: its steps so far and what its
    /// verifiers found.
    pub fn set_round_verifications(
        &self,
        id: &str,
        stages: &[RoundStage],
        verifications: &[RoundVerification],
    ) -> Result<()> {
        self.write(|tx, events| {
            let pr: Option<String> = tx
                .query_row(
                    "UPDATE review_rounds SET stages = ?2, verifications = ?3
                     WHERE id = ?1 RETURNING pull_request_id",
                    params![
                        id,
                        serde_json::to_string(stages)?,
                        serde_json::to_string(verifications)?
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            match pr {
                Some(pr) => emit_pr(tx, events, &pr),
                None => Ok(()),
            }
        })
    }

    /// Records that the review posted for a round asks for changes, by its
    /// forge id; `None` once it was dismissed.
    pub fn set_change_request(&self, round_id: &str, review: Option<u64>) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE review_rounds SET review_request = ?2 WHERE id = ?1",
                params![round_id, review.map(|r| r as i64)],
            )?;
            Ok(())
        })
    }

    /// The reviews that still ask for changes on a pull request, as each
    /// round's id and the review's forge id.
    pub fn change_requests(&self, pull_request_id: &str) -> Result<Vec<(String, u64)>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id, review_request FROM review_rounds
                 WHERE pull_request_id = ?1 AND review_request IS NOT NULL ORDER BY rowid",
            )?;
            let rows = stmt.query_map([pull_request_id], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Forgets the rounds a stopped quarkd left running, so they start again.
    pub fn drop_running_rounds(&self) -> Result<()> {
        self.write(|tx, events| {
            let prs: Vec<String> = {
                let mut stmt = tx.prepare(
                    "DELETE FROM review_rounds WHERE state = 'running' RETURNING pull_request_id",
                )?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for pr in &prs {
                emit_pr(tx, events, pr)?;
            }
            Ok(())
        })
    }
}
