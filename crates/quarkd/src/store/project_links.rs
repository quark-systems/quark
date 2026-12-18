//! Dependencies between issues in two Projects (quark#614):
//! `project_links`. A split records the ones it cut; Phase 3 adds
//! creating and removing them and mirroring them into Beads.

use quark_systems::ProjectLink;
use rusqlite::params;

use super::{Result, Store};
use crate::now_rfc3339;

impl Store {
    /// Records that `issue_id` in `project_id` depends on `depends_on_issue`
    /// in `depends_on_project`. Returns whether it was new.
    pub fn add_project_link(
        &self,
        project_id: &str,
        issue_id: &str,
        depends_on_project: &str,
        depends_on_issue: &str,
        kind: &str,
    ) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "INSERT OR IGNORE INTO project_links (project_id, issue_id,
                     depends_on_project, depends_on_issue, kind, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    project_id,
                    issue_id,
                    depends_on_project,
                    depends_on_issue,
                    kind,
                    now_rfc3339()
                ],
            )? > 0)
        })
    }

    /// Links whose issue, or whose blocker, is in `project_id`.
    pub fn list_project_links(&self, project_id: &str) -> Result<Vec<ProjectLink>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT project_id, issue_id, depends_on_project, depends_on_issue, kind,
                        created_at
                 FROM project_links
                 WHERE project_id = ?1 OR depends_on_project = ?1
                 ORDER BY created_at, project_id, issue_id",
            )?;
            let rows = stmt
                .query_map([project_id], |r| {
                    Ok(ProjectLink {
                        project_id: r.get(0)?,
                        issue_id: r.get(1)?,
                        depends_on_project: r.get(2)?,
                        depends_on_issue: r.get(3)?,
                        kind: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_listed_from_both_sides_once() {
        let s = Store::open_in_memory().unwrap();
        assert!(s
            .add_project_link("prj_a", "a-1", "prj_b", "b-2", "blocks")
            .unwrap());
        assert!(!s
            .add_project_link("prj_a", "a-1", "prj_b", "b-2", "blocks")
            .unwrap());
        assert_eq!(s.list_project_links("prj_a").unwrap().len(), 1);
        let from_b = s.list_project_links("prj_b").unwrap();
        assert_eq!(from_b[0].issue_id, "a-1");
        assert!(s.list_project_links("prj_c").unwrap().is_empty());
    }
}
