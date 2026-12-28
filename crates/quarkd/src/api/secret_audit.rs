//! Recording who changed a secret, after the change succeeded.
//!
//! The record goes to the private `secret_audit` table only — never an
//! event, export or log. A failed or refused change writes no row. When
//! the write itself fails, the change still stands and the failure is
//! logged with the kind and the Project or account id only.

use axum::Extension;

use super::{db, AppState};
use crate::person::{Person, Provenance};
use crate::store::SecretChangeRecord;

/// The person and provenance a handler reads from the request
/// extensions. Absence of a [`Person`] means Quark does not know who
/// the change was made by.
pub(super) struct AuditCall {
    pub person: Option<Person>,
    pub access: Option<crate::pairing::Access>,
}

impl AuditCall {
    pub fn record(
        &self,
        kind: &'static str,
        action: &'static str,
        secret_name: String,
        project_id: Option<String>,
    ) -> SecretChangeRecord {
        SecretChangeRecord {
            project_id,
            kind,
            action,
            secret_name,
            person: self.person.clone(),
            provenance: self
                .access
                .as_ref()
                .map(|a| Provenance::Device(a.device.clone()))
                .unwrap_or(Provenance::Unknown),
        }
    }

    /// Records a removal that was asked for and did not happen, then
    /// the caller returns the error as before.
    pub async fn record_failed(
        &self,
        state: &AppState,
        kind: &'static str,
        secret_name: String,
        project_id: Option<String>,
    ) {
        self.record_after(
            state,
            self.record(kind, "delete_failed", secret_name, project_id),
        )
        .await;
    }

    /// Writes the record right after the change succeeded. A failure
    /// here never undoes the change.
    pub async fn record_after(&self, state: &AppState, record: SecretChangeRecord) {
        let kind = record.kind;
        let project = record.project_id.clone();
        if let Err(e) = db(state, move |s| s.record_secret_change(&record)).await {
            tracing::error!(
                kind,
                project = project.as_deref().unwrap_or(""),
                error = ?e,
                "could not record who changed a secret"
            );
        }
    }
}

impl AuditCall {
    pub fn new(
        person: Option<Extension<Person>>,
        access: Option<Extension<crate::pairing::Access>>,
    ) -> Self {
        Self {
            person: person.map(|Extension(p)| p),
            access: access.map(|Extension(a)| a),
        }
    }
}
