//! Who started a Project or task, and who is accountable for it.
//!
//! Snapshots taken at first start, stored in `quark.db` (migration
//! 0097) and never rewritten. No personal data goes to the event log,
//! log lines or telemetry: the event log already carries only a
//! generation's `Cause`. Project deletion cascades the copies away.
//!
//! The API sees only an opaque person id, a sanitized name and the
//! proof. Issuer and subject stay in the stored columns — the
//! subject can be an email address, and every client and agent
//! reads the task list. The id is an HMAC over issuer and subject
//! with a random key made once and kept in the database
//! (`attribution_key`); it is computed when a start is recorded and
//! stored beside the snapshot, so reading a row needs no key.

use hmac::{Hmac, Mac};
use quark_systems::{Accountable, AccountableSource, PersonSnapshot, StartedBy, StarterKind};
use rusqlite::{params, OptionalExtension, Row};
use sha2::Sha256;

use super::{now_rfc3339, Result, Store};
use crate::person::Person;

/// A person as stored for a start: issuer, subject, sanitized name
/// and proof. Never leaves the store.
struct StoredPerson {
    issuer: String,
    subject: String,
    name: Option<String>,
    proof: String,
}

/// A name for display, or `None` when it is empty, equals the
/// subject, or contains `@` (the subject itself can be an email).
pub(crate) fn clean_name(name: Option<&str>, subject: &str) -> Option<String> {
    let name = name?.trim();
    if name.is_empty() || name == subject || name.contains('@') {
        None
    } else {
        Some(name.to_owned())
    }
}

impl From<&Person> for StoredPerson {
    fn from(p: &Person) -> Self {
        StoredPerson {
            issuer: p.issuer.clone(),
            subject: p.subject.clone(),
            name: clean_name(p.name.as_deref(), &p.subject),
            proof: p.proof.as_str().into(),
        }
    }
}

impl From<&super::owners::ProjectOwner> for StoredPerson {
    fn from(o: &super::owners::ProjectOwner) -> Self {
        StoredPerson {
            issuer: o.issuer.clone(),
            subject: o.user_id.clone(),
            name: clean_name(Some(&o.name), &o.user_id),
            proof: o.proof.clone(),
        }
    }
}

/// What started something, as a write input.
pub enum StarterInput<'a> {
    Person(&'a Person),
    Coordinator,
    Quark(&'a str),
    AutomaticRule(&'a str),
    IssueTracker(&'a str),
    Unknown,
}

impl StarterInput<'_> {
    fn kind(&self) -> StarterKind {
        match self {
            StarterInput::Person(_) => StarterKind::Person,
            StarterInput::Coordinator => StarterKind::Coordinator,
            StarterInput::Quark(_) => StarterKind::Quark,
            StarterInput::AutomaticRule(_) => StarterKind::AutomaticRule,
            StarterInput::IssueTracker(_) => StarterKind::IssueTracker,
            StarterInput::Unknown => StarterKind::Unknown,
        }
    }

    fn r#ref(&self) -> Option<String> {
        match self {
            StarterInput::Quark(cause) => Some((*cause).to_owned()),
            StarterInput::AutomaticRule(rule) => Some((*rule).to_owned()),
            StarterInput::IssueTracker(tracker) => Some((*tracker).to_owned()),
            _ => None,
        }
    }

    fn person(&self) -> Option<StoredPerson> {
        match self {
            StarterInput::Person(p) => Some(StoredPerson::from(*p)),
            _ => None,
        }
    }
}

/// Who is accountable for a start, as a write input.
pub enum AccountableInput<'a> {
    Asked(&'a Person),
    Owner(&'a super::owners::ProjectOwner),
    Declared(&'a Person),
    NotKnown,
}

impl AccountableInput<'_> {
    fn source(&self) -> AccountableSource {
        match self {
            AccountableInput::Asked(_) => AccountableSource::Asked,
            AccountableInput::Owner(_) => AccountableSource::Owner,
            AccountableInput::Declared(_) => AccountableSource::Declared,
            AccountableInput::NotKnown => AccountableSource::NotKnown,
        }
    }

    fn person(&self) -> Option<StoredPerson> {
        match self {
            AccountableInput::Asked(p) => Some(StoredPerson::from(*p)),
            AccountableInput::Owner(o) => Some(StoredPerson::from(*o)),
            AccountableInput::Declared(p) => Some(StoredPerson::from(*p)),
            AccountableInput::NotKnown => None,
        }
    }
}

/// The accountable person of an earlier start, as a later start
/// inherits it: the source is kept, so a review or verification of
/// a task whose accountable was its Project's owner still names the
/// owner, not an asker.
pub enum PriorAccountable {
    Asked(Person),
    Owner(super::owners::ProjectOwner),
    Declared(Person),
}

/// The accountable person for a start: the person who asked, else the
/// Project's owner, else (on a Quark without sign-in) its declared
/// person, else not known. `runs_work` plays no part here.
pub fn accountable_for<'a>(
    asked: Option<&'a Person>,
    owner: Option<&'a super::owners::ProjectOwner>,
    declared: Option<&'a Person>,
) -> AccountableInput<'a> {
    if let Some(p) = asked {
        return AccountableInput::Asked(p);
    }
    if let Some(o) = owner {
        return AccountableInput::Owner(o);
    }
    if let Some(d) = declared {
        return AccountableInput::Declared(d);
    }
    AccountableInput::NotKnown
}

