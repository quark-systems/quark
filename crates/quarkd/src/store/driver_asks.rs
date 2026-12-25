//! What the review loop asked a Project's coordinator about its repos'
//! verification drivers, so that it asks once.

use rusqlite::params;

use super::{Result, Store};
use crate::now_rfc3339;

/// To have a driver made for a repo that has none.
pub const CREATE: &str = "create";
/// To keep a repo's driver current, every week.
pub const MAINTAIN: &str = "maintain";

impl Store {
    /// Records that `kind` was asked for `repo`; `false` when it was before.
    pub fn ask_about_driver(&self, project_id: &str, repo: &str, kind: &str) -> Result<bool> {
        self.write(|tx, _| {
            Ok(tx.execute(
                "INSERT OR IGNORE INTO verification_driver_asks (project_id, repo, kind, asked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![project_id, repo, kind, now_rfc3339()],
            )? == 1)
        })
    }

    /// Takes the record back, so that it can be asked again.
    pub fn forget_driver_ask(&self, project_id: &str, repo: &str, kind: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "DELETE FROM verification_driver_asks
                 WHERE project_id = ?1 AND repo = ?2 AND kind = ?3",
                params![project_id, repo, kind],
            )?;
            Ok(())
        })
    }

    /// The Projects and repos whose drivers are kept current.
    pub fn maintained_drivers(&self) -> Result<Vec<(String, String)>> {
        self.read(|c| {
            let mut q =
                c.prepare("SELECT project_id, repo FROM verification_driver_asks WHERE kind = ?1")?;
            let rows = q.query_map([MAINTAIN], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}
