//! Task issues: the Beads issue a task works on (`task_issues`).
//!
//! `start_task` with an `issue` links the task to it; the task-issue loop
//! ([`crate::api::task_issues`]) claims the issue while the task runs,
//! closes it when the task's work lands and opens it again when the task is
//! cancelled.

use quark_systems::TaskState;
use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

/// A task's link to its issue, with what the board says about the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskIssueLink {
    pub engine_id: String,
    pub issue_id: String,
    /// `linked`, `claimed`, `closed` or `released`.
    pub state: String,
    /// The task's state; `None` until the board shows the task.
    pub task_state: Option<TaskState>,
    pub task_title: Option<String>,
    /// The task's id on the board.
    pub task_id: Option<String>,
    /// Every pull request the task opened, comma-separated in the order
    /// reported (a stack's bottom one first).
    pub pull_request_url: Option<String>,
}

impl Store {
    /// Links the task `engine_id` to `issue_id`, replacing an earlier link.
    pub fn link_task_issue(&self, project_id: &str, engine_id: &str, issue_id: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT INTO task_issues (project_id, engine_id, issue_id, state, updated_at)
                 VALUES (?1, ?2, ?3, 'linked', ?4)
                 ON CONFLICT (project_id, engine_id)
                 DO UPDATE SET issue_id = ?3, state = 'linked', updated_at = ?4",
                params![project_id, engine_id, issue_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// The issue the task `engine_id` works on, if any.
    pub fn task_issue(&self, project_id: &str, engine_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT issue_id FROM task_issues WHERE project_id = ?1 AND engine_id = ?2",
                params![project_id, engine_id],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// The Project's links still to act on: linked or claimed.
    pub fn open_task_issues(&self, project_id: &str) -> Result<Vec<TaskIssueLink>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT ti.engine_id, ti.issue_id, ti.state, t.state, t.title,
                     COALESCE((SELECT group_concat(url, ', ') FROM (
                         SELECT url FROM task_pull_requests WHERE task_id = t.id
                         ORDER BY created_at, rowid)), t.pull_request_url),
                     t.id
                 FROM task_issues ti
                 LEFT JOIN tasks t ON t.project_id = ti.project_id AND t.engine_id = ti.engine_id
                 WHERE ti.project_id = ?1 AND ti.state IN ('linked', 'claimed')
                 ORDER BY ti.updated_at",
            )?;
            let rows = stmt.query_map([project_id], |r| {
                Ok(TaskIssueLink {
                    engine_id: r.get(0)?,
                    issue_id: r.get(1)?,
                    state: r.get(2)?,
                    task_state: r.get::<_, Option<String>>(3)?.map(|s| TaskState::parse(&s)),
                    task_title: r.get(4)?,
                    pull_request_url: r.get(5)?,
                    task_id: r.get(6)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Points every open link to `from` at `to`, when the issue moved to
    /// another tracker. Returns how many links moved.
    pub fn move_task_issue(&self, project_id: &str, from: &str, to: &str) -> Result<usize> {
        self.write(|tx, _| {
            Ok(tx.execute(
                "UPDATE task_issues SET issue_id = ?3, updated_at = ?4
                 WHERE project_id = ?1 AND issue_id = ?2 AND state IN ('linked', 'claimed')",
                params![project_id, from, to, now_rfc3339()],
            )?)
        })
    }

    /// How many open task links point at any of `issue_ids`.
    pub fn count_task_issues(&self, project_id: &str, issue_ids: &[String]) -> Result<usize> {
        let ids: std::collections::HashSet<&str> = issue_ids.iter().map(String::as_str).collect();
        self.read(|c| {
            let mut st = c.prepare(
                "SELECT issue_id FROM task_issues
                 WHERE project_id = ?1 AND state IN ('linked', 'claimed')",
            )?;
            let rows = st.query_map(params![project_id], |r| r.get::<_, String>(0))?;
            let mut n = 0;
            for r in rows {
                if ids.contains(r?.as_str()) {
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    /// Records where a link stands: `claimed`, `closed` or `released`.
    pub fn set_task_issue_state(
        &self,
        project_id: &str,
        engine_id: &str,
        state: &str,
    ) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE task_issues SET state = ?3, updated_at = ?4
                 WHERE project_id = ?1 AND engine_id = ?2",
                params![project_id, engine_id, state, now_rfc3339()],
            )?;
            Ok(())
        })
    }
}
