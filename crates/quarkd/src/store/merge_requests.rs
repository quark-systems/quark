//! Merges the user asked the coordinator for.
//!
//! The coordinator cannot approve a merge: it passes on the user's ask, and
//! [`Store::user_asked`] finds that ask in what the user really wrote. The
//! PR center then carries the request until the pull request merges, is
//! refused, or changes.

use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

/// How long after the user wrote it an ask can still be used.
const ASK_LASTS: time::Duration = time::Duration::hours(24);

/// One pull request the user asked to merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    pub pull_request_id: String,
    /// The head the ask covers.
    pub head_sha: String,
    /// That head's content id, once read.
    pub patch_id: Option<String>,
    /// The user's message or decision it was checked against.
    pub ask_id: String,
    pub said: String,
    pub active: bool,
    /// The user took the ask back.
    pub cancelled: bool,
    pub requested_at: String,
}

fn from_row(r: &rusqlite::Row) -> rusqlite::Result<MergeRequest> {
    Ok(MergeRequest {
        pull_request_id: r.get(0)?,
        head_sha: r.get(1)?,
        patch_id: r.get(2)?,
        ask_id: r.get(3)?,
        said: r.get(4)?,
        active: r.get(5)?,
        cancelled: r.get(6)?,
        requested_at: r.get(7)?,
    })
}

const SELECT: &str = "SELECT pull_request_id, head_sha, patch_id, ask_id, said, active,
                             cancelled, requested_at FROM pr_merge_requests";

