//! A Project's custom secrets (`project_secrets`): what each is and where it
//! goes, never its value ([`crate::project_secrets`]).

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{Result, Store};

/// One of a Project's secrets, without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProjectSecretRow {
    pub id: String,
    pub project_id: String,
    /// What the person calls it, such as "Hugging Face".
    pub name: String,
    /// The variable its tools read, such as `HF_TOKEN`.
    pub env: String,
    /// The hosts it goes to (at the edge, the only ones).
    pub hosts: Vec<String>,
    /// The header the edge puts it in, after `prefix`.
    pub header: String,
    pub prefix: String,
    /// `edge` (a stand-in in the worker, the value added at the Quark
    /// Cluster's edge) or `value` (the real value in the worker).
    pub mode: String,
    /// Its last 4 characters.
    pub hint: String,
    pub set_at: String,
    /// When a worker last received this value, or `None` when Quark has
    /// no record: no launch since recording started, or the value was
    /// replaced. Only the time, never anything from the value.
    pub last_used: Option<String>,
}

const SELECT: &str =
    "SELECT id, project_id, name, env, hosts, header, prefix, mode, hint, set_at, last_used FROM project_secrets";

fn row_from(r: &rusqlite::Row) -> rusqlite::Result<ProjectSecretRow> {
    let hosts: String = r.get(4)?;
    Ok(ProjectSecretRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        name: r.get(2)?,
        env: r.get(3)?,
        hosts: serde_json::from_str(&hosts).unwrap_or_default(),
        header: r.get(5)?,
        prefix: r.get(6)?,
        mode: r.get(7)?,
        hint: r.get(8)?,
        set_at: r.get(9)?,
        last_used: r.get(10)?,
    })
}

impl Store {
    /// The Project's secrets, by variable.
    pub fn project_secrets(&self, project_id: &str) -> Result<Vec<ProjectSecretRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!("{SELECT} WHERE project_id = ?1 ORDER BY env"))?;
            let rows = stmt.query_map([project_id], row_from)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Every secret kept with its real value, as (project, id).
    pub fn project_secrets_with_values(&self) -> Result<Vec<(String, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT project_id, id FROM project_secrets WHERE mode <> 'edge' ORDER BY project_id, id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Projects with a secret at the edge.
    pub fn projects_with_edge_secrets(&self) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT project_id FROM project_secrets WHERE mode = 'edge' ORDER BY project_id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    pub fn project_secret(&self, project_id: &str, id: &str) -> Result<Option<ProjectSecretRow>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT} WHERE project_id = ?1 AND id = ?2"),
                params![project_id, id],
                row_from,
            )
            .optional()?)
        })
    }

    /// Adds or replaces a secret's record.
    pub fn put_project_secret(&self, row: &ProjectSecretRow) -> Result<()> {
        self.write(|tx, _| put_project_secret_tx(tx, row))
    }

    /// Adds or replaces a secret's record, keeping the `last_used` the
    /// database holds now. For an edit without a new value: a worker may
    /// have received the secret while the edit was in flight, and the
    /// edit must not erase that stamp. The stamp is read in the same
    /// write, so nothing can slip between the read and the write.
    pub fn put_project_secret_keep_last_used(&self, row: &ProjectSecretRow) -> Result<()> {
        self.write(|tx, _| put_project_secret_keep_last_used_tx(tx, row))
    }

    /// Stamps `when` (RFC 3339) as the last time each of `ids` was given
    /// to a worker of `project_id`. Only the ids and the time are stored.
    /// Callers treat an error as ignorable: a launch must never fail
    /// because the stamp could not be written.
    pub fn mark_project_secrets_used(
        &self,
        project_id: &str,
        ids: &[String],
        when: &str,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.write(|tx, _| {
            for id in ids {
                tx.execute(
                    "UPDATE project_secrets SET last_used = ?1 WHERE project_id = ?2 AND id = ?3",
                    params![when, project_id, id],
                )?;
            }
            Ok(())
        })
    }

    pub fn delete_project_secret(&self, project_id: &str, id: &str) -> Result<()> {
        self.write(|tx, _| delete_project_secret_tx(tx, project_id, id))
    }

    /// Whether a Project with `id` exists. `Ok(false)` is the only
    /// answer that means gone: an error means unknown, and callers
    /// must not treat unknown as gone.
    pub fn project_exists(&self, id: &str) -> Result<bool> {
        self.read(|c| {
            Ok(
                c.query_row("SELECT 1 FROM projects WHERE id = ?1", [id], |_| Ok(true))
                    .optional()?
                    .is_some(),
            )
        })
    }

    /// Secrets whose Project no longer exists: rows left behind when a
    /// Project was deleted before its secrets were removed with it.
    /// Archived, provisioning and moved Projects still have a row, so
    /// their secrets are never returned here.
    pub fn orphan_project_secrets(&self) -> Result<Vec<ProjectSecretRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT} WHERE NOT EXISTS (SELECT 1 FROM projects WHERE projects.id = project_secrets.project_id) ORDER BY project_id, id"
            ))?;
            let rows = stmt.query_map([], row_from)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Deletes the secret's row only if no Project with its id exists
    /// at this moment. Returns whether a row was deleted. A Project
    /// recreated under the same id between the orphan check and this
    /// delete keeps its secret's row.
    pub fn delete_project_secret_if_no_project(&self, project_id: &str, id: &str) -> Result<bool> {
        self.write(|tx, _| {
            let n = tx.execute(
                "DELETE FROM project_secrets WHERE project_id = ?1 AND id = ?2
                 AND NOT EXISTS (SELECT 1 FROM projects WHERE id = ?1)",
                rusqlite::params![project_id, id],
            )?;
            Ok(n > 0)
        })
    }
}

