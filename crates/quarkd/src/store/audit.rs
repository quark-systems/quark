//! Private audit entries: who did what, and who is accountable.
//!
//! Nothing reads this table except tests in this step: no route, event,
//! export, log line or telemetry. Rows survive the deletion of their
//! Project or account (no foreign keys), and never hold a token or a
//! secret value. See `docs/engine/audit-log.md`.
//!
//! The actor and the accountable person use one shape — issuer, subject,
//! name, email, proof — the same snapshot a [`crate::person::Person`]
//! carries, without any token. A person with proof `declared` is
//! written as such and is never proven. An owner's issuer and proof
//! are carried from the owner record, and are null when the record
//! has none; they are never guessed.

use rusqlite::{params, OptionalExtension, Transaction};

use super::{Result, Store};
use crate::person::Person;

/// One person, as recorded: the identity fields only, never a token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditPerson {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
}

impl AuditPerson {
    pub fn from_person(person: &Person) -> Self {
        Self {
            issuer: Some(person.issuer.clone()),
            subject: Some(person.subject.clone()),
            name: person.name.clone(),
            email: person.email.clone(),
            proof: Some(person.proof.as_str().to_owned()),
        }
    }

    /// A Project owner: issuer and proof from the record, null when
    /// the record has none (never guessed); the subject is the
    /// owner's id. Email is the contact address when there is one,
    /// else the address the owner has now.
    pub fn from_owner(owner: &super::ProjectOwner) -> Self {
        Self {
            issuer: (!owner.issuer.is_empty()).then(|| owner.issuer.clone()),
            subject: Some(owner.user_id.clone()),
            name: Some(owner.name.clone()),
            email: if !owner.contact_email.is_empty() {
                Some(owner.contact_email.clone())
            } else if !owner.email.is_empty() {
                Some(owner.email.clone())
            } else {
                None
            },
            proof: (!owner.proof.is_empty()).then(|| owner.proof.clone()),
        }
    }
}

/// Who a target was tied to, for the `owner.change` and
/// `project.delete` before/after columns: issuer, subject and proof
/// only, no name or email. An empty issuer or proof becomes null,
/// never a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiePerson {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub proof: Option<String>,
}

impl TiePerson {
    pub fn of(owner: &super::ProjectOwner) -> Self {
        Self {
            issuer: (!owner.issuer.is_empty()).then(|| owner.issuer.clone()),
            subject: Some(owner.user_id.clone()),
            proof: (!owner.proof.is_empty()).then(|| owner.proof.clone()),
        }
    }
}

/// Why this person is accountable for the entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountableSource {
    /// The person who asked for the action.
    Asked,
    /// The Project's owner, because no asker was given.
    Owner,
    /// No accountable person could be worked out.
    NotKnown,
    /// Rows taken over from `secret_audit`: never recorded.
    NotRecorded,
}

impl AccountableSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::Owner => "owner",
            Self::NotKnown => "not_known",
            Self::NotRecorded => "not_recorded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "asked" => Self::Asked,
            "owner" => Self::Owner,
            "not_known" => Self::NotKnown,
            "not_recorded" => Self::NotRecorded,
            _ => return None,
        })
    }
}

/// The accountable person and why they are accountable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accountable {
    pub person: AuditPerson,
    pub source: AccountableSource,
}

impl Accountable {
    pub fn asked(person: Person) -> Self {
        Self {
            person: AuditPerson::from_person(&person),
            source: AccountableSource::Asked,
        }
    }
}

/// How an action went. The action name is the plain verb for what was
/// tried; the result carries the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditResult {
    Done,
    Failed,
    Refused,
    /// Put off until work finishes.
    Requested,
}

impl AuditResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Refused => "refused",
            Self::Requested => "requested",
        }
    }
}