/// The same accountable person, in the audit log's shape. Audit
/// entries use [`accountable_for`] too, so a Project, a task and an
/// audit entry name the same person for the same act.
pub(crate) fn accountable_audit(input: &AccountableInput) -> super::audit::Accountable {
    match input {
        AccountableInput::Asked(p) => super::audit::Accountable::asked((*p).clone()),
        AccountableInput::Owner(o) => super::audit::Accountable::owner(o),
        AccountableInput::Declared(p) => super::audit::Accountable::declared((*p).clone()),
        AccountableInput::NotKnown => super::audit::Accountable::not_known(),
    }
}

const START_COLUMNS: &str = "started_by_kind, started_by_ref, started_by_issuer, \
    started_by_subject, started_by_name, started_by_proof, started_by_id, \
    accountable_source, accountable_issuer, accountable_subject, accountable_name, \
    accountable_proof, accountable_id, provenance_device_id";

/// The stored columns for a person: issuer, subject, name,
/// proof, id.
type PersonColumnValues<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
);

fn person_columns<'a>(
    person: Option<&'a StoredPerson>,
    id: Option<&'a str>,
) -> PersonColumnValues<'a> {
    match person {
        Some(p) => (
            Some(p.issuer.as_str()),
            Some(p.subject.as_str()),
            p.name.as_deref(),
            Some(p.proof.as_str()),
            id,
        ),
        None => (None, None, None, None, None),
    }
}