/// Text as compared with a quote: one space between words, any case.
fn plain(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether `text` holds `quote` as whole words.
fn quotes(text: &str, quote: &str) -> bool {
    let (text, quote) = (plain(text), plain(quote));
    !quote.is_empty()
        && text.match_indices(&quote).any(|(at, _)| {
            let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            !word(text[..at].chars().next_back()) && !word(text[at + quote.len()..].chars().next())
        })
}

/// Whether `text` names pull request `number`, by URL or as `#N` or `PR N`.
fn names(text: &str, url: &str, number: u64) -> bool {
    [
        url.to_string(),
        format!("#{number}"),
        format!("PR {number}"),
        format!("pull request {number}"),
    ]
    .iter()
    .any(|n| quotes(text, n))
}

impl Store {
    /// The user's own words that hold the quote `said`, newest first: a
    /// message they sent the coordinator, or their answer to a decision
    /// that names the pull request. Its id, or `None` when they wrote no
    /// such thing in the last day. Quark's own notes to the coordinator,
    /// and decisions the coordinator or a rule answered, are not theirs.
    pub fn user_asked(
        &self,
        project_id: &str,
        said: &str,
        url: &str,
        number: u64,
    ) -> Result<Option<String>> {
        let since = (time::OffsetDateTime::now_utc() - ASK_LASTS)
            .format(&time::format_description::well_known::Rfc3339)
            .expect("RFC 3339 formatting never fails for UTC");
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id, text, created_at, NULL FROM coordinator_outbox
                 WHERE project_id = ?1 AND created_at >= ?2
                   AND state IN ('sending', 'sent', 'unconfirmed')
                 UNION ALL
                 SELECT id, answer, answered_at, question || ' ' || COALESCE(brief, '')
                 FROM decisions
                 WHERE project_id = ?1 AND answered_at >= ?2 AND state = 'answered'
                   AND answer IS NOT NULL
                   AND COALESCE(answered_via, '') NOT IN ('coordinator', 'rule')
                 ORDER BY 3 DESC",
            )?;
            let rows = stmt.query_map(params![project_id, since], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, text, asked) = row?;
                let theirs = match &asked {
                    Some(question) => names(question, url, number),
                    None => !text.starts_with(crate::chat::ENGINE_NOTE),
                };
                if theirs && quotes(&text, said) {
                    return Ok(Some(id));
                }
            }
            Ok(None)
        })
    }

    pub fn merge_request(&self, id: &str) -> Result<Option<MergeRequest>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT} WHERE pull_request_id = ?1"),
                [id],
                from_row,
            )
            .optional()?)
        })
    }

    /// Records that the user asked to merge `id` at `head`.
    pub fn request_merge(&self, id: &str, head: &str, ask_id: &str, said: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT INTO pr_merge_requests
                     (pull_request_id, head_sha, patch_id, ask_id, said, active, requested_at)
                 VALUES (?1, ?2, NULL, ?3, ?4, 1, ?5)
                 ON CONFLICT (pull_request_id) DO UPDATE SET
                     patch_id = CASE WHEN head_sha = excluded.head_sha THEN patch_id END,
                     head_sha = excluded.head_sha, ask_id = excluded.ask_id,
                     said = excluded.said, active = 1, cancelled = 0, requested_at = excluded.requested_at",
                params![id, head, ask_id, said, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Requests still to carry out.
    pub fn active_merge_requests(&self) -> Result<Vec<MergeRequest>> {
        self.read(|c| {
            let mut stmt =
                c.prepare(&format!("{SELECT} WHERE active = 1 ORDER BY requested_at"))?;
            let rows = stmt.query_map([], from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Moves an active request to `head`, the same change as it asked for,
    /// with that head's content id when known.
    pub fn move_merge_request(&self, id: &str, head: &str, patch_id: Option<&str>) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE pr_merge_requests SET head_sha = ?2, patch_id = COALESCE(?3, patch_id)
                 WHERE pull_request_id = ?1 AND active = 1",
                params![id, head, patch_id],
            )?;
            Ok(())
        })
    }

    /// Ends the request on `id`. Whether one was active.
    pub fn end_merge_request(&self, id: &str) -> Result<bool> {
        self.write(|tx, _| {
            Ok(tx.execute(
                "UPDATE pr_merge_requests SET active = 0
                 WHERE pull_request_id = ?1 AND active = 1",
                [id],
            )? > 0)
        })
    }

    /// The user took the ask on `id` back. Whether one was active.
    pub fn cancel_merge_request(&self, id: &str) -> Result<bool> {
        self.write(|tx, _| {
            let active = tx.execute(
                "UPDATE pr_merge_requests SET active = 0
                 WHERE pull_request_id = ?1 AND active = 1",
                [id],
            )? > 0;
            tx.execute(
                "UPDATE pr_merge_requests SET cancelled = 1 WHERE pull_request_id = ?1",
                [id],
            )?;
            Ok(active)
        })
    }

    /// Whether `id`'s worker was already asked to resolve `head`'s conflict.
    pub fn conflict_told(&self, id: &str, head: &str) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT 1 FROM pr_conflict_tells WHERE pull_request_id = ?1 AND head_sha = ?2",
                params![id, head],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
        })
    }

    pub fn mark_conflict_told(&self, id: &str, head: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT INTO pr_conflict_tells (pull_request_id, head_sha) VALUES (?1, ?2)
                 ON CONFLICT (pull_request_id) DO UPDATE SET head_sha = excluded.head_sha",
                params![id, head],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_matches_whole_words_in_any_case_and_spacing() {
        assert!(quotes("Please MERGE\n PR 436, thanks", "merge pr 436"));
        assert!(!quotes("merge PR 4367", "merge PR 436"));
        assert!(!quotes("submerge it", "merge it"));
        assert!(!quotes("merge it", "  "));
    }

    #[test]
    fn a_decision_names_its_pull_request() {
        let url = "https://github.com/o/r/pull/7";
        assert!(names("Merge #7 now?", url, 7));
        assert!(names("Merge https://github.com/o/r/pull/7?", url, 7));
        assert!(!names("Merge #71 now?", url, 7));
        assert!(!names("Merge https://github.com/o/r/pull/71?", url, 7));
    }
}