/// Who acted, as far as Quark can prove it. Written as the same
/// strings in the docs; an enum, not free text, so a typing mistake
/// cannot stay in the log for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditActorKind {
    Person,
    Device,
    Coordinator,
    Worker,
    AutomaticRule,
    IssueTracker,
    Quark,
    Unknown,
}

impl AuditActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Device => "device",
            Self::Coordinator => "coordinator",
            Self::Worker => "worker",
            Self::AutomaticRule => "automatic_rule",
            Self::IssueTracker => "issue_tracker",
            Self::Quark => "quark",
            Self::Unknown => "unknown",
        }
    }
}

/// One audit entry, ready to insert. `accountable: None` asks the writer
/// to fall back to the Project's owner (when a `project_id` is present);
/// an explicit `Accountable` — including `NotKnown` — is kept as given.
#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub project_id: Option<String>,
    pub action: String,
    pub result: AuditResult,
    pub target_kind: String,
    pub target_id: String,
    pub actor_kind: AuditActorKind,
    pub actor: AuditPerson,
    pub actor_device_id: Option<String>,
    pub actor_id: Option<String>,
    pub accountable: Option<Accountable>,
    /// For `owner.change` and `project.delete`: who the target was
    /// tied to before and after (each `None` when there was no such
    /// owner). `project.delete` sets only the before side: the owner
    /// the Project had, with the after side empty. Null for every
    /// other action.
    pub owner_change: Option<(Option<TiePerson>, Option<TiePerson>)>,
    /// How many attempts one refusal entry stands for; `None` for every
    /// other entry. See migration 0095.
    pub count: Option<i64>,
}

impl AuditEntry {
    pub fn new(
        action: impl Into<String>,
        target_kind: impl Into<String>,
        target_id: impl Into<String>,
    ) -> Self {
        Self {
            project_id: None,
            action: action.into(),
            result: AuditResult::Done,
            target_kind: target_kind.into(),
            target_id: target_id.into(),
            actor_kind: AuditActorKind::Unknown,
            actor: AuditPerson::default(),
            actor_device_id: None,
            actor_id: None,
            accountable: None,
            owner_change: None,
            count: None,
        }
    }

    /// A proven or declared person acted, optionally through a paired
    /// device. The device id is kept beside the person.
    pub fn by_person(mut self, person: Person, device_id: Option<String>) -> Self {
        self.actor_kind = AuditActorKind::Person;
        self.actor = AuditPerson::from_person(&person);
        self.actor_device_id = device_id;
        self
    }

    /// A paired device acted, with no person tied to it.
    pub fn by_device(mut self, device_id: impl Into<String>) -> Self {
        self.actor_kind = AuditActorKind::Device;
        self.actor_device_id = Some(device_id.into());
        self
    }

    /// An actor Quark can name only by kind and id: a coordinator, a
    /// worker, an automatic rule, an issue tracker, or Quark itself.
    pub fn by_id(mut self, kind: AuditActorKind, id: Option<String>) -> Self {
        self.actor_kind = kind;
        self.actor_id = id;
        self
    }

    pub fn with_result(mut self, result: AuditResult) -> Self {
        self.result = result;
        self
    }

    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// The accountable person is the person who asked.
    pub fn asked_by(mut self, person: Person) -> Self {
        self.accountable = Some(Accountable::asked(person));
        self
    }

    /// How many attempts this (refusal) entry stands for.
    pub fn with_count(mut self, count: i64) -> Self {
        self.count = Some(count);
        self
    }
}