fn attribution_values(
    starter: &StarterInput,
    starter_id: Option<&str>,
    accountable: &AccountableInput,
    accountable_id: Option<&str>,
    device: Option<&str>,
) -> Vec<rusqlite::types::Value> {
    let sb_person = starter.person();
    let a_person = accountable.person();
    let sb = person_columns(sb_person.as_ref(), starter_id);
    let a = person_columns(a_person.as_ref(), accountable_id);
    let v = |o: Option<&str>| {
        o.map(|s| rusqlite::types::Value::Text(s.to_owned()))
            .unwrap_or(rusqlite::types::Value::Null)
    };
    vec![
        rusqlite::types::Value::Text(starter.kind().as_str().into()),
        v(starter.r#ref().as_deref()),
        v(sb.0),
        v(sb.1),
        v(sb.2),
        v(sb.3),
        v(sb.4),
        rusqlite::types::Value::Text(accountable.source().as_str().into()),
        v(a.0),
        v(a.1),
        v(a.2),
        v(a.3),
        v(a.4),
        v(device),
    ]
}

pub(crate) fn started_by_from_row(r: &Row, i: usize) -> rusqlite::Result<Option<StartedBy>> {
    started_by_from_row_at(r, i, i + 6)
}

/// `id_index` is where the person's id column sits; for `projects`
/// it trails the whole attribution block, for `tasks` it sits
/// after the proof column.
pub(crate) fn started_by_from_row_at(
    r: &Row,
    i: usize,
    id_index: usize,
) -> rusqlite::Result<Option<StartedBy>> {
    let kind: Option<String> = r.get(i)?;
    let Some(kind) = kind else {
        return Ok(None);
    };
    let Some(kind) = StarterKind::parse(&kind) else {
        return Ok(None);
    };
    let person = person_from_row(r, i + 2, id_index)?;
    Ok(Some(StartedBy {
        kind,
        r#ref: r.get(i + 1)?,
        person,
    }))
}

pub(crate) fn accountable_from_row(r: &Row, i: usize) -> rusqlite::Result<Option<Accountable>> {
    accountable_from_row_at(r, i, i + 5)
}

pub(crate) fn accountable_from_row_at(
    r: &Row,
    i: usize,
    id_index: usize,
) -> rusqlite::Result<Option<Accountable>> {
    let source: Option<String> = r.get(i)?;
    let Some(source) = source else {
        return Ok(None);
    };
    let Some(source) = AccountableSource::parse(&source) else {
        return Ok(None);
    };
    Ok(Some(Accountable {
        source,
        person: person_from_row(r, i + 1, id_index)?,
    }))
}

fn person_from_row(r: &Row, i: usize, id_index: usize) -> rusqlite::Result<Option<PersonSnapshot>> {
    let issuer: Option<String> = r.get(i)?;
    let subject: Option<String> = r.get(i + 1)?;
    let proof: Option<String> = r.get(i + 3)?;
    match (issuer, subject, proof) {
        (Some(_issuer), Some(subject), Some(proof)) => Ok(Some(PersonSnapshot {
            id: r.get::<_, Option<String>>(id_index)?.unwrap_or_default(),
            name: clean_name(r.get::<_, Option<String>>(i + 2)?.as_deref(), &subject),
            proof,
        })),
        _ => Ok(None),
    }
}

/// A held task start, with the stored (issuer, subject, name,
/// proof, id) columns for both persons, as `apply_snapshot` writes
/// them to the new task row.
pub(crate) struct PendingStart {
    pub started_by: StartedBy,
    pub accountable: Accountable,
    pub device: Option<String>,
    pub started_by_columns: StoredPersonColumns,
    pub accountable_columns: StoredPersonColumns,
}

/// The stored columns for a person, owned: issuer, subject,
/// name, proof, id.
type StoredPersonColumns = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn stored_columns(r: &Row, i: usize, id_index: usize) -> rusqlite::Result<StoredPersonColumns> {
    Ok((
        r.get(i)?,
        r.get(i + 1)?,
        r.get(i + 2)?,
        r.get(i + 3)?,
        r.get(id_index)?,
    ))
}

impl Store {
    /// The random key for opaque person ids, made once and kept in
    /// the database. Never returned to the API or written anywhere
    /// else.
    fn person_id_key(tx: &rusqlite::Transaction) -> Result<Vec<u8>> {
        if let Some(key) = tx
            .query_row("SELECT key FROM attribution_key WHERE id = 1", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .optional()?
        {
            return Ok(key);
        }
        let mut key = Vec::with_capacity(32);
        key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        tx.execute(
            "INSERT INTO attribution_key (id, key) VALUES (1, ?1)",
            params![key.as_slice()],
        )?;
        Ok(key.to_vec())
    }

    /// The opaque id for a person on this Quark: HMAC-SHA256 over
    /// issuer and subject, each with its length in front, under the
    /// stored key. The same person always gets the same id.
    fn person_id(tx: &rusqlite::Transaction, issuer: &str, subject: &str) -> Result<String> {
        let key = Self::person_id_key(tx)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .map_err(|e| super::StoreError::Invalid(format!("person-id key: {e}")))?;
        for part in [issuer.as_bytes(), subject.as_bytes()] {
            mac.update(&(part.len() as u32).to_le_bytes());
            mac.update(part);
        }
        let digest = mac.finalize().into_bytes();
        Ok(format!(
            "per_{}",
            digest
                .as_slice()
                .iter()
                .take(16)
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ))
    }

    /// The person a local call without a known agent identity stands
    /// for: the declared person when a call without a person is
    /// declared on this Quark, `None` (not known) otherwise. Never
    /// proven.
    pub fn local_person(&self) -> Result<Option<Person>> {
        let Some((instance_id, declared)) = self
            .local_calls_are_declared
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            return Ok(None);
        };
        if !declared {
            return Ok(None);
        }
        Ok(Some(self.declared_person(&instance_id)?))
    }

    /// Records what started a Project and who was accountable, once,
    /// at creation. Later owner changes do not rewrite it.
    pub fn set_project_attribution(
        &self,
        project_id: &str,
        starter: Option<&Person>,
        accountable: &AccountableInput,
        device: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _events| {
            let starter = match starter {
                Some(p) => StarterInput::Person(p),
                None => StarterInput::Unknown,
            };
            let starter_id = match starter.person() {
                Some(p) => Some(Self::person_id(tx, &p.issuer, &p.subject)?),
                None => None,
            };
            let accountable_id = match accountable.person() {
                Some(p) => Some(Self::person_id(tx, &p.issuer, &p.subject)?),
                None => None,
            };
            let mut params = attribution_values(
                &starter,
                starter_id.as_deref(),
                accountable,
                accountable_id.as_deref(),
                device,
            );
            params.push(rusqlite::types::Value::Text(project_id.to_owned()));
            tx.execute(
                "UPDATE projects SET started_by_kind = ?1, started_by_ref = ?2, started_by_issuer = ?3, started_by_subject = ?4, started_by_name = ?5, started_by_proof = ?6, started_by_id = ?7, accountable_source = ?8, accountable_issuer = ?9, accountable_subject = ?10, accountable_name = ?11, accountable_proof = ?12, accountable_id = ?13, provenance_device_id = ?14 WHERE id = ?15 AND started_by_kind IS NULL",
                rusqlite::params_from_iter(params),
            )?;
            Ok(())
        })
    }

    /// The Project's stored started-by / accountable snapshot, if any.
    pub fn project_attribution(
        &self,
        project_id: &str,
    ) -> Result<(Option<StartedBy>, Option<Accountable>)> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {START_COLUMNS} FROM projects WHERE id = ?1"
            ))?;
            Ok(stmt
                .query_row([project_id], |r| {
                    Ok((started_by_from_row(r, 0)?, accountable_from_row(r, 7)?))
                })
                .optional()?
                .unwrap_or_default())
        })
    }

    /// The Project's owner as the owner API may hand it out. Only a
    /// Quark Cloud owner (proof `quark_cloud`, or the empty proof,
    /// which parses to it) goes out as stored. Every other proof —
    /// OIDC, gateway, declared, or one this version does not know —
    /// keeps its `user_id` and `issuer` in the store: the subject
    /// can be an email address, so the public copy carries the
    /// opaque person id (the same HMAC as a start's
    /// `PersonSnapshot`) and a name cleaned by the same rule, with
    /// the issuer left empty. Reads first; only an opaque copy
    /// needs a write, for the id's key.
    pub fn public_project_owner(
        &self,
        project_id: &str,
    ) -> Result<Option<super::owners::ProjectOwner>> {
        let Some(mut owner) = self.project_owner(project_id)? else {
            return Ok(None);
        };
        if matches!(
            crate::person::Proof::parse(&owner.proof),
            Some(crate::person::Proof::QuarkCloud)
        ) {
            return Ok(Some(owner));
        }
        let subject = owner.user_id.clone();
        let issuer = owner.issuer.clone();
        self.write(|tx, _events| {
            owner.user_id = Self::person_id(tx, &issuer, &subject)?;
            Ok(())
        })?;
        owner.issuer.clear();
        owner.name = clean_name(Some(&owner.name), &subject).unwrap_or_default();
        Ok(Some(owner))
    }

    /// The accountable person recorded for a task, in the shape a
    /// later start can inherit it. `None` when the task has no record
    /// yet, or its accountable is `not_known`: a review or verification
    /// then falls back to the Project's owner, as
    /// [`accountable_for`] does.
    #[allow(clippy::type_complexity)]
    pub fn task_accountable(
        &self,
        project_id: &str,
        engine_id: &str,
    ) -> Result<Option<PriorAccountable>> {
        self.read(|c| {
            let row: Option<(
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = c
                .query_row(
                    "SELECT accountable_source, accountable_issuer, accountable_subject, \
                     accountable_name, accountable_proof FROM tasks \
                     WHERE project_id = ?1 AND engine_id = ?2",
                    [project_id, engine_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((source, issuer, subject, name, proof)) = row else {
                return Ok(None);
            };
            let (Some(issuer), Some(subject), Some(proof)) = (issuer, subject, proof) else {
                return Ok(None);
            };
            let Some(parsed) = crate::person::Proof::parse(&proof) else {
                return Ok(None);
            };
            let person = Person {
                issuer,
                subject,
                name,
                email: None,
                proof: parsed,
            };
            match source
                .as_deref()
                .and_then(quark_systems::AccountableSource::parse)
            {
                Some(quark_systems::AccountableSource::Asked) => {
                    Ok(Some(PriorAccountable::Asked(person)))
                }
                Some(quark_systems::AccountableSource::Declared) => {
                    Ok(Some(PriorAccountable::Declared(person)))
                }
                Some(quark_systems::AccountableSource::Owner) => {
                    Ok(Some(PriorAccountable::Owner(super::owners::ProjectOwner {
                        user_id: person.subject.clone(),
                        name: person.name.clone().unwrap_or_default(),
                        email: String::new(),
                        github: String::new(),
                        issuer: person.issuer.clone(),
                        proof: person.proof.as_str().into(),
                        contact_email: String::new(),
                        runs_work: false,
                    })))
                }
                // An unknown source, or none: fall back to the
                // Project's owner, as an unknown proof already does.
                _ => Ok(None),
            }
        })
    }

    /// Records what started a task, once. The engine's task id is the
    /// key. A start is held in `pending_task_attribution` only when
    /// there is no task row yet; an existing row that already has
    /// its record is never touched, a newer held start replaces an
    /// older one, and held rows older than a day are dropped.
    pub fn record_task_start(
        &self,
        project_id: &str,
        engine_id: &str,
        starter: StarterInput,
        accountable: &AccountableInput,
        device: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _events| {
            // Held starts older than a day are dropped, in the same
            // RFC 3339 format `created_at` is written in (SQLite's
            // `datetime('now', …)` uses a space, which would not
            // compare as text).
            let cutoff = (time::OffsetDateTime::now_utc() - time::Duration::days(1))
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|e| super::StoreError::Invalid(format!("formatting a cutoff: {e}")))?;
            tx.execute(
                "DELETE FROM pending_task_attribution WHERE created_at < ?1",
                [cutoff],
            )?;
            let starter_id = match starter.person() {
                Some(p) => Some(Self::person_id(tx, &p.issuer, &p.subject)?),
                None => None,
            };
            let accountable_id = match accountable.person() {
                Some(p) => Some(Self::person_id(tx, &p.issuer, &p.subject)?),
                None => None,
            };
            let mut params = attribution_values(
                &starter,
                starter_id.as_deref(),
                accountable,
                accountable_id.as_deref(),
                device,
            );
            params.push(rusqlite::types::Value::Text(project_id.to_owned()));
            params.push(rusqlite::types::Value::Text(engine_id.to_owned()));
            let updated = tx.execute(
                "UPDATE tasks SET started_by_kind = ?1, started_by_ref = ?2, started_by_issuer = ?3, started_by_subject = ?4, started_by_name = ?5, started_by_proof = ?6, started_by_id = ?7, accountable_source = ?8, accountable_issuer = ?9, accountable_subject = ?10, accountable_name = ?11, accountable_proof = ?12, accountable_id = ?13, provenance_device_id = ?14 WHERE project_id = ?15 AND engine_id = ?16 AND started_by_kind IS NULL",
                rusqlite::params_from_iter(params),
            )?;
            if updated > 0 {
                return Ok(());
            }
            // No row took the update: either there is no task row
            // yet, or it already has its record. Hold only in the
            // first case, replacing any older held start.
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE project_id = ?1 AND engine_id = ?2)",
                    [project_id, engine_id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if exists {
                return Ok(());
            }
            let sb_person = starter.person();
            let a_person = accountable.person();
            let sb = person_columns(sb_person.as_ref(), starter_id.as_deref());
            let a = person_columns(a_person.as_ref(), accountable_id.as_deref());
            tx.execute(
                &format!("INSERT INTO pending_task_attribution ({START_COLUMNS}, project_id, engine_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) ON CONFLICT(project_id, engine_id) DO UPDATE SET started_by_kind = excluded.started_by_kind, started_by_ref = excluded.started_by_ref, started_by_issuer = excluded.started_by_issuer, started_by_subject = excluded.started_by_subject, started_by_name = excluded.started_by_name, started_by_proof = excluded.started_by_proof, started_by_id = excluded.started_by_id, accountable_source = excluded.accountable_source, accountable_issuer = excluded.accountable_issuer, accountable_subject = excluded.accountable_subject, accountable_name = excluded.accountable_name, accountable_proof = excluded.accountable_proof, accountable_id = excluded.accountable_id, provenance_device_id = excluded.provenance_device_id, created_at = excluded.created_at"),
                params![
                    starter.kind().as_str(),
                    starter.r#ref().as_deref(),
                    sb.0, sb.1, sb.2, sb.3, sb.4,
                    accountable.source().as_str(),
                    a.0, a.1, a.2, a.3, a.4,
                    device,
                    project_id,
                    engine_id,
                    now_rfc3339(),
                ],
            )?;
            Ok(())
        })
    }

    /// Takes a held start for a task being snapshotted in, inside
    /// `apply_snapshot`'s transaction, and deletes the pending row.
    /// The caller applies the result to the new task row.
    pub(crate) fn take_pending_task_start(
        tx: &rusqlite::Transaction,
        project_id: &str,
        engine_id: &str,
    ) -> Result<Option<PendingStart>> {
        let row: Option<PendingStart> = tx
            .query_row(
                &format!("SELECT {START_COLUMNS} FROM pending_task_attribution WHERE project_id = ?1 AND engine_id = ?2"),
                [project_id, engine_id],
                |r| {
                    Ok(PendingStart {
                        started_by: started_by_from_row(r, 0)?.unwrap_or_else(started_by_unknown),
                        accountable: accountable_from_row(r, 7)?.unwrap_or(Accountable {
                            source: AccountableSource::NotKnown,
                            person: None,
                        }),
                        device: r.get(13)?,
                        started_by_columns: stored_columns(r, 2, 6)?,
                        accountable_columns: stored_columns(r, 8, 12)?,
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            tx.execute(
                "DELETE FROM pending_task_attribution WHERE project_id = ?1 AND engine_id = ?2",
                [project_id, engine_id],
            )?;
        }
        Ok(row)
    }

    /// The one declared person for this Quark without sign-in, made
    /// once from the given instance id and stored whole. A lost
    /// instance id file changes nothing: the stored row is the truth.
    pub fn declared_person(&self, instance_id: &str) -> Result<Person> {
        self.write(|tx, _events| {
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT issuer, subject FROM declared_person WHERE id = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((issuer, subject)) = existing {
                return Ok(Person::declared(issuer, subject));
            }
            let issuer = format!("urn:quark:instance:{instance_id}");
            let subject = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO declared_person (id, issuer, subject, created_at) VALUES (1, ?1, ?2, ?3)",
                params![issuer, subject, now_rfc3339()],
            )?;
            Ok(Person::declared(issuer, subject))
        })
    }
}

/// A `started_by` for a start Quark cannot attribute.
pub fn started_by_unknown() -> StartedBy {
    StartedBy {
        kind: StarterKind::Unknown,
        r#ref: None,
        person: None,
    }
}

/// A `started_by` for a start Quark itself made, with its `Cause`.
pub fn started_by_quark(cause: &str) -> StartedBy {
    StartedBy {
        kind: StarterKind::Quark,
        r#ref: Some(cause.to_owned()),
        person: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreError;
    use quark_systems::{AccountableSource, StarterKind};

    fn oidc(issuer: &str, subject: &str, name: Option<&str>) -> Person {
        Person::from_oidc(
            issuer.into(),
            subject.into(),
            name.map(str::to_string),
            None,
        )
        .unwrap()
    }

    #[test]
    fn declared_person_is_made_once_and_survives_a_lost_instance_id() {
        let s = Store::open_in_memory().unwrap();
        let first = s.declared_person("inst_1").unwrap();
        assert_eq!(first.issuer, "urn:quark:instance:inst_1");
        assert!(!first.subject.is_empty());
        assert!(!first.is_proven());
        let again = s.declared_person("inst_2").unwrap();
        assert_eq!(again.issuer, first.issuer);
        assert_eq!(again.subject, first.subject);
    }

    #[test]
    fn accountable_prefers_the_asker_then_the_owner_then_the_declared_person() {
        let asked = oidc("https://id.example", "usr_1", Some("Ada"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://cp.example",
            "usr_9",
            "Owner",
        );
        assert!(matches!(
            accountable_for(Some(&asked), Some(&owner), None),
            AccountableInput::Asked(_)
        ));
        assert!(matches!(
            accountable_for(None, Some(&owner), None),
            AccountableInput::Owner(_)
        ));
        let declared = Person::declared("urn:quark:instance:inst_1".into(), "rand_1".into());
        assert!(matches!(
            accountable_for(None, None, Some(&declared)),
            AccountableInput::Declared(_)
        ));
        assert!(matches!(
            accountable_for(None, None, None),
            AccountableInput::NotKnown
        ));
    }

    #[test]
    fn person_ids_are_stable_per_person_and_length_prefixed() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_1", Some("Ada"));
        s.set_project_attribution(
            &p.id,
            Some(&ada),
            &accountable_for(Some(&ada), None, None),
            None,
        )
        .unwrap();
        let (sb, acc) = s.project_attribution(&p.id).unwrap();
        let id = sb.unwrap().person.unwrap().id;
        assert!(id.starts_with("per_"));
        assert_eq!(acc.unwrap().person.unwrap().id, id);
        // The same person in another row gets the same id.
        let p2 = s
            .create_project(quark_systems::CreateProject {
                name: "q".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p2.id,
            Some(&ada),
            &accountable_for(Some(&ada), None, None),
            None,
        )
        .unwrap();
        assert_eq!(
            s.project_attribution(&p2.id)
                .unwrap()
                .0
                .unwrap()
                .person
                .unwrap()
                .id,
            id
        );
        // Another subject, or another issuer, gets another id.
        let other = oidc("https://id.example", "usr_2", Some("Ada"));
        let p3 = s
            .create_project(quark_systems::CreateProject {
                name: "r".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p3.id,
            Some(&other),
            &accountable_for(Some(&other), None, None),
            None,
        )
        .unwrap();
        assert_ne!(
            s.project_attribution(&p3.id)
                .unwrap()
                .0
                .unwrap()
                .person
                .unwrap()
                .id,
            id
        );
        let other_issuer = oidc("https://other.example", "usr_1", Some("Ada"));
        let p4 = s
            .create_project(quark_systems::CreateProject {
                name: "s".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p4.id,
            Some(&other_issuer),
            &accountable_for(Some(&other_issuer), None, None),
            None,
        )
        .unwrap();
        assert_ne!(
            s.project_attribution(&p4.id)
                .unwrap()
                .0
                .unwrap()
                .person
                .unwrap()
                .id,
            id
        );
        // Length-prefixed: "ab" + "c" differs from "a" + "bc".
        let ab_c = oidc("ab", "c", None);
        let a_bc = oidc("a", "bc", None);
        let p5 = s
            .create_project(quark_systems::CreateProject {
                name: "t".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p5.id,
            Some(&ab_c),
            &accountable_for(Some(&ab_c), None, None),
            None,
        )
        .unwrap();
        let p6 = s
            .create_project(quark_systems::CreateProject {
                name: "u".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p6.id,
            Some(&a_bc),
            &accountable_for(Some(&a_bc), None, None),
            None,
        )
        .unwrap();
        assert_ne!(
            s.project_attribution(&p5.id)
                .unwrap()
                .0
                .unwrap()
                .person
                .unwrap()
                .id,
            s.project_attribution(&p6.id)
                .unwrap()
                .0
                .unwrap()
                .person
                .unwrap()
                .id
        );
        // No issuer or subject in the API shape.
        let json =
            serde_json::to_string(&s.project_attribution(&p.id).unwrap().0.unwrap()).unwrap();
        assert!(!json.contains("https://id.example"), "{json}");
        assert!(!json.contains("usr_1"), "{json}");
    }

    #[test]
    fn names_that_are_empty_the_subject_or_an_email_become_null() {
        for (name, subject, want) in [
            (None, "usr_1", None),
            (Some(""), "usr_1", None),
            (Some("   "), "usr_1", None),
            (Some("usr_1"), "usr_1", None),
            (Some("ada@example.com"), "usr_1", None),
            (Some("Ada"), "usr_1", Some("Ada")),
        ] {
            let person = oidc("https://id.example", subject, name);
            assert_eq!(
                StoredPerson::from(&person).name.as_deref(),
                want,
                "name {name:?}"
            );
        }
    }

    #[test]
    fn project_attribution_round_trips_and_is_written_once() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let (sb, acc) = s.project_attribution(&p.id).unwrap();
        assert_eq!((sb, acc), (None, None));
        let person = Person::declared("urn:quark:instance:inst_1".into(), "rand_1".into());
        s.set_project_attribution(
            &p.id,
            Some(&person),
            &accountable_for(Some(&person), None, None),
            Some("device_1"),
        )
        .unwrap();
        let (sb, acc) = s.project_attribution(&p.id).unwrap();
        assert_eq!(sb.as_ref().unwrap().kind, StarterKind::Person);
        assert_eq!(sb.unwrap().person.unwrap().proof, "declared");
        assert_eq!(acc.unwrap().source, AccountableSource::Asked);
        s.set_project_attribution(&p.id, None, &AccountableInput::NotKnown, None)
            .unwrap();
        assert_eq!(
            s.project_attribution(&p.id).unwrap().0.unwrap().kind,
            StarterKind::Person
        );
    }

    #[test]
    fn a_declared_person_survives_the_instance_id_file_being_lost() {
        let s = Store::open_in_memory().unwrap();
        s.set_local_calls_are_declared("inst_1", true);
        let first = s.local_person().unwrap().unwrap();
        s.set_local_calls_are_declared("inst_2", true);
        let again = s.local_person().unwrap().unwrap();
        assert_eq!(again.issuer, first.issuer);
        assert_eq!(again.subject, first.subject);
        assert!(!again.is_proven());
        s.set_local_calls_are_declared("inst_2", false);
        assert!(s.local_person().unwrap().is_none());
    }

    fn stored_events(s: &Store) -> Vec<String> {
        s.read(|c| {
            let mut stmt = c.prepare("SELECT payload FROM events ORDER BY seq")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(StoreError::from)
        })
        .unwrap()
    }

    #[test]
    fn stored_events_carry_no_person_through_real_paths() {
        let s = Store::open_in_memory().unwrap();
        let person = oidc("https://id.example", "usr_1", Some("Ada"));
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.set_project_attribution(
            &p.id,
            Some(&person),
            &accountable_for(Some(&person), None, None),
            None,
        )
        .unwrap();
        let json = serde_json::to_string(&s.get_project(&p.id).unwrap()).unwrap();
        assert!(!json.contains("usr_1"), "{json}");
        assert!(!json.contains("https://id.example"), "{json}");
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Coordinator,
            &accountable_for(Some(&person), None, None),
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_1".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            session_ended: false,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        let task = s.list_tasks(&p.id).unwrap().into_iter().next().unwrap();
        assert!(task.accountable.is_some());
        s.set_task_account(&task.id, Some("acc_1")).unwrap();
        s.set_project_status(&p.id, quark_systems::ProjectStatus::Ready, None, None, None)
            .unwrap();
        s.update_project(
            &p.id,
            quark_systems::UpdateProject {
                name: Some("p2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        for payload in stored_events(&s) {
            assert!(!payload.contains("Ada"), "name in stored event: {payload}");
            assert!(
                !payload.contains("usr_1"),
                "subject in stored event: {payload}"
            );
            assert!(
                !payload.contains("https://id.example"),
                "issuer in stored event: {payload}"
            );
        }
    }

    #[test]
    fn a_held_start_is_replaced_and_never_sticks_to_a_recorded_task() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let first = oidc("https://id.example", "usr_first", Some("First"));
        let second = oidc("https://id.example", "usr_second", Some("Second"));
        // Held (no task row yet): the newer start replaces the older.
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Coordinator,
            &accountable_for(Some(&first), None, None),
            None,
        )
        .unwrap();
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Coordinator,
            &accountable_for(Some(&second), None, None),
            None,
        )
        .unwrap();
        s.write(|tx, _events| {
            let pending = Store::take_pending_task_start(tx, &p.id, "eng_1")?.unwrap();
            let acc = pending.accountable;
            assert_eq!(acc.person.unwrap().name.as_deref(), Some("Second"));
            Ok(())
        })
        .unwrap();
        // A task row that already has its record keeps it: a later
        // start for it writes neither the row nor a held start.
        let pid = p.id.clone();
        s.write(|tx, _events| {
            tx.execute(
                "INSERT INTO tasks (id, project_id, engine_id, title, state, created_at, updated_at, started_by_kind) \
                 VALUES ('tsk_1', ?1, 'eng_1', 'T', 'running', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'coordinator')",
                [pid],
            )?;
            Ok(())
        })
        .unwrap();
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Coordinator,
            &accountable_for(Some(&first), None, None),
            None,
        )
        .unwrap();
        s.write(|tx, _events| {
            assert!(Store::take_pending_task_start(tx, &p.id, "eng_1")?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn held_starts_older_than_a_day_are_dropped() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let now = time::OffsetDateTime::now_utc();
        let fmt = |t: time::OffsetDateTime| {
            t.format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        };
        let pid = p.id.clone();
        let insert = |engine: &str, at: String| {
            s.write(|tx, _events| {
                tx.execute(
                    "INSERT INTO pending_task_attribution (project_id, engine_id, started_by_kind, created_at) VALUES (?1, ?2, 'coordinator', ?3)",
                    [pid.clone(), engine.to_string(), at],
                )?;
                Ok(())
            })
            .unwrap();
        };
        insert("old", fmt(now - time::Duration::hours(25)));
        insert("fresh", fmt(now - time::Duration::hours(23)));
        // Recording any start prunes the day-old one.
        s.record_task_start(
            &p.id,
            "other",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        s.write(|tx, _events| {
            assert!(Store::take_pending_task_start(tx, &p.id, "old")?.is_none());
            assert!(Store::take_pending_task_start(tx, &p.id, "fresh")?.is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_task_start_before_its_row_is_held_pending() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        s.write(|tx, _events| {
            let pending = Store::take_pending_task_start(tx, &p.id, "eng_1")?.unwrap();
            let (sb, acc) = (pending.started_by, pending.accountable);
            assert_eq!(sb.kind, StarterKind::Coordinator);
            assert_eq!(acc.source, AccountableSource::NotKnown);
            Ok(())
        })
        .unwrap();
        s.write(|tx, _events| {
            assert!(Store::take_pending_task_start(tx, &p.id, "eng_1")?.is_none());
            Ok(())
        })
        .unwrap();
    }
}
