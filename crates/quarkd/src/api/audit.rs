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
/// the change was made by, unless `declared` names the declared
/// person of a Quark without sign-in.
///
/// `declared` is set only by [`AuditCall::for_request`], for a call
/// a caller made. Quark's own background work builds with
/// [`AuditCall::new`] and keeps it `None`, so it is never written
/// as the declared person.
#[derive(Clone)]
pub(crate) struct AuditCall {
    pub person: Option<Person>,
    pub access: Option<crate::pairing::Access>,
    pub declared: Option<Person>,
}

impl AuditCall {
    /// The declared person to fall back to for accountability: the
    /// declared person, or a person the request carried that was
    /// not proven. A proven person is `asked`, never this.
    fn declared_candidate(&self) -> Option<Person> {
        self.declared
            .clone()
            .or_else(|| self.person.clone().filter(|p| !p.is_proven()))
    }

    /// The accountable person for this call, by the same rule as
    /// Projects and tasks: a proven person who asked, else the
    /// Project's owner, else the declared person, else not known.
    fn accountable_for(
        &self,
        owner: Option<&crate::store::ProjectOwner>,
    ) -> crate::store::Accountable {
        let asked = self.person.as_ref().filter(|p| p.is_proven());
        crate::store::attribution::accountable_audit(&crate::store::attribution::accountable_for(
            asked,
            owner,
            self.declared_candidate().as_ref(),
        ))
    }

    /// Sets the actor from the call: a verified person, keeping a
    /// paired device's id beside them; else a paired device on its
    /// own, as a device (Quark knows it was that device); else the
    /// declared person, when the call had neither a person nor a
    /// device; else unknown. The declared person is an accountable
    /// fallback, not a device's stand-in.
    pub(crate) fn actor(&self, entry: AuditEntry) -> AuditEntry {
        if let Some(person) = &self.person {
            let device = self.access.as_ref().map(|a| a.device.clone());
            return entry.by_person(person.clone(), device);
        }
        if let Some(a) = &self.access {
            return entry.by_device(a.device.clone());
        }
        if let Some(declared) = &self.declared {
            return entry.by_person(declared.clone(), None);
        }
        let mut entry = entry;
        entry.actor_kind = crate::store::AuditActorKind::Unknown;
        entry
    }

    /// Sets the actor, then the accountable person when a proven
    /// person asked; otherwise the declared person is carried on
    /// the entry, for the writer's owner-then-declared fallback.
    pub(crate) fn apply_actor(&self, entry: AuditEntry) -> AuditEntry {
        let mut entry = self.actor(entry);
        if let Some(person) = self.person.as_ref().filter(|p| p.is_proven()) {
            entry = entry.asked_by(person.clone());
        } else {
            entry.declared = self.declared_candidate();
        }
        entry
    }
}

