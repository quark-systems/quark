//! The cloud account each Project's agents use (`project_cloud_accounts`):
//! one of its owner's org's accounts on Quark Cloud.

use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

impl Store {
    /// The cloud account the Project's agents use, if one is chosen.
    pub fn project_cloud_account(&self, project_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT account_id FROM project_cloud_accounts WHERE project_id = ?1",
                [project_id],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// The AWS region the Project chose for its account; `None` takes the
    /// account's default.
    pub fn project_cloud_region(&self, project_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT region FROM project_cloud_accounts WHERE project_id = ?1",
                [project_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
        })
    }

    /// Sets the region of the Project's chosen account (`None`: its
    /// default). No account chosen: nothing to set.
    pub fn set_project_cloud_region(&self, project_id: &str, region: Option<&str>) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE project_cloud_accounts SET region = ?2, updated_at = ?3 WHERE project_id = ?1",
                params![project_id, region, now_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Chooses the Project's cloud account; `None` takes it away. Another
    /// account starts from its own default region.
    pub fn set_project_cloud_account(&self, project_id: &str, account: Option<&str>) -> Result<()> {
        self.write(|tx, _| {
            match account {
                Some(a) => tx.execute(
                    "INSERT INTO project_cloud_accounts (project_id, account_id, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT (project_id) DO UPDATE SET account_id = ?2, updated_at = ?3,
                       region = CASE WHEN account_id = ?2 THEN region END",
                    params![project_id, a, now_rfc3339()],
                )?,
                None => tx.execute(
                    "DELETE FROM project_cloud_accounts WHERE project_id = ?1",
                    [project_id],
                )?,
            };
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::store::Store;

    #[test]
    fn a_project_chooses_one_cloud_account() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.project_cloud_account("p1").unwrap(), None);
        s.set_project_cloud_account("p1", Some("aws_1")).unwrap();
        s.set_project_cloud_account("p1", Some("aws_2")).unwrap();
        assert_eq!(
            s.project_cloud_account("p1").unwrap().as_deref(),
            Some("aws_2")
        );
        s.set_project_cloud_region("p1", Some("eu-west-1")).unwrap();
        assert_eq!(
            s.project_cloud_region("p1").unwrap().as_deref(),
            Some("eu-west-1")
        );
        s.set_project_cloud_account("p1", Some("aws_2")).unwrap();
        assert_eq!(
            s.project_cloud_region("p1").unwrap().as_deref(),
            Some("eu-west-1"),
            "same account keeps it"
        );
        s.set_project_cloud_account("p1", Some("aws_3")).unwrap();
        assert_eq!(
            s.project_cloud_region("p1").unwrap(),
            None,
            "another account starts from its default"
        );
        s.set_project_cloud_account("p1", None).unwrap();
        assert_eq!(s.project_cloud_account("p1").unwrap(), None);
        assert_eq!(s.project_cloud_region("p1").unwrap(), None);
    }
}
