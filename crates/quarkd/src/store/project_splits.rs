//! Plans to split a Project into teams where it lives (quark#614):
//! `project_splits`.

use quark_systems::{MovedTarget, ProjectSplit, SplitSpec, SplitState};
use rusqlite::{params, OptionalExtension};

use super::{Result, Store, StoreError};
use crate::now_rfc3339;

type Row = (String, i64, String, String, String, String, Option<String>);

/// What a split takes from the Project, kept while it is applied.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SplitRecord {
    /// The Project repo's `main` before anything was taken.
    pub repo_head: Option<String>,
    pub teams: Vec<TakenTeam>,
}

/// What one team takes.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TakenTeam {
    pub project_id: String,
    pub name: String,
    /// Every issue, by id, with its status before.
    pub issues: std::collections::BTreeMap<String, String>,
    /// Memories by key, each as its line of the Beads export.
    pub memories: std::collections::BTreeMap<String, String>,
    /// Library artifacts, slug by id.
    pub artifacts: std::collections::BTreeMap<String, String>,
}

fn split(row: Row) -> Result<ProjectSplit> {
    let (project_id, revision, state, spec, updated_by, updated_at, applied) = row;
    let record: Option<SplitRecord> = applied.map(|a| serde_json::from_str(&a)).transpose()?;
    Ok(ProjectSplit {
        project_id,
        revision,
        state: serde_json::from_value(serde_json::Value::String(state))?,
        spec: serde_json::from_str(&spec)?,
        updated_by,
        updated_at,
        teams: record
            .map(|r| r.teams)
            .unwrap_or_default()
            .into_iter()
            .map(|t| MovedTarget {
                project_id: t.project_id,
                name: t.name,
            })
            .collect(),
        running: false,
    })
}

impl Store {
    /// The Project's split plan, if it has one.
    pub fn project_split(&self, project_id: &str) -> Result<Option<ProjectSplit>> {
        let row = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id, revision, state, spec, updated_by, updated_at, applied
                 FROM project_splits WHERE project_id = ?1 AND state <> 'discarded'",
                [project_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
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
                     ON CONFLICT (project_id) DO UPDATE
                     SET revision = revision + 1, state = 'proposed', spec = ?2,
                         updated_by = ?3, updated_at = ?4
                     WHERE state = 'discarded'",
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
                    "the split plan changed since you read it, or has been applied; read it again"
                        .into(),
                ));
            }
            Ok(())
        })?;
        self.project_split(project_id)?.ok_or(StoreError::NotFound)
    }

    /// What the split being applied, or applied, took.
    pub fn split_record(&self, project_id: &str) -> Result<Option<SplitRecord>> {
        let text: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT applied FROM project_splits WHERE project_id = ?1",
                [project_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
        })?;
        Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
    }

    /// Starts applying revision `revision` of the plan, which must still be
    /// proposed.
    pub fn start_split(&self, project_id: &str, revision: i64, record: &SplitRecord) -> Result<()> {
        let text = serde_json::to_string(record)?;
        self.write(|tx, _events| {
            let n = tx.execute(
                "UPDATE project_splits SET state = 'applying', applied = ?3
                 WHERE project_id = ?1 AND revision = ?2 AND state = 'proposed'",
                params![project_id, revision, text],
            )?;
            if n == 0 {
                return Err(StoreError::Conflict(
                    "the split plan changed since you read it; read it again".into(),
                ));
            }
            Ok(())
        })
    }

    /// Records that the split is applied.
    pub fn finish_split(&self, project_id: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_splits SET state = 'applied', updated_at = ?2
                 WHERE project_id = ?1 AND state = 'applying'",
                params![project_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Records that the split was undone: its plan may be changed again.
    pub fn reopen_split(&self, project_id: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_splits
                 SET state = 'proposed', applied = NULL, revision = revision + 1, updated_at = ?2
                 WHERE project_id = ?1",
                params![project_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// The team a split being applied gives `issue` to.
    pub fn issue_leaving(&self, project_id: &str, issue: &str) -> Result<Option<String>> {
        let applying = self
            .project_split(project_id)?
            .is_some_and(|s| s.state == SplitState::Applying);
        if !applying {
            return Ok(None);
        }
        Ok(self.split_record(project_id)?.and_then(|r| {
            r.teams
                .into_iter()
                .find(|t| t.issues.contains_key(issue))
                .map(|t| t.name)
        }))
    }

    /// Lists the artifacts `ids` under `project_id` from now on.
    pub fn take_artifacts(&self, project_id: &str, ids: &[String]) -> Result<()> {
        self.write(|tx, _events| {
            for id in ids {
                tx.execute(
                    "UPDATE artifacts SET project_id = ?2 WHERE id = ?1",
                    params![id, project_id],
                )?;
            }
            Ok(())
        })
    }

    /// Discards the Project's split plan, or forgets how to undo an applied
    /// one. Returns whether there was one; one being applied stays. Its row
    /// is kept, so a later plan never reuses a revision someone has read.
    pub fn discard_project_split(&self, project_id: &str) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "UPDATE project_splits SET state = 'discarded', applied = NULL
                 WHERE project_id = ?1 AND state NOT IN ('discarded', ?2)",
                params![project_id, SplitState::Applying.as_str()],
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

        let record = SplitRecord {
            repo_head: None,
            teams: vec![TakenTeam {
                project_id: "prj_e".into(),
                name: "Engine".into(),
                issues: [("t-1".to_string(), "open".to_string())].into(),
                ..Default::default()
            }],
        };
        assert!(matches!(
            s.start_split(&pid, 1, &record),
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(s.issue_leaving(&pid, "t-1").unwrap(), None);
        s.start_split(&pid, 2, &record).unwrap();
        assert_eq!(s.split_record(&pid).unwrap(), Some(record));
        assert_eq!(
            s.issue_leaving(&pid, "t-1").unwrap().as_deref(),
            Some("Engine")
        );
        // Neither an edit nor discarding it stops one under way.
        assert!(matches!(
            s.save_project_split(&pid, 2, &spec("Lake"), "you"),
            Err(StoreError::Conflict(_))
        ));
        assert!(!s.discard_project_split(&pid).unwrap());
        s.finish_split(&pid).unwrap();
        let applied = s.project_split(&pid).unwrap().unwrap();
        assert_eq!(applied.state, SplitState::Applied);
        assert_eq!(applied.teams[0].name, "Engine");
        s.reopen_split(&pid).unwrap();
        let again = s.project_split(&pid).unwrap().unwrap();
        assert_eq!((again.revision, again.state), (3, SplitState::Proposed));
        assert!(again.teams.is_empty());

        assert!(s.discard_project_split(&pid).unwrap());
        assert!(!s.discard_project_split(&pid).unwrap());
        assert!(s.project_split(&pid).unwrap().is_none());
        // A new plan goes on from there, so an old edit cannot land on it.
        let new = s.save_project_split(&pid, 0, &spec("Lake"), "you").unwrap();
        assert_eq!(new.revision, 4);
    }
}