impl AuditEntry {
    fn insert(&self, tx: &Transaction) -> Result<()> {
        let accountable = match &self.accountable {
            Some(a) => a.clone(),
            None => self.resolve_accountable(tx)?,
        };
        let (before_issuer, before_subject, before_proof, after_issuer, after_subject, after_proof) =
            match &self.owner_change {
                Some((before, after)) => (
                    before.as_ref().and_then(|p| p.issuer.clone()),
                    before.as_ref().and_then(|p| p.subject.clone()),
                    before.as_ref().and_then(|p| p.proof.clone()),
                    after.as_ref().and_then(|p| p.issuer.clone()),
                    after.as_ref().and_then(|p| p.subject.clone()),
                    after.as_ref().and_then(|p| p.proof.clone()),
                ),
                None => (None, None, None, None, None, None),
            };
        tx.execute(
            "INSERT INTO audit_log \
             (format_version, id, ts, project_id, action, result, target_kind, target_id, \
              actor_kind, actor_issuer, actor_subject, actor_name, actor_email, actor_proof, \
              actor_device_id, actor_id, \
              accountable_issuer, accountable_subject, accountable_name, accountable_email, \
              accountable_proof, accountable_source, \
              before_issuer, before_subject, before_proof, \
              after_issuer, after_subject, after_proof, count) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                     ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
            params![
                1_i64,
                uuid::Uuid::now_v7().to_string(),
                crate::now_rfc3339(),
                self.project_id,
                self.action,
                self.result.as_str(),
                self.target_kind,
                self.target_id,
                self.actor_kind.as_str(),
                self.actor.issuer,
                self.actor.subject,
                self.actor.name,
                self.actor.email,
                self.actor.proof,
                self.actor_device_id,
                self.actor_id,
                accountable.person.issuer,
                accountable.person.subject,
                accountable.person.name,
                accountable.person.email,
                accountable.person.proof,
                accountable.source.as_str(),
                before_issuer,
                before_subject,
                before_proof,
                after_issuer,
                after_subject,
                after_proof,
                self.count,
            ],
        )?;
        Ok(())
    }

    /// Fallback only: the Project's owner, or not known. An explicit
    /// accountable person (even `NotKnown`) never reaches here.
    fn resolve_accountable(&self, tx: &Transaction) -> Result<Accountable> {
        let Some(project_id) = &self.project_id else {
            return Ok(Accountable {
                person: AuditPerson::default(),
                source: AccountableSource::NotKnown,
            });
        };
        let owner: Option<super::ProjectOwner> = tx
            .query_row(
                &format!("{} WHERE project_id = ?1", super::owners::OWNER_SELECT),
                [project_id],
                super::ProjectOwner::from_row,
            )
            .optional()?;
        match owner {
            Some(owner) => Ok(Accountable {
                person: AuditPerson::from_owner(&owner),
                source: AccountableSource::Owner,
            }),
            None => Ok(Accountable {
                person: AuditPerson::default(),
                source: AccountableSource::NotKnown,
            }),
        }
    }
}

/// Copies any `secret_audit` rows not yet in `audit_log`. Migration
/// 0093 backfills the rows present at upgrade time, but a rollback to
/// the schema-92 binary writes `secret_audit` again (the migration is
/// additive, so that binary still opens the database), and re-upgrade
/// would skip the one-time backfill. Running this on every open makes
/// the re-upgrade pick up the rollback rows too. The `backfill-<id>`
/// id marks what the migration already copied.
pub(super) fn reconcile_legacy_secret_audit(conn: &mut rusqlite::Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO audit_log \
         (format_version, id, ts, project_id, action, result, target_kind, target_id, \
          actor_kind, actor_issuer, actor_subject, actor_name, actor_email, actor_proof, \
          actor_device_id, actor_id, \
          accountable_issuer, accountable_subject, accountable_name, accountable_email, \
          accountable_proof, accountable_source) \
         SELECT 1, printf('backfill-%d', s.id), s.ts, s.project_id, \
             CASE s.kind WHEN 'project_secret' THEN 'secret' \
                         WHEN 'project_credential' THEN 'credential' ELSE s.kind END \
             || '.' || CASE s.action WHEN 'created' THEN 'create' \
                                     WHEN 'replaced' THEN 'replace' \
                                     WHEN 'changed' THEN 'change' \
                                     WHEN 'hosts_changed' THEN 'change_hosts' \
                                     WHEN 'set' THEN 'set' \
                                     WHEN 'deleted' THEN 'delete' \
                                     WHEN 'delete_failed' THEN 'delete' \
                                     WHEN 'delete_requested' THEN 'delete' \
                                     ELSE s.action END, \
             CASE s.action WHEN 'delete_failed' THEN 'failed' \
                           WHEN 'delete_requested' THEN 'requested' ELSE 'done' END, \
             s.kind, s.secret_name, \
             CASE WHEN s.person_known = 1 THEN 'person' \
                  WHEN s.provenance_kind = 'device' THEN 'device' ELSE 'unknown' END, \
             CASE WHEN s.person_known = 1 THEN s.issuer END, \
             CASE WHEN s.person_known = 1 THEN s.subject END, \
             CASE WHEN s.person_known = 1 THEN s.name END, \
             CASE WHEN s.person_known = 1 THEN s.email END, \
             CASE WHEN s.person_known = 1 THEN s.proof END, \
             CASE WHEN s.provenance_kind = 'device' THEN s.provenance_id END, \
             NULL, NULL, NULL, NULL, NULL, NULL, 'not_recorded' \
         FROM secret_audit s \
         WHERE NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.id = printf('backfill-%d', s.id))",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

