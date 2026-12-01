//! Which credentials are kept for accounts and Projects. The secrets are in
//! the Keychain ([`crate::credentials`]); these rows only say one is kept.

use rusqlite::{params, OptionalExtension};

use super::{Result, Store};

/// A kept credential, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRow {
    /// `account` or `project`.
    pub scope: String,
    /// The account or Project id.
    pub owner: String,
    /// `host-token`, `github-token`.
    pub kind: String,
    /// The secret's last few characters.
    pub hint: String,
    pub set_at: String,
}

fn row_from(r: &rusqlite::Row) -> rusqlite::Result<CredentialRow> {
    Ok(CredentialRow {
        scope: r.get(0)?,
        owner: r.get(1)?,
        kind: r.get(2)?,
        hint: r.get(3)?,
        set_at: r.get(4)?,
    })
}

const SELECT: &str = "SELECT scope, owner, kind, hint, set_at FROM credentials";

impl Store {
    /// Every kept credential.
    pub fn credentials(&self) -> Result<Vec<CredentialRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!("{SELECT} ORDER BY scope, owner, kind"))?;
            let rows = stmt.query_map([], row_from)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// `owner`'s credential of `kind`, when one is kept.
    pub fn credential(
        &self,
        scope: &str,
        owner: &str,
        kind: &str,
    ) -> Result<Option<CredentialRow>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT} WHERE scope = ?1 AND owner = ?2 AND kind = ?3"),
                params![scope, owner, kind],
                row_from,
            )
            .optional()?)
        })
    }

    /// Record that `row` is kept, replacing an earlier one.
    pub fn put_credential(&self, row: &CredentialRow) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT INTO credentials (scope, owner, kind, hint, set_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (scope, owner, kind) DO UPDATE SET hint = ?4, set_at = ?5",
                params![row.scope, row.owner, row.kind, row.hint, row.set_at],
            )?;
            Ok(())
        })
    }

    /// Forget `owner`'s credential of `kind`.
    pub fn delete_credential(&self, scope: &str, owner: &str, kind: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "DELETE FROM credentials WHERE scope = ?1 AND owner = ?2 AND kind = ?3",
                params![scope, owner, kind],
            )?;
            Ok(())
        })
    }
}
