//! Where each Project keeps its issues (`issue_tracking`): no row means
//! its Beads database; a row names one external tracker and its settings.

use quark_systems::IssueTracking;
use rusqlite::{params, OptionalExtension};

use super::{Result, Store, StoreError};
use crate::now_rfc3339;

impl Store {
    /// The Project's issue tracking; built in when nothing is set.
    pub fn issue_tracking(&self, project_id: &str) -> Result<IssueTracking> {
        let row: Option<(String, String)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT provider, settings FROM issue_tracking WHERE project_id = ?1",
                [project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        match row {
            None => Ok(IssueTracking::default()),
            Some((_, settings)) => serde_json::from_str(&settings)
                .map_err(|e| StoreError::Invalid(format!("issue tracking settings: {e}"))),
        }
    }

    /// Every Project that keeps its issues in an external tracker.
    pub fn external_issue_tracking(&self) -> Result<Vec<(String, IssueTracking)>> {
        let rows: Vec<(String, String)> = self.read(|c| {
            let mut st = c.prepare("SELECT project_id, settings FROM issue_tracking")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(pid, s)| Some((pid, serde_json::from_str::<IssueTracking>(&s).ok()?)))
            .filter(|(_, t)| !t.is_builtin())
            .collect())
    }

    /// Sets where the Project keeps its issues; built in removes the row.
    pub fn set_issue_tracking(&self, project_id: &str, t: &IssueTracking) -> Result<()> {
        let settings = serde_json::to_string(t)
            .map_err(|e| StoreError::Invalid(format!("issue tracking settings: {e}")))?;
        let provider = serde_json::to_value(t.provider)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        self.write(|tx, _| {
            if t.is_builtin() {
                tx.execute(
                    "DELETE FROM issue_tracking WHERE project_id = ?1",
                    [project_id],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO issue_tracking (project_id, provider, settings, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (project_id)
                     DO UPDATE SET provider = ?2, settings = ?3, updated_at = ?4",
                    params![project_id, provider, settings, now_rfc3339()],
                )?;
            }
            Ok(())
        })
    }
}