/// One recorded row, for tests only. The table has no supported reader
/// yet, so do not build a feature on this name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLogRow {
    pub seq: i64,
    pub id: String,
    pub format_version: i64,
    pub ts: String,
    pub project_id: Option<String>,
    pub kind: String,
    pub action: String,
    pub result: String,
    pub target_id: String,
    pub actor_kind: String,
    pub actor_known: bool,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
    pub actor_device_id: Option<String>,
    pub actor_id: Option<String>,
    pub accountable_issuer: Option<String>,
    pub accountable_subject: Option<String>,
    pub accountable_name: Option<String>,
    pub accountable_email: Option<String>,
    pub accountable_proof: Option<String>,
    pub accountable_source: String,
    pub before_issuer: Option<String>,
    pub before_subject: Option<String>,
    pub before_proof: Option<String>,
    pub after_issuer: Option<String>,
    pub after_subject: Option<String>,
    pub after_proof: Option<String>,
    pub count: Option<i64>,
}

impl Store {
    /// Records one entry in its own transaction, publishing no event.
    /// Used where the change lives outside the database; the caller
    /// records right after the change succeeds and logs (action, target
    /// and Project only) if this fails.
    pub fn record_audit(&self, entry: &AuditEntry) -> Result<()> {
        self.write(|tx, _| entry.insert(tx))
    }

    /// Records one entry in an existing transaction, so it commits or
    /// rolls back with the change it describes.
    pub fn record_audit_in_tx(tx: &Transaction, entry: &AuditEntry) -> Result<()> {
        entry.insert(tx)
    }

