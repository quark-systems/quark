//! Where Projects moved to (quark#614): `project_moves`.

use quark_systems::{MovedTarget, ProjectMove};
use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

const SELECT: &str =
    "SELECT project_id, moved_to, moved_at, generation, returned_at, targets, group_id FROM project_moves";

fn from_row(r: &rusqlite::Row) -> rusqlite::Result<ProjectMove> {
    Ok(ProjectMove {
        project_id: r.get(0)?,
        moved_to: r.get(1)?,
        moved_at: r.get(2)?,
        generation: r.get(3)?,
        returned_at: r.get(4)?,
        targets: r
            .get::<_, Option<String>>(5)?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default(),
        group: r.get(6)?,
    })
}

impl Store {
    /// The Project's latest move, if it ever moved.
    pub fn project_move(&self, project_id: &str) -> Result<Option<ProjectMove>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT} WHERE project_id = ?1"),
                [project_id],
                from_row,
            )
            .optional()?)
        })
    }

    /// Whether the Project is frozen here because it moved.
    pub fn is_moved(&self, project_id: &str) -> Result<bool> {
        Ok(self
            .project_move(project_id)?
            .is_some_and(|m| m.returned_at.is_none()))
    }

    /// Records that the Project moved to `to`, one generation on: whole, or
    /// as the split `targets`.
    pub fn record_move(
        &self,
        project_id: &str,
        to: &str,
        targets: &[MovedTarget],
    ) -> Result<ProjectMove> {
        let targets = if targets.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(targets)
                    .map_err(|e| super::StoreError::Invalid(format!("move targets: {e}")))?,
            )
        };
        self.write(|tx, _events| {
            tx.execute(
                "INSERT INTO project_moves (project_id, moved_to, moved_at, generation, targets)
                 VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT (project_id) DO UPDATE SET moved_to = ?2, moved_at = ?3,
                     generation = generation + 1, returned_at = NULL, targets = ?4,
                     group_id = NULL, was_archived = 0",
                params![project_id, to, now_rfc3339(), targets],
            )?;
            Ok(tx.query_row(
                &format!("{SELECT} WHERE project_id = ?1"),
                [project_id],
                from_row,
            )?)
        })
    }

    /// Records that `members` (each with whether it was archived before)
    /// moved to `to` together, under the program office `group`.
    pub fn record_group_move(
        &self,
        group: &str,
        members: &[(String, bool)],
        to: &str,
    ) -> Result<()> {
        for (id, was_archived) in members {
            self.record_move(id, to, &[])?;
            self.write(|tx, _events| {
                tx.execute(
                    "UPDATE project_moves SET group_id = ?2, was_archived = ?3
                     WHERE project_id = ?1",
                    params![id, group, was_archived],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The Projects frozen here that moved with the group `group`, and
    /// whether each was archived before.
    pub fn group_moved(&self, group: &str) -> Result<Vec<(String, bool)>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT project_id, was_archived FROM project_moves
                 WHERE group_id = ?1 AND returned_at IS NULL
                 ORDER BY project_id <> ?1, project_id",
            )?;
            let rows = stmt
                .query_map([group], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Records that the move was undone.
    pub fn record_return(&self, project_id: &str) -> Result<ProjectMove> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_moves SET returned_at = ?2 WHERE project_id = ?1",
                params![project_id, now_rfc3339()],
            )?;
            tx.query_row(
                &format!("{SELECT} WHERE project_id = ?1"),
                [project_id],
                from_row,
            )
            .optional()?
            .ok_or(super::StoreError::NotFound)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::CreateProject;

    #[test]
    fn moves_count_generations() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(!s.is_moved(&p.id).unwrap());
        assert_eq!(
            s.record_move(&p.id, "https://a", &[]).unwrap().generation,
            1
        );
        assert!(s.is_moved(&p.id).unwrap());
        s.record_return(&p.id).unwrap();
        assert!(!s.is_moved(&p.id).unwrap());
        let m = s.record_move(&p.id, "https://b", &[]).unwrap();
        assert_eq!((m.generation, m.moved_to.as_str()), (2, "https://b"));
        assert!(m.returned_at.is_none());
        assert!(m.targets.is_empty());
        s.record_return(&p.id).unwrap();
        let teams = [MovedTarget {
            project_id: "prj_t".into(),
            name: "Team".into(),
        }];
        let m = s.record_move(&p.id, "https://c", &teams).unwrap();
        assert_eq!(m.targets, teams);
        assert_eq!(s.project_move(&p.id).unwrap().unwrap().targets, teams);
    }
}
