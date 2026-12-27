//! Plans to hand work from one Project to another, or to merge a Project
//! into one, where both live (quark#614): `project_transfers`.

use std::collections::BTreeMap;

use quark_systems::{Decision, ProjectTransfer, SplitState, TransferSpec};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::decisions::IMPORTED_PREFIX;
use super::{next_number, Result, Store, StoreError};
use crate::now_rfc3339;

/// What a transfer took, kept to finish it and to undo it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransferRecord {
    /// The Project that takes the work, and its name then.
    pub to: String,
    pub to_name: String,
    pub merge: bool,
    /// The Project repo's `main` here before anything was taken.
    pub repo_head: Option<String>,
    /// Every issue, by id, with its status before.
    pub issues: BTreeMap<String, String>,
    /// Issues the other Project already had a copy of, from an earlier
    /// split or transfer, with when each was last updated there.
    pub had: BTreeMap<String, String>,
    /// When each issue was last updated in the other Project once it had
    /// arrived; one that differs has been worked on since.
    #[serde(default)]
    pub arrived: BTreeMap<String, String>,
    pub memories: Vec<TakenMemory>,
    pub artifacts: Vec<TakenArtifact>,
    /// The copy each decision has in the other Project, by id.
    pub decisions: BTreeMap<String, String>,
    pub proposals: Vec<String>,
    /// Repos a merge adds to the other Project: name there and URL.
    pub repos: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakenMemory {
    pub key: String,
    /// Its key in the other Project, which may have one of the same name.
    pub to_key: String,
    /// The other Project already remembers the same under this key.
    #[serde(default)]
    pub had: bool,
    /// Its line of the Beads export here.
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakenArtifact {
    pub id: String,
    pub slug: String,
    /// Its slug in the other Project, which may have one of the same name.
    pub to_slug: String,
}

impl Store {
    /// The Project's transfer plan, or the last one applied.
    pub fn project_transfer(&self, project_id: &str) -> Result<Option<ProjectTransfer>> {
        type Row = (String, i64, String, String, String, String);
        let row: Option<Row> = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id, revision, state, spec, updated_by, updated_at
                 FROM project_transfers WHERE project_id = ?1 AND state <> 'discarded'",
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
        row.map(
            |(project_id, revision, state, spec, updated_by, updated_at)| {
                Ok(ProjectTransfer {
                    project_id,
                    revision,
                    state: serde_json::from_value(serde_json::Value::String(state))?,
                    spec: serde_json::from_str(&spec)?,
                    updated_by,
                    updated_at,
                    running: false,
                })
            },
        )
        .transpose()
    }

    /// Writes the Project's transfer plan over revision `base` (0 when there
    /// is none yet). A plan someone changed since is a conflict. A new plan
    /// over an applied one gives up undoing that one.
    pub fn save_project_transfer(
        &self,
        project_id: &str,
        base: i64,
        spec: &TransferSpec,
        by: &str,
    ) -> Result<ProjectTransfer> {
        self.get_project(project_id)?;
        let text = serde_json::to_string(spec)?;
        self.write(|tx, _events| {
            let now = now_rfc3339();
            let changed = if base == 0 {
                tx.execute(
                    "INSERT INTO project_transfers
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
                    "UPDATE project_transfers
                     SET revision = revision + 1, state = 'proposed', applied = NULL,
                         spec = ?3, updated_by = ?4, updated_at = ?5
                     WHERE project_id = ?1 AND revision = ?2
                       AND state IN ('proposed', 'applied')",
                    params![project_id, base, text, by, now],
                )?
            };
            if changed == 0 {
                return Err(StoreError::Conflict(
                    "the transfer plan changed since you read it, or is being applied; read it again"
                        .into(),
                ));
            }
            Ok(())
        })?;
        self.project_transfer(project_id)?
            .ok_or(StoreError::NotFound)
    }

    /// What the transfer being applied, or applied, took.
    pub fn transfer_record(&self, project_id: &str) -> Result<Option<TransferRecord>> {
        let text: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT applied FROM project_transfers WHERE project_id = ?1",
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
    pub fn start_transfer(
        &self,
        project_id: &str,
        revision: i64,
        record: &TransferRecord,
    ) -> Result<()> {
        let text = serde_json::to_string(record)?;
        self.write(|tx, _events| {
            let n = tx.execute(
                "UPDATE project_transfers SET state = 'applying', applied = ?3
                 WHERE project_id = ?1 AND revision = ?2 AND state = 'proposed'",
                params![project_id, revision, text],
            )?;
            if n == 0 {
                return Err(StoreError::Conflict(
                    "the transfer plan changed since you read it; read it again".into(),
                ));
            }
            Ok(())
        })
    }

    /// Records that the transfer is applied, and what it left.
    pub fn finish_transfer(&self, project_id: &str, record: &TransferRecord) -> Result<()> {
        let text = serde_json::to_string(record)?;
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_transfers SET state = 'applied', applied = ?3, updated_at = ?2
                 WHERE project_id = ?1 AND state = 'applying'",
                params![project_id, now_rfc3339(), text],
            )?;
            Ok(())
        })
    }

    /// Records that the transfer was undone: its plan may be changed again.
    pub fn reopen_transfer(&self, project_id: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE project_transfers
                 SET state = 'proposed', applied = NULL, revision = revision + 1, updated_at = ?2
                 WHERE project_id = ?1",
                params![project_id, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Discards the plan, or forgets how to undo an applied one. Returns
    /// whether there was one; one being applied stays. Its row is kept, so
    /// a later plan never reuses a revision someone has read.
    pub fn discard_project_transfer(&self, project_id: &str) -> Result<bool> {
        self.write(|tx, _events| {
            Ok(tx.execute(
                "UPDATE project_transfers SET state = 'discarded', applied = NULL
                 WHERE project_id = ?1 AND state NOT IN ('discarded', ?2)",
                params![project_id, SplitState::Applying.as_str()],
            )? > 0)
        })
    }

    /// The Project a transfer being applied gives `issue` to.
    pub fn issue_transferring(&self, project_id: &str, issue: &str) -> Result<Option<String>> {
        let applying = self
            .project_transfer(project_id)?
            .is_some_and(|t| t.state == SplitState::Applying);
        if !applying {
            return Ok(None);
        }
        Ok(self
            .transfer_record(project_id)?
            .filter(|r| r.issues.contains_key(issue))
            .map(|r| r.to_name))
    }

    /// Lists artifacts (id, slug there) under `project_id` from now on, with
    /// their comments.
    pub fn rehome_artifacts(&self, project_id: &str, to: &[(String, String)]) -> Result<()> {
        self.write(|tx, _events| {
            for (id, slug) in to {
                tx.execute(
                    "UPDATE artifacts SET project_id = ?2, slug = ?3 WHERE id = ?1",
                    params![id, project_id, slug],
                )?;
                tx.execute(
                    "UPDATE artifact_comments SET project_id = ?2 WHERE artifact_id = ?1",
                    params![id, project_id],
                )?;
            }
            Ok(())
        })
    }

    /// Puts a copy of `d` in the log of `project_id` under its next number,
    /// as `id`. One already there is left as it is.
    pub fn copy_decision(&self, project_id: &str, id: &str, d: &Decision) -> Result<()> {
        self.write(|tx, _events| {
            let there: i64 =
                tx.query_row("SELECT COUNT(*) FROM decisions WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
            if there > 0 {
                return Ok(());
            }
            let number = next_number(tx, project_id)?;
            tx.execute(
                "INSERT INTO decisions (id, project_id, engine_id, question, state, answer,
                     answered_by, opened_at, answered_at, number, brief, answered_via,
                     answer_why, outcome, acted_at)
                 SELECT ?1, ?2, ?3, question, state, answer, answered_by, opened_at,
                     answered_at, ?4, brief, answered_via, answer_why, outcome, acted_at
                 FROM decisions WHERE id = ?5",
                params![
                    id,
                    project_id,
                    format!("{IMPORTED_PREFIX}{id}"),
                    number,
                    d.id
                ],
            )?;
            Ok(())
        })
    }

    /// Takes the copies `ids` made by [`Store::copy_decision`] back out.
    pub fn drop_decision_copies(&self, ids: &[String]) -> Result<()> {
        self.write(|tx, _events| {
            for id in ids {
                tx.execute(
                    "DELETE FROM decisions WHERE id = ?1 AND engine_id = ?2",
                    params![id, format!("{IMPORTED_PREFIX}{id}")],
                )?;
            }
            Ok(())
        })
    }

    /// Lists the memory proposals `ids` under `project_id` from now on.
    pub fn rehome_proposals(&self, project_id: &str, ids: &[String]) -> Result<()> {
        self.write(|tx, _events| {
            for id in ids {
                tx.execute(
                    "UPDATE memory_proposals SET project_id = ?2 WHERE id = ?1",
                    params![id, project_id],
                )?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_keeps_its_revision_through_applying_and_undoing() {
        let s = Store::open_in_memory().unwrap();
        let project = |name: &str| {
            let input = serde_json::from_value(serde_json::json!({ "name": name })).unwrap();
            s.create_project(input).unwrap().id
        };
        let (pid, to) = (project("Tempo"), project("Lake"));
        let spec = TransferSpec {
            to: to.clone(),
            issues: vec!["t-1".into()],
            ..Default::default()
        };
        let one = s.save_project_transfer(&pid, 0, &spec, "you").unwrap();
        assert_eq!((one.revision, one.state), (1, SplitState::Proposed));
        assert!(matches!(
            s.save_project_transfer(&pid, 0, &spec, "you"),
            Err(StoreError::Conflict(_))
        ));
        let record = TransferRecord {
            to: to.clone(),
            to_name: "Lake".into(),
            issues: [("t-1".to_string(), "open".to_string())].into(),
            ..Default::default()
        };
        s.start_transfer(&pid, 1, &record).unwrap();
        assert_eq!(
            s.issue_transferring(&pid, "t-1").unwrap().as_deref(),
            Some("Lake")
        );
        assert_eq!(s.issue_transferring(&pid, "t-2").unwrap(), None);
        // Neither an edit nor discarding it stops one under way.
        assert!(s.save_project_transfer(&pid, 1, &spec, "you").is_err());
        assert!(!s.discard_project_transfer(&pid).unwrap());
        s.finish_transfer(&pid, &record).unwrap();
        assert_eq!(s.issue_transferring(&pid, "t-1").unwrap(), None);
        s.reopen_transfer(&pid).unwrap();
        let again = s.project_transfer(&pid).unwrap().unwrap();
        assert_eq!((again.revision, again.state), (2, SplitState::Proposed));
        assert_eq!(s.transfer_record(&pid).unwrap(), None);

        // A new plan may follow an applied one, and forgets its record.
        s.start_transfer(&pid, 2, &record).unwrap();
        s.finish_transfer(&pid, &record).unwrap();
        let next = s.save_project_transfer(&pid, 2, &spec, "you").unwrap();
        assert_eq!((next.revision, next.state), (3, SplitState::Proposed));
        assert_eq!(s.transfer_record(&pid).unwrap(), None);
        assert!(s.discard_project_transfer(&pid).unwrap());
        assert!(s.project_transfer(&pid).unwrap().is_none());
    }
}
