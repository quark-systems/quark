//! Dependencies between issues in two Projects (quark#614):
//! `project_links`. A split records the ones it cut; coordinators and the
//! app add and remove them ([`crate::cross_links`]), which mirrors each
//! into the waiting Project's Beads as a gate and resolves it when the
//! blocker closes.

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
        self.links_where("project_id = ?1 OR depends_on_project = ?1", &[&project_id])
    }

    /// Links whose blocker has not closed yet, in every Project.
    pub fn open_project_links(&self) -> Result<Vec<ProjectLink>> {
        self.links_where("resolved_at IS NULL", &[])
    }

    /// The link from `link`'s issue to its blocker, if recorded.
    pub fn get_project_link(&self, link: &LinkKey) -> Result<Option<ProjectLink>> {
        Ok(self
            .links_where(
                "project_id = ?1 AND issue_id = ?2 AND depends_on_project = ?3
                 AND depends_on_issue = ?4",
                &[
                    &link.project_id,
                    &link.issue_id,
                    &link.depends_on_project,
                    &link.depends_on_issue,
                ],
            )?
            .pop())
    }

    /// Records the Beads gate that mirrors `link`.
    pub fn set_project_link_gate(&self, link: &LinkKey, gate_id: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_links SET gate_id = ?5
                 WHERE project_id = ?1 AND issue_id = ?2 AND depends_on_project = ?3
                   AND depends_on_issue = ?4",
                params![
                    link.project_id,
                    link.issue_id,
                    link.depends_on_project,
                    link.depends_on_issue,
                    gate_id
                ],
            )?;
            Ok(())
        })
    }

    /// Marks `link` resolved (its blocker closed). Returns whether it was
    /// still open.
    pub fn resolve_project_link(&self, link: &LinkKey) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "UPDATE project_links SET resolved_at = ?5
                 WHERE project_id = ?1 AND issue_id = ?2 AND depends_on_project = ?3
                   AND depends_on_issue = ?4 AND resolved_at IS NULL",
                params![
                    link.project_id,
                    link.issue_id,
                    link.depends_on_project,
                    link.depends_on_issue,
                    now_rfc3339()
                ],
            )? > 0)
        })
    }

    /// Forgets `link`. Returns whether it was recorded.
    pub fn remove_project_link(&self, link: &LinkKey) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "DELETE FROM project_links
                 WHERE project_id = ?1 AND issue_id = ?2 AND depends_on_project = ?3
                   AND depends_on_issue = ?4",
                params![
                    link.project_id,
                    link.issue_id,
                    link.depends_on_project,
                    link.depends_on_issue
                ],
            )? > 0)
        })
    }

    fn links_where(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<ProjectLink>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT project_id, issue_id, depends_on_project, depends_on_issue, kind,
                        created_at, gate_id, resolved_at
                 FROM project_links
                 WHERE {filter}
                 ORDER BY created_at, project_id, issue_id"
            ))?;
            let rows = stmt
                .query_map(args, |r| {
                    Ok(ProjectLink {
                        project_id: r.get(0)?,
                        issue_id: r.get(1)?,
                        depends_on_project: r.get(2)?,
                        depends_on_issue: r.get(3)?,
                        kind: r.get(4)?,
                        created_at: r.get(5)?,
                        gate_id: r.get(6)?,
                        resolved_at: r.get(7)?,
                        issue_title: None,
                        depends_on_title: None,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }
}

/// Names one link: the waiting issue and its blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkKey {
    pub project_id: String,
    pub issue_id: String,
    pub depends_on_project: String,
    pub depends_on_issue: String,
}

impl From<&ProjectLink> for LinkKey {
    fn from(l: &ProjectLink) -> Self {
        Self {
            project_id: l.project_id.clone(),
            issue_id: l.issue_id.clone(),
            depends_on_project: l.depends_on_project.clone(),
            depends_on_issue: l.depends_on_issue.clone(),
        }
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

        let key = LinkKey::from(&from_b[0]);
        s.set_project_link_gate(&key, "a-gate").unwrap();
        assert_eq!(
            s.open_project_links().unwrap()[0].gate_id.as_deref(),
            Some("a-gate")
        );
        assert!(s.resolve_project_link(&key).unwrap());
        assert!(!s.resolve_project_link(&key).unwrap());
        assert!(s.open_project_links().unwrap().is_empty());
        assert!(s
            .get_project_link(&key)
            .unwrap()
            .unwrap()
            .resolved_at
            .is_some());
        assert!(s.remove_project_link(&key).unwrap());
        assert!(s.get_project_link(&key).unwrap().is_none());
    }
}
