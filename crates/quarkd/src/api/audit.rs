//! Recording who changed a secret, after the change succeeded.
//!
//! The record goes to the private `audit_log` table only — never an
//! event, export or log. A failed or refused change writes no row,
//! except a deletion that was asked for and did not happen, which is
//! recorded with result `failed`. When the write itself fails, the
//! change still stands and the failure is logged with the action,
//! target and Project or account id only. A failed audit write leaves
//! no hole in `seq`: only a deleted row does.

use axum::Extension;

use super::{db, AppState};
use crate::person::Person;
use crate::store::{AuditEntry, AuditResult};

/// The person and provenance a handler reads from the request
/// extensions. Absence of a [`Person`] means Quark does not know who
/// the change was made by.
pub(super) struct AuditCall {
    pub person: Option<Person>,
    pub access: Option<crate::pairing::Access>,
}

impl AuditCall {
    /// Builds the entry for a secret change. The old `kind` + `action`
    /// pair is mapped to the plain verb plus a result: `deleted`
    /// becomes `secret.delete` with result `done`, `delete_failed`
    /// becomes the same action with result `failed`, and
    /// `delete_requested` with result `requested`. The accountable
    /// person is the person who asked (including a declared person);
    /// when no person is present the writer falls back to the
    /// Project's owner.
    pub fn record(
        &self,
        kind: &'static str,
        action: &'static str,
        secret_name: String,
        project_id: Option<String>,
    ) -> AuditEntry {
        let (domain, verb, result) = match (kind, action) {
            ("project_secret", a) | ("project_credential", a) => {
                let domain = if kind == "project_secret" {
                    "secret"
                } else {
                    "credential"
                };
                (domain, map_verb(a), map_result(a))
            }
            (k, a) => (k, map_verb(a), map_result(a)),
        };
        let mut entry =
            AuditEntry::new(format!("{domain}.{verb}"), kind, secret_name).with_result(result);
        entry.project_id = project_id;
        match &self.person {
            Some(person) => {
                let device = self.access.as_ref().map(|a| a.device.clone());
                entry = entry.by_person(person.clone(), device);
                entry = entry.asked_by(person.clone());
            }
            None => match &self.access {
                Some(a) => {
                    entry = entry.by_device(a.device.clone());
                }
                None => {
                    entry.actor_kind = crate::store::AuditActorKind::Unknown;
                }
            },
        }
        entry
    }

    /// [`AuditCall::record`], but with a Project owner captured before
    /// the Project (and its owner row) was deleted: the writer's
    /// fallback would find no owner then, so the snapshot is passed
    /// explicitly. A person who asked still wins.
    pub fn record_with_owner(
        &self,
        kind: &'static str,
        action: &'static str,
        secret_name: String,
        project_id: Option<String>,
        owner: Option<crate::store::ProjectOwner>,
    ) -> AuditEntry {
        let mut entry = self.record(kind, action, secret_name, project_id);
        if self.person.is_none() {
            if let Some(owner) = owner {
                entry.accountable = Some(crate::store::Accountable {
                    person: crate::store::AuditPerson::from_owner(&owner),
                    source: crate::store::AccountableSource::Owner,
                });
            }
        }
        entry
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

    /// [`AuditCall::record_failed`], but with a Project owner captured
    /// before the Project was deleted, so the entry still names the
    /// accountable person when no person asked.
    pub async fn record_failed_with_owner(
        &self,
        state: &AppState,
        kind: &'static str,
        secret_name: String,
        project_id: Option<String>,
        owner: Option<crate::store::ProjectOwner>,
    ) {
        self.record_after(
            state,
            self.record_with_owner(kind, "delete_failed", secret_name, project_id, owner),
        )
        .await;
    }

    /// Writes the record right after the change succeeded. A failure
    /// here never undoes the change.
    pub async fn record_after(&self, state: &AppState, entry: AuditEntry) {
        let action = entry.action.clone();
        let target_kind = entry.target_kind.clone();
        let target = entry.target_id.clone();
        let project = entry.project_id.clone();
        if let Err(e) = db(state, move |s| s.record_audit(&entry)).await {
            tracing::error!(
                action,
                target_kind,
                target,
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

fn map_verb(action: &str) -> &str {
    match action {
        "created" => "create",
        "replaced" => "replace",
        "changed" => "change",
        "hosts_changed" => "change_hosts",
        "set" => "set",
        "deleted" | "delete_failed" | "delete_requested" => "delete",
        other => other,
    }
}

fn map_result(action: &str) -> AuditResult {
    match action {
        "delete_failed" => AuditResult::Failed,
        "delete_requested" => AuditResult::Requested,
        _ => AuditResult::Done,
    }
}