fn put_project_secret_tx(tx: &rusqlite::Transaction, row: &ProjectSecretRow) -> Result<()> {
    let hosts = serde_json::to_string(&row.hosts).unwrap_or_else(|_| "[]".into());
    tx.execute(
        "INSERT INTO project_secrets (id, project_id, name, env, hosts, header, prefix, mode, hint, set_at, last_used)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (id) DO UPDATE SET name = ?3, env = ?4, hosts = ?5, header = ?6, prefix = ?7,
            mode = ?8, hint = ?9, set_at = ?10, last_used = ?11",
        params![
            row.id,
            row.project_id,
            row.name,
            row.env,
            hosts,
            row.header,
            row.prefix,
            row.mode,
            row.hint,
            row.set_at,
            row.last_used
        ],
    )?;
    Ok(())
}

fn put_project_secret_keep_last_used_tx(
    tx: &rusqlite::Transaction,
    row: &ProjectSecretRow,
) -> Result<()> {
    let hosts = serde_json::to_string(&row.hosts).unwrap_or_else(|_| "[]".into());
    tx.execute(
        "INSERT INTO project_secrets (id, project_id, name, env, hosts, header, prefix, mode, hint, set_at, last_used)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (id) DO UPDATE SET name = ?3, env = ?4, hosts = ?5, header = ?6, prefix = ?7,
            mode = ?8, hint = ?9, set_at = ?10,
            last_used = COALESCE(project_secrets.last_used, ?11)",
        params![
            row.id,
            row.project_id,
            row.name,
            row.env,
            hosts,
            row.header,
            row.prefix,
            row.mode,
            row.hint,
            row.set_at,
            row.last_used
        ],
    )?;
    Ok(())
}

fn delete_project_secret_tx(tx: &rusqlite::Transaction, project_id: &str, id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM project_secrets WHERE project_id = ?1 AND id = ?2",
        params![project_id, id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, project: &str, env: &str, mode: &str) -> ProjectSecretRow {
        ProjectSecretRow {
            id: id.into(),
            project_id: project.into(),
            name: env.into(),
            env: env.into(),
            hosts: vec!["huggingface.co".into()],
            header: "Authorization".into(),
            prefix: "Bearer ".into(),
            mode: mode.into(),
            hint: "abcd".into(),
            set_at: "2026-12-21T00:00:00Z".into(),
            last_used: None,
        }
    }

    #[test]
    fn secrets_are_kept_per_project() {
        let s = Store::open_in_memory().unwrap();
        s.put_project_secret(&row("sec_a00001", "p1", "HF_TOKEN", "edge"))
            .unwrap();
        // The same variable in another project, with its own value.
        s.put_project_secret(&row("sec_b00001", "p2", "HF_TOKEN", "value"))
            .unwrap();
        assert_eq!(s.project_secrets("p1").unwrap().len(), 1);
        assert_eq!(
            s.project_secrets("p1").unwrap()[0].hosts,
            vec!["huggingface.co"]
        );
        assert_eq!(s.projects_with_edge_secrets().unwrap(), vec!["p1"]);
        // One variable once per project.
        assert!(s
            .put_project_secret(&row("sec_c00001", "p1", "HF_TOKEN", "edge"))
            .is_err());
        let mut changed = row("sec_a00001", "p1", "HF_TOKEN", "value");
        changed.hint = "wxyz".into();
        s.put_project_secret(&changed).unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001").unwrap().unwrap().hint,
            "wxyz"
        );
        assert!(s.project_secret("p2", "sec_a00001").unwrap().is_none());
        s.delete_project_secret("p1", "sec_a00001").unwrap();
        assert!(s.project_secrets("p1").unwrap().is_empty());
    }

    #[test]
    fn last_used_is_null_until_marked_and_stays_put_by_a_read() {
        let s = Store::open_in_memory().unwrap();
        s.put_project_secret(&row("sec_a00001", "p1", "HF_TOKEN", "edge"))
            .unwrap();
        s.put_project_secret(&row("sec_b00001", "p1", "GROQ_API_KEY", "value"))
            .unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            None
        );
        // Listing (a read) never stamps anything.
        let _ = s.project_secrets("p1").unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            None
        );
        // A launch stamps only the ids given, only in its own project.
        s.mark_project_secrets_used("p1", &["sec_a00001".into()], "2026-12-22T00:00:00Z")
            .unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            Some("2026-12-22T00:00:00Z".into())
        );
        assert_eq!(
            s.project_secret("p1", "sec_b00001")
                .unwrap()
                .unwrap()
                .last_used,
            None
        );
        s.mark_project_secrets_used("p2", &["sec_a00001".into()], "2026-12-23T00:00:00Z")
            .unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            Some("2026-12-22T00:00:00Z".into())
        );
        // A later launch moves it; an empty list is a no-op.
        s.mark_project_secrets_used("p1", &[], "2026-12-24T00:00:00Z")
            .unwrap();
        s.mark_project_secrets_used("p1", &["sec_a00001".into()], "2026-12-24T00:00:00Z")
            .unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            Some("2026-12-24T00:00:00Z".into())
        );
        // An edit without a new value, built from a stale snapshot with
        // no stamp, keeps the stamp written meanwhile.
        let stale = row("sec_a00001", "p1", "HF_TOKEN", "edge");
        assert_eq!(stale.last_used, None);
        s.put_project_secret_keep_last_used(&stale).unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            Some("2026-12-24T00:00:00Z".into())
        );
        // Replacing the value (plain put, stamp None) clears it.
        s.put_project_secret(&stale).unwrap();
        assert_eq!(
            s.project_secret("p1", "sec_a00001")
                .unwrap()
                .unwrap()
                .last_used,
            None
        );
    }
}
