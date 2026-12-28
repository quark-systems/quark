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
#[derive(Clone)]
pub(crate) struct AuditCall {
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

    /// The `project.delete` entry for `project_id`, with the given
    /// result. The actor is whoever deleted it; the accountable
    /// person is explicit: the proven person who asked, else the
    /// owner, else nobody known (a declared person is an actor but
    /// not proven, so does not make themselves accountable). The
    /// `before_*` columns hold the owner, the `after_*` columns stay
    /// empty, and only ids are written: never the Project's name or
    /// a claimed identity. For `done` the owner is the one read
    /// inside the deletion transaction; for `failed` it may be the
    /// one read at the start of the request.
    pub fn project_delete(
        &self,
        project_id: String,
        result: AuditResult,
        owner: Option<&crate::store::ProjectOwner>,
    ) -> AuditEntry {
        let mut entry = AuditEntry::new("project.delete", "project", project_id.clone())
            .with_project(project_id)
            .with_result(result);
        match &self.person {
            Some(person) => {
                let device = self.access.as_ref().map(|a| a.device.clone());
                entry = entry.by_person(person.clone(), device);
                if person.is_proven() {
                    entry = entry.asked_by(person.clone());
                }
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
        if entry.accountable.is_none() {
            entry.accountable = Some(match &owner {
                Some(owner) => crate::store::Accountable {
                    person: crate::store::AuditPerson::from_owner(owner),
                    source: crate::store::AccountableSource::Owner,
                },
                None => crate::store::Accountable {
                    person: crate::store::AuditPerson::default(),
                    source: crate::store::AccountableSource::NotKnown,
                },
            });
        }
        entry.owner_change = Some((owner.map(crate::store::TiePerson::of), None));
        entry
    }

    /// Records a Project deletion that stopped part way, then the
    /// caller returns the real error. Like [`AuditCall::record_after`]
    /// the write is best effort: a failure here is logged and never
    /// hides the error that stopped the deletion.
    pub async fn record_failed_project(
        &self,
        state: &AppState,
        project_id: String,
        owner: Option<crate::store::ProjectOwner>,
    ) {
        self.record_after(
            state,
            self.project_delete(project_id, AuditResult::Failed, owner.as_ref()),
        )
        .await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ProjectOwner, Store};

    fn store_with_project(name: &str) -> (Store, String) {
        let store = Store::open_in_memory().unwrap();
        let project = store
            .create_project(quark_systems::CreateProject {
                name: name.into(),
                ..Default::default()
            })
            .unwrap();
        (store, project.id)
    }

    fn owner() -> ProjectOwner {
        ProjectOwner::from_github(
            "https://cp.example",
            "usr_owner",
            Some("Owner Ada"),
            "42",
            "ownerada",
        )
    }

    fn proven_person() -> Person {
        Person::from_oidc(
            "https://id.example".into(),
            "sub_deleter".into(),
            Some("Deleter Dan".into()),
            Some("dan@example.com".into()),
        )
        .unwrap()
    }

    fn delete_audited(store: &Store, audit: &AuditCall, id: &str) {
        let audit = audit.clone();
        let id = id.to_string();
        store
            .delete_project_audited(&id.clone(), move |owner| {
                audit.project_delete(id.clone(), AuditResult::Done, owner)
            })
            .unwrap();
    }

    fn project_delete_rows(store: &Store) -> Vec<crate::store::AuditLogRow> {
        store
            .audit_log_rows_for_tests()
            .unwrap()
            .into_iter()
            .filter(|r| r.action == "project.delete")
            .collect()
    }

    #[test]
    fn a_proven_person_deleting_a_project_is_recorded_with_the_owner() {
        let (store, id) = store_with_project("DistinctiveProjectName");
        store.set_project_owner(&id, &owner()).unwrap();
        let audit = AuditCall {
            person: Some(proven_person()),
            access: None,
        };
        delete_audited(&store, &audit, &id);
        assert!(store.get_project(&id).is_err());
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.result, "done");
        assert_eq!(row.kind, "project");
        assert_eq!(row.target_id, id);
        assert_eq!(row.project_id.as_deref(), Some(id.as_str()));
        assert_eq!(row.actor_kind, "person");
        assert_eq!(row.subject.as_deref(), Some("sub_deleter"));
        assert_eq!(row.accountable_source, "asked");
        assert_eq!(row.accountable_subject.as_deref(), Some("sub_deleter"));
        assert_eq!(row.before_issuer.as_deref(), Some("https://cp.example"));
        assert_eq!(row.before_subject.as_deref(), Some("usr_owner"));
        assert_eq!(row.before_proof.as_deref(), Some("quark_cloud"));
        assert_eq!(row.after_subject, None);
        assert_eq!(row.after_issuer, None);
        assert_eq!(row.after_proof, None);
    }

    #[test]
    fn nobody_known_deleting_a_project_falls_back_to_the_owner() {
        let (store, id) = store_with_project("OwnedProject");
        store.set_project_owner(&id, &owner()).unwrap();
        let audit = AuditCall {
            person: None,
            access: None,
        };
        delete_audited(&store, &audit, &id);
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].actor_kind, "unknown");
        assert!(!rows[0].actor_known);
        assert_eq!(rows[0].accountable_source, "owner");
        assert_eq!(rows[0].accountable_subject.as_deref(), Some("usr_owner"));
        assert_eq!(rows[0].before_subject.as_deref(), Some("usr_owner"));
    }

    #[test]
    fn a_project_without_an_owner_records_nobody_known() {
        let (store, id) = store_with_project("UnownedProject");
        let audit = AuditCall {
            person: None,
            access: None,
        };
        delete_audited(&store, &audit, &id);
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].accountable_source, "not_known");
        assert_eq!(rows[0].accountable_subject, None);
        assert_eq!(rows[0].before_subject, None);
        assert_eq!(rows[0].before_issuer, None);
        assert_eq!(rows[0].before_proof, None);
    }

    #[test]
    fn a_declared_person_is_an_actor_but_never_the_accountable_one() {
        let (store, id) = store_with_project("ClaimedProjectName");
        store.set_project_owner(&id, &owner()).unwrap();
        let declared = Person {
            issuer: "urn:quark:instance:x".into(),
            subject: "rand_1".into(),
            name: Some("Claimed Carol".into()),
            email: Some("carol@claimed.example".into()),
            proof: crate::person::Proof::Declared,
        };
        let audit = AuditCall {
            person: Some(declared),
            access: None,
        };
        delete_audited(&store, &audit, &id);
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.actor_kind, "person");
        assert_eq!(row.proof.as_deref(), Some("declared"));
        // The accountable person is the owner, not the merely
        // claimed one.
        assert_eq!(row.accountable_source, "owner");
        assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
        assert_eq!(row.accountable_name.as_deref(), Some("Owner Ada"));
        // The accountable person is the owner, never the claimed
        // address; no column holds the Project's name, and the
        // before/after columns hold only issuer, subject and proof.
        assert_ne!(
            row.accountable_email.as_deref(),
            Some("carol@claimed.example")
        );
        assert!(!format!("{row:?}").contains("ClaimedProjectName"));
        assert_eq!(row.before_subject.as_deref(), Some("usr_owner"));
        assert_eq!(row.after_subject, None);
    }
}
