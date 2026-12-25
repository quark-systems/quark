//! The review loop's questions to a person: one open decision at most for
//! each pull request, about a change its rounds could not settle.

use quark_systems::{Decision, DecisionBrief, DecisionState, EventType, ReviewRound};
use rusqlite::{params, OptionalExtension};

use super::pull_requests::emit_pr;
use super::review_rounds::get_round;
use super::{
    append_event, decision_from_row, insert_decision, mark_answered, new_id, number_if_unset,
    without_secrets, Result, Store, StoreError, DECISION_SELECT,
};
use crate::now_rfc3339;

/// Under the daemon's own prefix ([`super::is_daemon_decision`]): no engine
/// holds these.
const PREFIX: &str = "quarkd/review-loop/";

/// What a worker reports about a failed round it will not push for.
pub const DISPUTED: &str = "disputed";
/// Minutes a `done` stands without a new commit before it is taken as "this
/// needs no change": a push takes a while to be read back.
const DONE_AFTER_MIN: u32 = 5;

/// The pull request a decision with this engine id is about, when the
/// review loop asked it.
pub fn escalated_pull_request(engine_id: &str) -> Option<&str> {
    engine_id.strip_prefix(PREFIX)
}

/// A failed round whose worker says the change needs nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispute {
    pub pull_request_id: String,
    /// The worker reported [`DISPUTED`]; else it reported done without a new
    /// commit.
    pub disputed: bool,
    /// What it said.
    pub note: String,
}

impl Store {
    /// Rounds of a pull request that failed in a row: since one last passed
    /// or was accepted, and since a person last said to go on.
    pub fn failed_rounds(&self, pull_request_id: &str) -> Result<u32> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM review_rounds r
                 WHERE r.pull_request_id = ?1 AND r.state = 'failed' AND r.accepted_by IS NULL
                   AND NOT EXISTS (SELECT 1 FROM review_rounds p
                       WHERE p.pull_request_id = ?1 AND p.rowid > r.rowid
                         AND (p.state = 'passed' OR p.accepted_by IS NOT NULL))
                   AND NOT EXISTS (SELECT 1 FROM decisions d
                       WHERE d.engine_id = ?2 AND d.answered_by IS NOT NULL
                         AND julianday(d.answered_at) >= julianday(r.completed_at))",
                [pull_request_id, &format!("{PREFIX}{pull_request_id}")],
                |r| r.get(0),
            )?)
        })
    }

    /// Asks a person about a pull request, or brings the question already
    /// open about it up to date.
    pub fn escalate_review(
        &self,
        pull_request_id: &str,
        question: &str,
        brief: &DecisionBrief,
    ) -> Result<Decision> {
        let engine_id = format!("{PREFIX}{pull_request_id}");
        self.write(|tx, events| {
            let (project_id, task_id): (String, Option<String>) = tx
                .query_row(
                    "SELECT project_id, task_id FROM pull_requests WHERE id = ?1",
                    [pull_request_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            let open = tx
                .query_row(
                    &format!("{DECISION_SELECT} WHERE engine_id = ?1 AND state = 'open'"),
                    [&engine_id],
                    decision_from_row,
                )
                .optional()?;
            let decision = match open {
                Some(old) => {
                    let d = Decision {
                        question: quark_redact::redact_prose(question).into_owned(),
                        brief: without_secrets(brief)?,
                        ..old
                    };
                    tx.execute(
                        "UPDATE decisions SET question = ?2, brief = ?3 WHERE id = ?1",
                        params![d.id, d.question, serde_json::to_string(&d.brief)?],
                    )?;
                    d
                }
                None => {
                    let mut d = Decision {
                        id: new_id("dec"),
                        project_id: project_id.clone(),
                        task_id,
                        question: question.to_string(),
                        state: DecisionState::Open,
                        brief: brief.clone(),
                        opened_at: now_rfc3339(),
                        ..Default::default()
                    };
                    insert_decision(tx, &engine_id, &mut d)?;
                    d
                }
            };
            append_event(
                tx,
                events,
                Some(&project_id),
                EventType::DecisionOpened,
                serde_json::to_value(&decision)?,
            )?;
            Ok(decision)
        })
    }

    /// The pull requests with an open question from the review loop.
    pub fn escalated_reviews(&self) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT substr(engine_id, length(?1) + 1) FROM decisions
                 WHERE state = 'open' AND substr(engine_id, 1, length(?1)) = ?1 ORDER BY rowid",
            )?;
            let rows = stmt.query_map([PREFIX], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Closes the open question about a pull request, if there is one.
    pub fn withdraw_escalation(&self, pull_request_id: &str, reason: &str) -> Result<()> {
        self.write(|tx, events| {
            let open = tx
                .query_row(
                    &format!("{DECISION_SELECT} WHERE engine_id = ?1 AND state = 'open'"),
                    [format!("{PREFIX}{pull_request_id}")],
                    decision_from_row,
                )
                .optional()?;
            let Some(old) = open else {
                return Ok(());
            };
            let mut d = Decision {
                state: DecisionState::Answered,
                answered_at: Some(now_rfc3339()),
                answer_why: Some(format!("Withdrawn: {reason}")),
                ..old
            };
            number_if_unset(tx, &mut d)?;
            mark_answered(tx, events, &d)
        })
    }

    /// Pull requests whose head failed its round and whose worker has since
    /// said, without a new commit, that the change needs nothing more. Not
    /// one a person is being asked about, or answered about since.
    pub fn disputed_rounds(&self) -> Result<Vec<Dispute>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT pr.id, e.kind, e.note, MAX(e.id)
                 FROM pull_requests pr
                 JOIN tasks t ON t.id = pr.task_id
                 JOIN review_rounds r ON r.pull_request_id = pr.id AND r.head_sha = pr.head_sha
                 JOIN task_events e ON e.task_id = t.id
                 WHERE pr.state IN ('open', 'draft') AND t.state = 'in_review'
                   AND r.state = 'failed' AND r.accepted_by IS NULL
                   AND julianday(e.ts) > julianday(r.completed_at)
                   AND (e.kind = ?2 OR (e.kind = 'done'
                        AND (julianday('now') - julianday(e.ts)) * 24 * 60 >= ?3))
                   AND NOT EXISTS (SELECT 1 FROM decisions d WHERE d.engine_id = ?1 || pr.id
                       AND (d.state = 'open' OR julianday(d.answered_at) >= julianday(e.ts)))
                 GROUP BY pr.id ORDER BY pr.created_at, pr.id",
            )?;
            let rows = stmt.query_map(params![PREFIX, DISPUTED, DONE_AFTER_MIN], |r| {
                Ok(Dispute {
                    pull_request_id: r.get(0)?,
                    disputed: r.get::<_, String>(1)? == DISPUTED,
                    note: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records that `by` accepted the change although its round failed.
    pub fn accept_round(&self, round_id: &str, by: &str) -> Result<ReviewRound> {
        self.write(|tx, events| {
            let pr: String = tx
                .query_row(
                    "UPDATE review_rounds SET accepted_by = ?2
                     WHERE id = ?1 AND state = 'failed' RETURNING pull_request_id",
                    [round_id, by],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            emit_pr(tx, events, &pr)?;
            get_round(tx, round_id)
        })
    }
}
