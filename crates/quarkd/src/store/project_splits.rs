//! Plans to split a Project into teams where it lives (quark#614):
//! `project_splits`.

use quark_systems::{ProjectSplit, SplitSpec, SplitState};
use rusqlite::{params, OptionalExtension};

use super::{Result, Store, StoreError};
use crate::now_rfc3339;

type Row = (String, i64, String, String, String, String);

fn split(row: Row) -> Result<ProjectSplit> {
    let (project_id, revision, state, spec, updated_by, updated_at) = row;
    Ok(ProjectSplit {
        project_id,
        revision,
        state: serde_json::from_value(serde_json::Value::String(state))?,
        spec: serde_json::from_str(&spec)?,
        updated_by,
        updated_at,
    })
}

impl Store {
    /// The Project's split plan, if it has one.
    pub fn project_split(&self, project_id: &str) -> Result<Option<ProjectSplit>> {
        let row = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id, revision, state, spec, updated_by, updated_at
                 FROM project_splits WHERE project_id = ?1",
                [project_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?)
        })?;
        row.map(split).transpose()
    }

    /// Writes the Project's split plan over revision `base` (0 when there is
    /// none yet). A plan someone changed since is a conflict.
    pub fn save_project_split(
        &self,
        project_id: &str,
        base: i64,
        spec: &SplitSpec,
        by: &str,
    ) -> Result<ProjectSplit> {
        self.get_project(project_id)?;
        let text = serde_json::to_string(spec)?;
        self.write(|tx, _events| {
            let now = now_rfc3339();
            let changed = if base == 0 {
                tx.execute(
                    "INSERT INTO project_splits
                       (project_id, revision, state, spec, updated_by, updated_at)
                     VALUES (?1, 1, 'proposed', ?2, ?3, ?4)
                     ON CONFLICT (project_id) DO NOTHING",
                    params![project_id, text, by, now],
                )?
            } else {
                tx.execute(
                    "UPDATE project_splits
                     SET revision = revision + 1, spec = ?3, updated_by = ?4, updated_at = ?5
                     WHERE project_id = ?1 AND revision = ?2 AND state = 'proposed'",
                    params![project_id, base, text, by, now],
                )?
            };
            if changed == 0 {
                return Err(StoreError::Conflict(
                    "the split plan changed since you read it; read it again".into(),
                ));
            }
            Ok(())
        })?;
        self.project_split(project_id)?.ok_or(StoreError::NotFound)
    }

    /// Discards the Project's split plan. Returns whether there was one.
    pub fn discard_project_split(&self, project_id: &str) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "DELETE FROM project_splits WHERE project_id = ?1 AND state = ?2",
                params![project_id, SplitState::Proposed.as_str()],
            )? > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::SplitTarget;

    fn spec(name: &str) -> SplitSpec {
        SplitSpec {
            targets: vec![SplitTarget {
                name: name.into(),
                ..Default::default()
            }],
            parent: None,
        }
    }

    #[test]
    fn an_edit_against_an_older_plan_is_refused() {
        let s = Store::open_in_memory().unwrap();
        let input = serde_json::from_value(serde_json::json!({"name": "Tempo"})).unwrap();
        let pid = s.create_project(input).unwrap().id;
        assert!(s.project_split(&pid).unwrap().is_none());

        let one = s
            .save_project_split(&pid, 0, &spec("Engine"), "coordinator")
            .unwrap();
        assert_eq!((one.revision, one.state), (1, SplitState::Proposed));
        assert!(matches!(
            s.save_project_split(&pid, 0, &spec("Lake"), "you"),
            Err(StoreError::Conflict(_))
        ));
        let two = s.save_project_split(&pid, 1, &spec("Lake"), "you").unwrap();
        assert_eq!((two.revision, two.updated_by.as_str()), (2, "you"));
        assert_eq!(two.spec.targets[0].name, "Lake");
        assert!(matches!(
            s.save_project_split(&pid, 1, &spec("Engine"), "coordinator"),
            Err(StoreError::Conflict(_))
        ));

        assert!(s.discard_project_split(&pid).unwrap());
        assert!(!s.discard_project_split(&pid).unwrap());
    }
}