    /// Records (or refreshes) when one way in was last seen, for the
    /// sign-in throttle. Only issuer, subject, proof and time: no name,
    /// email, token or value.
    pub fn upsert_audit_last_seen(
        &self,
        issuer: &str,
        subject: &str,
        proof: &str,
        last_seen: &str,
    ) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "INSERT INTO audit_last_seen (issuer, subject, proof, last_seen) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(issuer, subject, proof) DO UPDATE \
                 SET last_seen = MAX(last_seen, excluded.last_seen)",
                params![issuer, subject, proof, last_seen],
            )?;
            Ok(())
        })
    }

    /// Last-seen rows, newest first, at most `limit`, dropping rows
    /// older than `cutoff` (RFC3339) in the same write. Used to seed
    /// the in-memory sign-in tracker on start.
    pub fn audit_last_seen_rows(
        &self,
        cutoff: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String, String)>> {
        self.write(|tx, _| {
            tx.execute(
                "DELETE FROM audit_last_seen WHERE last_seen < ?1",
                params![cutoff],
            )?;
            let mut stmt = tx.prepare(
                "SELECT issuer, subject, proof, last_seen FROM audit_last_seen \
                 WHERE last_seen >= ?1 ORDER BY last_seen DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![cutoff, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    /// Removes last-seen rows older than `cutoff` (RFC3339).
    pub fn prune_audit_last_seen(&self, cutoff: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "DELETE FROM audit_last_seen WHERE last_seen < ?1",
                params![cutoff],
            )?;
            Ok(())
        })
    }

    /// Every recorded row, oldest first. A test helper only.
    pub fn audit_log_rows_for_tests(&self) -> Result<Vec<AuditLogRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT seq, id, format_version, ts, project_id, target_kind, action, result, \
                 target_id, actor_kind, actor_issuer, actor_subject, actor_name, actor_email, \
                 actor_proof, actor_device_id, actor_id, accountable_issuer, \
                 accountable_subject, accountable_name, accountable_email, accountable_proof, \
                 accountable_source, before_issuer, before_subject, before_proof, \
                 after_issuer, after_subject, after_proof, count FROM audit_log ORDER BY seq",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(AuditLogRow {
                    seq: r.get(0)?,
                    id: r.get(1)?,
                    format_version: r.get(2)?,
                    ts: r.get(3)?,
                    project_id: r.get(4)?,
                    kind: r.get(5)?,
                    action: r.get(6)?,
                    result: r.get(7)?,
                    target_id: r.get(8)?,
                    actor_kind: r.get(9)?,
                    actor_known: r.get::<_, Option<String>>(10)?.is_some()
                        || r.get::<_, Option<String>>(11)?.is_some()
                        || r.get::<_, Option<String>>(15)?.is_some()
                        || r.get::<_, Option<String>>(16)?.is_some(),
                    issuer: r.get(10)?,
                    subject: r.get(11)?,
                    name: r.get(12)?,
                    email: r.get(13)?,
                    proof: r.get(14)?,
                    actor_device_id: r.get(15)?,
                    actor_id: r.get(16)?,
                    accountable_issuer: r.get(17)?,
                    accountable_subject: r.get(18)?,
                    accountable_name: r.get(19)?,
                    accountable_email: r.get(20)?,
                    accountable_proof: r.get(21)?,
                    accountable_source: r.get(22)?,
                    before_issuer: r.get(23)?,
                    before_subject: r.get(24)?,
                    before_proof: r.get(25)?,
                    after_issuer: r.get(26)?,
                    after_subject: r.get(27)?,
                    after_proof: r.get(28)?,
                    count: r.get(29)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person() -> Person {
        Person::from_oidc(
            "https://id.example".into(),
            "sub_1".into(),
            Some("Ada".into()),
            Some("ada@example.com".into()),
        )
        .unwrap()
    }

    #[test]
    fn a_rolled_back_insert_leaves_no_hole_in_seq() {
        let store = Store::open_in_memory().unwrap();
        store
            .record_audit(
                &AuditEntry::new("secret.create", "project_secret", "sec_1")
                    .by_person(person(), None),
            )
            .unwrap();
        // Insert inside a transaction, then roll it back: the
        // AUTOINCREMENT counter rolls back with it.
        {
            let mut conn = store.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            AuditEntry::new("secret.delete", "project_secret", "sec_1")
                .by_person(person(), None)
                .insert(&tx)
                .unwrap();
            tx.rollback().unwrap();
        }
        store
            .record_audit(
                &AuditEntry::new("secret.delete", "project_secret", "sec_1")
                    .by_person(person(), None),
            )
            .unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows[1].seq, 2, "a rollback left a hole");
    }

    #[test]
    fn a_deleted_row_is_the_only_way_to_make_a_hole() {
        let store = Store::open_in_memory().unwrap();
        for i in 0..3 {
            store
                .record_audit(&AuditEntry::new(
                    "secret.create",
                    "project_secret",
                    format!("sec_{i}"),
                ))
                .unwrap();
        }
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("DELETE FROM audit_log WHERE seq = 2", [])
                .unwrap();
        }
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn accountable_falls_back_to_the_project_owner_only_when_not_given() {
        let store = Store::open_in_memory().unwrap();
        let project = store
            .create_project(quark_systems::CreateProject {
                name: "Owned".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .set_project_owner(
                &project.id,
                &super::super::ProjectOwner::from_github(
                    "https://cp.example",
                    "usr_owner",
                    Some("Owner Ada"),
                    "42",
                    "ownerada",
                ),
            )
            .unwrap();
        // No accountable given: the owner, with a null issuer.
        store
            .record_audit(
                &AuditEntry::new("secret.create", "project_secret", "sec_1")
                    .by_person(person(), None),
            )
            .unwrap();
        // Explicit not-known wins over the owner.
        store
            .record_audit(
                &AuditEntry::new("secret.create", "project_secret", "sec_2")
                    .by_person(person(), None),
            )
            .unwrap();
        // (The first entry above had no project_id; check the owner path
        // with one set.)
        let mut with_project =
            AuditEntry::new("secret.create", "project_secret", "sec_3").by_person(person(), None);
        with_project.project_id = Some(project.id.clone());
        store.record_audit(&with_project).unwrap();
        let mut explicit =
            AuditEntry::new("secret.create", "project_secret", "sec_4").by_person(person(), None);
        explicit.project_id = Some(project.id.clone());
        explicit.accountable = Some(Accountable {
            person: AuditPerson::default(),
            source: AccountableSource::NotKnown,
        });
        store.record_audit(&explicit).unwrap();

        let rows = store.audit_log_rows_for_tests().unwrap();
        // rows[0] is the owner.change written by set_project_owner.
        assert_eq!(rows[0].action, "owner.change");
        assert_eq!(rows[1].accountable_source, "not_known");
        assert_eq!(rows[2].accountable_source, "not_known");
        assert_eq!(rows[3].accountable_source, "owner");
        assert_eq!(
            rows[3].accountable_issuer.as_deref(),
            Some("https://cp.example")
        );
        assert_eq!(rows[3].accountable_subject.as_deref(), Some("usr_owner"));
        assert_eq!(rows[3].accountable_name.as_deref(), Some("Owner Ada"));
        assert_eq!(
            rows[3].accountable_email.as_deref(),
            Some("42+ownerada@users.noreply.github.com")
        );
        assert_eq!(rows[3].accountable_proof.as_deref(), Some("quark_cloud"));
        assert_eq!(rows[4].accountable_source, "not_known");
    }

    #[test]
    fn accountable_fallback_carries_the_owner_issuer_and_null_for_a_mixed_row() {
        let store = Store::open_in_memory().unwrap();
        let project = store
            .create_project(quark_systems::CreateProject {
                name: "Owned".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .set_project_owner(
                &project.id,
                &super::super::ProjectOwner::from_github(
                    "https://cp.example",
                    "usr_owner",
                    Some("Owner Ada"),
                    "42",
                    "ownerada",
                ),
            )
            .unwrap();
        // An entry of another action: the owner, with its issuer.
        let mut e =
            AuditEntry::new("secret.create", "project_secret", "sec_1").by_person(person(), None);
        e.project_id = Some(project.id.clone());
        store.record_audit(&e).unwrap();
        // A mixed row (an older quarkd changed only user_id): the
        // accountable person has no issuer, never a guess.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE project_owners SET user_id = 'usr_new' WHERE project_id = ?1",
                [&project.id],
            )
            .unwrap();
        }
        let mut e =
            AuditEntry::new("secret.create", "project_secret", "sec_2").by_person(person(), None);
        e.project_id = Some(project.id.clone());
        store.record_audit(&e).unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        let with_issuer = rows.iter().find(|r| r.target_id == "sec_1").unwrap();
        assert_eq!(
            with_issuer.accountable_issuer.as_deref(),
            Some("https://cp.example")
        );
        assert_eq!(
            with_issuer.accountable_proof.as_deref(),
            Some("quark_cloud")
        );
        let mixed = rows.iter().find(|r| r.target_id == "sec_2").unwrap();
        assert_eq!(mixed.accountable_issuer, None);
        assert_eq!(mixed.accountable_subject.as_deref(), Some("usr_new"));
        assert_eq!(mixed.accountable_proof, None);
    }

    #[test]
    fn declared_persons_are_written_and_a_device_stays_beside_them() {
        let store = Store::open_in_memory().unwrap();
        let declared = Person {
            issuer: "urn:quark:instance:inst_1".into(),
            subject: "rand_1".into(),
            name: None,
            email: None,
            proof: crate::person::Proof::Declared,
        };
        assert!(!declared.is_proven());
        store
            .record_audit(
                &AuditEntry::new("secret.create", "project_secret", "sec_1")
                    .by_person(declared, Some("dev_1".into())),
            )
            .unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows[0].actor_kind, "person");
        assert_eq!(rows[0].proof.as_deref(), Some("declared"));
        assert_eq!(rows[0].actor_device_id.as_deref(), Some("dev_1"));
    }
    #[test]
    fn gateway_proven_persons_are_written_like_any_other_proven_person() {
        let store = Store::open_in_memory().unwrap();
        let gateway = Person {
            issuer: "https://id.example".into(),
            subject: "sub_9".into(),
            name: Some("Ada".into()),
            email: Some("ada@example.com".into()),
            proof: crate::person::Proof::Gateway,
        };
        assert!(gateway.is_proven());
        let mut entry = AuditEntry::new("secret.create", "project_secret", "sec_1")
            .by_person(gateway.clone(), None);
        entry = entry.asked_by(gateway);
        store.record_audit(&entry).unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows[0].actor_kind, "person");
        assert_eq!(rows[0].issuer.as_deref(), Some("https://id.example"));
        assert_eq!(rows[0].subject.as_deref(), Some("sub_9"));
        assert_eq!(rows[0].name.as_deref(), Some("Ada"));
        assert_eq!(rows[0].email.as_deref(), Some("ada@example.com"));
        assert_eq!(rows[0].proof.as_deref(), Some("gateway"));
        assert_eq!(
            rows[0].accountable_issuer.as_deref(),
            Some("https://id.example")
        );
        assert_eq!(rows[0].accountable_subject.as_deref(), Some("sub_9"));
        assert_eq!(rows[0].accountable_name.as_deref(), Some("Ada"));
        assert_eq!(
            rows[0].accountable_email.as_deref(),
            Some("ada@example.com")
        );
        assert_eq!(rows[0].accountable_proof.as_deref(), Some("gateway"));
        assert_eq!(rows[0].accountable_source, "asked");
    }

    #[test]
    fn rows_written_by_a_rolled_back_binary_are_reconciled_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        drop(Store::open(&path).unwrap());
        // Simulate the schema-92 binary writing after the 0093
        // upgrade: a row appears in secret_audit only.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute(
                "INSERT INTO secret_audit (ts, project_id, kind, action, secret_name, \
                 person_known, issuer, subject, name, email, proof, provenance_kind, \
                 provenance_id) VALUES ('2026-12-01T00:00:00Z', NULL, 'account_key', \
                 'deleted', 'acct_1', 0, NULL, NULL, NULL, NULL, NULL, 'unknown', NULL)",
                [],
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "account_key.delete");
        assert_eq!(rows[0].result, "done");
        assert_eq!(rows[0].accountable_source, "not_recorded");
        drop(store);
        // Reopening again must not copy it a second time.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
    }
}