impl AuditCall {
    /// Builds the entry for a secret change. The old `kind` + `action`
    /// pair is mapped to the plain verb plus a result: `deleted`
    /// becomes `secret.delete` with result `done`, `delete_failed`
    /// becomes the same action with result `failed`, and
    /// `delete_requested` with result `requested`. The actor is a
    /// verified person, else a paired device, else the declared
    /// person. The accountable person is a proven person who
    /// asked; otherwise
    /// the writer falls back to the Project's owner, then to the
    /// declared person carried on the entry, then to not known.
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
        // The owner is not known here, so the writer decides owner,
        // then declared, then not known.
        self.apply_actor(entry)
    }

    /// [`AuditCall::record`], but with a Project owner captured before
    /// the Project (and its owner row) was deleted: the writer's
    /// fallback would find no owner then, so the snapshot is passed
    /// explicitly. A proven person who asked still wins; else the
    /// owner, then the declared person, then not known.
    pub fn record_with_owner(
        &self,
        kind: &'static str,
        action: &'static str,
        secret_name: String,
        project_id: Option<String>,
        owner: Option<crate::store::ProjectOwner>,
    ) -> AuditEntry {
        let mut entry = self.record(kind, action, secret_name, project_id);
        if entry.accountable.is_none() {
            entry.accountable = Some(self.accountable_for(owner.as_ref()));
        }
        entry
    }

    /// The `project.delete` entry for `project_id`, with the given
    /// result. The actor is whoever deleted it, the declared person
    /// included; the accountable person is explicit: the proven
    /// person who asked, else the owner, else the declared person,
    /// else nobody known. The `before_*` columns hold the owner,
    /// the `after_*` columns stay empty, and only ids are written:
    /// never the Project's name or a claimed identity. For `done`
    /// the owner is the one read inside the deletion transaction;
    /// for `failed` it may be the one read at the start of the
    /// request.
    pub fn project_delete(
        &self,
        project_id: String,
        result: AuditResult,
        owner: Option<&crate::store::ProjectOwner>,
    ) -> AuditEntry {
        let mut entry = AuditEntry::new("project.delete", "project", project_id.clone())
            .with_project(project_id)
            .with_result(result);
        entry = self.actor(entry);
        if let Some(person) = self.person.as_ref().filter(|p| p.is_proven()) {
            entry = entry.asked_by(person.clone());
        } else {
            entry.accountable = Some(self.accountable_for(owner));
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
    /// For Quark's own background work: no caller, so no declared
    /// person is ever named.
    pub fn new(
        person: Option<Extension<Person>>,
        access: Option<Extension<crate::pairing::Access>>,
    ) -> Self {
        Self {
            person: person.map(|Extension(p)| p),
            access: access.map(|Extension(a)| a),
            declared: None,
        }
    }

    /// For a call a caller made, through the router. When the
    /// request carries no person, the declared person is resolved
    /// from the store — `local_person()` itself returns `None`
    /// where a gate verifies people (Quark Cloud, OIDC, a signed
    /// gateway note, `TrustGateway`), so those stay unknown. A
    /// failed resolution leaves the call unknown rather than
    /// failing the change itself.
    pub async fn for_request(
        state: &AppState,
        person: Option<Extension<Person>>,
        access: Option<Extension<crate::pairing::Access>>,
    ) -> Self {
        let person = person.map(|Extension(p)| p);
        let mut call = Self {
            person,
            access: access.map(|Extension(a)| a),
            declared: None,
        };
        if call.person.is_none() {
            call.declared = match db(state, |s| s.local_person()).await {
                Ok(declared) => declared,
                Err(e) => {
                    tracing::warn!(
                        error = ?e,
                        "could not resolve the declared person for an audit entry"
                    );
                    None
                }
            };
        }
        call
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
            declared: None,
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
            declared: None,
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
            declared: None,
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
            declared: None,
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

    fn declared_person() -> Person {
        Person::declared("urn:quark:instance:inst_1".into(), "rand_1".into())
    }

    fn write_record(
        store: &Store,
        audit: &AuditCall,
        project_id: Option<&str>,
    ) -> crate::store::AuditLogRow {
        let entry = audit.record(
            "project_secret",
            "changed",
            "sec_1".into(),
            project_id.map(str::to_owned),
        );
        store.record_audit(&entry).unwrap();
        store.audit_log_rows_for_tests().unwrap().pop().unwrap()
    }

    #[test]
    fn a_declared_person_is_actor_and_accountable_for_a_secret_change() {
        let (store, id) = store_with_project("DeclaredSecret");
        let audit = AuditCall {
            person: None,
            access: None,
            declared: Some(declared_person()),
        };
        let row = write_record(&store, &audit, Some(&id));
        assert_eq!(row.actor_kind, "person");
        assert_eq!(row.proof.as_deref(), Some("declared"));
        assert_eq!(row.name, None);
        assert_eq!(row.email, None);
        assert_eq!(row.accountable_source, "declared");
        assert_eq!(
            row.accountable_issuer.as_deref(),
            Some("urn:quark:instance:inst_1")
        );
        assert_eq!(row.accountable_subject.as_deref(), Some("rand_1"));
        assert_eq!(row.accountable_proof.as_deref(), Some("declared"));
    }

    #[test]
    fn an_owner_beats_the_declared_person_for_a_secret_change() {
        let (store, id) = store_with_project("OwnedSecret");
        store.set_project_owner(&id, &owner()).unwrap();
        let audit = AuditCall {
            person: None,
            access: None,
            declared: Some(declared_person()),
        };
        let row = write_record(&store, &audit, Some(&id));
        assert_eq!(row.actor_kind, "person");
        assert_eq!(row.proof.as_deref(), Some("declared"));
        assert_eq!(row.accountable_source, "owner");
        assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
    }

    #[test]
    fn record_with_owner_names_the_owner_else_the_declared_person() {
        let (store, id) = store_with_project("WithOwner");
        let audit = AuditCall {
            person: None,
            access: None,
            declared: Some(declared_person()),
        };
        // No owner: the declared person is accountable.
        let entry = audit.record_with_owner(
            "project_secret",
            "changed",
            "sec_1".into(),
            Some(id.clone()),
            None,
        );
        store.record_audit(&entry).unwrap();
        let row = store.audit_log_rows_for_tests().unwrap().pop().unwrap();
        assert_eq!(row.accountable_source, "declared");
        // An owner wins over the declared person.
        let entry = audit.record_with_owner(
            "project_secret",
            "changed",
            "sec_2".into(),
            Some(id.clone()),
            Some(owner()),
        );
        store.record_audit(&entry).unwrap();
        let row = store.audit_log_rows_for_tests().unwrap().pop().unwrap();
        assert_eq!(row.accountable_source, "owner");
        assert_eq!(row.accountable_subject.as_deref(), Some("usr_owner"));
    }

    #[test]
    fn deleting_a_project_names_the_declared_person_when_there_is_no_owner() {
        let (store, id) = store_with_project("UnownedDelete");
        let audit = AuditCall {
            person: None,
            access: None,
            declared: Some(declared_person()),
        };
        delete_audited(&store, &audit, &id);
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].actor_kind, "person");
        assert_eq!(rows[0].proof.as_deref(), Some("declared"));
        assert_eq!(rows[0].accountable_source, "declared");
        assert_eq!(rows[0].accountable_subject.as_deref(), Some("rand_1"));
    }

    #[test]
    fn deleting_a_project_names_the_owner_not_the_declared_person() {
        let (store, id) = store_with_project("OwnedDelete");
        store.set_project_owner(&id, &owner()).unwrap();
        let audit = AuditCall {
            person: None,
            access: None,
            declared: Some(declared_person()),
        };
        delete_audited(&store, &audit, &id);
        let rows = project_delete_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].actor_kind, "person");
        assert_eq!(rows[0].proof.as_deref(), Some("declared"));
        assert_eq!(rows[0].accountable_source, "owner");
        assert_eq!(rows[0].accountable_subject.as_deref(), Some("usr_owner"));
    }

    #[test]
    fn background_work_is_not_written_as_the_declared_person() {
        // A Quark without sign-in, but the entry is Quark's own
        // background work (`AuditCall::new`), not a call a caller
        // made: unknown actor, not known accountable.
        let (store, id) = store_with_project("Background");
        store.set_local_calls_are_declared("inst_1", true);
        let audit = AuditCall::new(None, None);
        let row = write_record(&store, &audit, Some(&id));
        assert_eq!(row.actor_kind, "unknown");
        assert!(!row.actor_known);
        assert_eq!(row.accountable_source, "not_known");
        assert_eq!(row.accountable_subject, None);
    }

    #[test]
    fn a_paired_device_stays_the_actor_not_the_declared_person() {
        let (store, id) = store_with_project("PairedDevice");
        // The pairing store is unused here: only the device id
        // matters for the actor.
        let pairing = std::sync::Arc::new(crate::pairing::Pairing::new(
            std::sync::Arc::new(Store::open_in_memory().unwrap()),
            std::net::SocketAddr::from(([127, 0, 0, 1], 7380)),
            None,
        ));
        let audit = AuditCall {
            person: None,
            access: Some(crate::pairing::Access::for_device(
                "dev_phone_1".into(),
                pairing,
            )),
            declared: Some(declared_person()),
        };
        let row = write_record(&store, &audit, Some(&id));
        assert_eq!(row.actor_kind, "device");
        assert_eq!(row.actor_device_id.as_deref(), Some("dev_phone_1"));
        assert_eq!(row.issuer, None);
        // Accountability is unchanged: no owner, so declared.
        assert_eq!(row.accountable_source, "declared");
    }

    #[test]
    fn a_proven_asker_is_still_asked_not_the_declared_person() {
        let (store, id) = store_with_project("ProvenAsker");
        let audit = AuditCall {
            person: Some(proven_person()),
            access: None,
            declared: Some(declared_person()),
        };
        let row = write_record(&store, &audit, Some(&id));
        assert_eq!(row.subject.as_deref(), Some("sub_deleter"));
        assert_eq!(row.accountable_source, "asked");
        assert_eq!(row.accountable_subject.as_deref(), Some("sub_deleter"));
    }
}
