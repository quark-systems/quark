//! Private records of who changed a secret. Nothing reads this table
//! except tests: no route, event, export, log line or telemetry. Rows
//! survive the deletion of their Project or account (no foreign keys),
//! and never hold a token or a secret value.

use rusqlite::{params, Transaction};

use super::{Result, Store};
use crate::person::{Person, Provenance};

/// One secret change, as recorded after it succeeded.
#[derive(Debug, Clone)]
pub struct SecretChangeRecord {
    pub project_id: Option<String>,
    /// `project_secret`, `project_credential`, `account_key`,
    /// `account_host_token` or `classifier_key`.
    pub kind: &'static str,
    /// One of: `created`, `replaced`, `changed` (settings only, no new
    /// value), `hosts_changed` (settings only, and where the secret may
    /// be sent changed), `set` (prior existence could not be known),
    /// `deleted`, `delete_requested` (a removal put off until work
    /// finishes), or `delete_failed` (a removal was asked for and the
    /// value could not be removed).
    pub action: &'static str,
    /// The secret's id, credential kind, classifier service, or the
    /// account id for account kinds.
    pub secret_name: String,
    pub person: Option<Person>,
    pub provenance: Provenance,
}

impl SecretChangeRecord {
    pub(crate) fn insert(&self, tx: &Transaction) -> Result<()> {
        tx.execute(
            "INSERT INTO secret_audit \
             (ts, project_id, kind, action, secret_name, person_known, \
              issuer, subject, name, email, proof, provenance_kind, provenance_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                crate::now_rfc3339(),
                self.project_id,
                self.kind,
                self.action,
                self.secret_name,
                self.person.is_some() as i64,
                self.person.as_ref().map(|p| p.issuer.as_str()),
                self.person.as_ref().map(|p| p.subject.as_str()),
                self.person.as_ref().and_then(|p| p.name.as_deref()),
                self.person.as_ref().and_then(|p| p.email.as_deref()),
                self.person.as_ref().map(|p| p.proof.as_str()),
                self.provenance.kind(),
                self.provenance.id(),
            ],
        )?;
        Ok(())
    }
}

/// A recorded row, for tests only. No route or other code reads these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretAuditRow {
    pub project_id: Option<String>,
    pub kind: String,
    pub action: String,
    pub secret_name: String,
    pub person_known: bool,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
    pub provenance_kind: String,
    pub provenance_id: Option<String>,
}

impl Store {
    /// Records one secret change in its own transaction, publishing no
    /// event. Used where the secret lives outside the database; the
    /// caller records right after the change succeeds and logs (kind
    /// and Project or account id only) if this fails.
    pub fn record_secret_change(&self, record: &SecretChangeRecord) -> Result<()> {
        self.write(|tx, _| record.insert(tx))
    }

    /// Every recorded row, oldest first. A test helper only: this table
    /// has no supported reader, so do not build a feature on this name.
    pub fn secret_audit_rows_for_tests(&self) -> Result<Vec<SecretAuditRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT project_id, kind, action, secret_name, person_known, \
                 issuer, subject, name, email, proof, provenance_kind, provenance_id \
                 FROM secret_audit ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(SecretAuditRow {
                    project_id: r.get(0)?,
                    kind: r.get(1)?,
                    action: r.get(2)?,
                    secret_name: r.get(3)?,
                    person_known: r.get::<_, i64>(4)? != 0,
                    issuer: r.get(5)?,
                    subject: r.get(6)?,
                    name: r.get(7)?,
                    email: r.get(8)?,
                    proof: r.get(9)?,
                    provenance_kind: r.get(10)?,
                    provenance_id: r.get(11)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }
}
