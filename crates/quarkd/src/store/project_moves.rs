//! Where Projects moved to (quark#614): `project_moves`.

use quark_systems::ProjectMove;
use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

const SELECT: &str =
    "SELECT project_id, moved_to, moved_at, generation, returned_at FROM project_moves";

fn from_row(r: &rusqlite::Row) -> rusqlite::Result<ProjectMove> {
    Ok(ProjectMove {
        project_id: r.get(0)?,
        moved_to: r.get(1)?,
        moved_at: r.get(2)?,
        generation: r.get(3)?,
        returned_at: r.get(4)?,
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

    /// Records that the Project moved to `to`, one generation on.
    pub fn record_move(&self, project_id: &str, to: &str) -> Result<ProjectMove> {
        self.write(|tx, _events| {
            tx.execute(
                "INSERT INTO project_moves (project_id, moved_to, moved_at, generation)
                 VALUES (?1, ?2, ?3, 1)
                 ON CONFLICT (project_id) DO UPDATE SET moved_to = ?2, moved_at = ?3,
                     generation = generation + 1, returned_at = NULL",
                params![project_id, to, now_rfc3339()],
            )?;
            Ok(tx.query_row(
                &format!("{SELECT} WHERE project_id = ?1"),
                [project_id],
                from_row,
            )?)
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
        assert_eq!(s.record_move(&p.id, "https://a").unwrap().generation, 1);
        assert!(s.is_moved(&p.id).unwrap());
        s.record_return(&p.id).unwrap();
        assert!(!s.is_moved(&p.id).unwrap());
        let m = s.record_move(&p.id, "https://b").unwrap();
        assert_eq!((m.generation, m.moved_to.as_str()), (2, "https://b"));
        assert!(m.returned_at.is_none());
    }
}
