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

use super::{new_id, now_rfc3339, Result, Store};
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

    /// The declared person, read on an open transaction: the
    /// same person [`Self::local_person`] returns, without
    /// taking the connection again.
    pub(crate) fn local_person_tx(&self, tx: &rusqlite::Transaction) -> Result<Option<Person>> {
        let Some((_, declared)) = self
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
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT issuer, subject FROM declared_person WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(issuer, subject)| Person::declared(issuer, subject)))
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

    /// The Project's recorded accountable person, in the shape
    /// it was recorded, or `None` when there is none.
    #[allow(clippy::type_complexity)]
    pub fn project_accountable(&self, project_id: &str) -> Result<Option<PriorAccountable>> {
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
                     accountable_name, accountable_proof FROM projects WHERE id = ?1",
                    [project_id],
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
                _ => Ok(None),
            }
        })
    }

    /// Records a coordinator start by a person (switch or
    /// restart), returning its id. Accountable is the owner,
    /// then the Project's recorded person, then the person who
    /// asked, then the declared person, else not known.
    pub fn record_coordinator_start_by_person(
        &self,
        project_id: &str,
        cause: quark_systems::GenerationCause,
        person: Option<&Person>,
        declared_fallback: bool,
    ) -> Result<String> {
        let local = if person.is_none() && declared_fallback {
            self.local_person()?
        } else {
            None
        };
        let owner = self.project_owner(project_id)?;
        let recorded = self.project_accountable(project_id)?;
        let starter = match person.or(local.as_ref()) {
            Some(p) => StarterInput::Person(p),
            None => StarterInput::Unknown,
        };
        let accountable = if let Some(owner) = &owner {
            AccountableInput::Owner(owner)
        } else {
            match &recorded {
                Some(PriorAccountable::Asked(p)) => AccountableInput::Asked(p),
                Some(PriorAccountable::Owner(o)) => AccountableInput::Owner(o),
                Some(PriorAccountable::Declared(p)) => AccountableInput::Declared(p),
                None if person.is_some() => AccountableInput::Asked(person.unwrap()),
                None => match local.as_ref() {
                    Some(d) => AccountableInput::Declared(d),
                    None => AccountableInput::NotKnown,
                },
            }
        };
        self.record_generation_start(project_id, project_id, cause, starter, &accountable, None)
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
                // A launch held before this start landed now
                // resolves from the task row.
                let task_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM tasks WHERE project_id = ?1 AND engine_id = ?2",
                        [project_id, engine_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(task_id) = task_id {
                    let fallback = attribution_cols_from_input(
                        tx,
                        &StarterInput::Unknown,
                        accountable,
                        None,
                    )?;
                    Store::flush_pending_agent_generations(
                        tx,
                        project_id,
                        &task_id,
                        engine_id,
                        Some(&fallback),
                    )?;
                }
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

/// The 14 attribution columns, in `START_COLUMNS` order.
type AttributionCols = [Option<String>; 14];

/// The accountable columns only: indices 7..13 (source, issuer,
/// subject, name, proof, id). Index 13 is
/// `provenance_device_id` and is decided separately, never
/// copied with the accountable person.
const ACCOUNTABLE_RANGE: std::ops::Range<usize> = 7..13;

fn attribution_cols(r: &Row) -> rusqlite::Result<AttributionCols> {
    attribution_cols_at(r, 0)
}

fn attribution_cols_at(r: &Row, offset: usize) -> rusqlite::Result<AttributionCols> {
    let mut cols: AttributionCols = std::array::from_fn(|_| None);
    for (i, slot) in cols.iter_mut().enumerate() {
        *slot = r.get(offset + i)?;
    }
    Ok(cols)
}

pub(crate) fn attribution_cols_from_input(
    tx: &rusqlite::Transaction,
    starter: &StarterInput,
    accountable: &AccountableInput,
    device: Option<&str>,
) -> Result<AttributionCols> {
    let starter_id = match starter.person() {
        Some(p) => Some(Store::person_id(tx, &p.issuer, &p.subject)?),
        None => None,
    };
    let accountable_id = match accountable.person() {
        Some(p) => Some(Store::person_id(tx, &p.issuer, &p.subject)?),
        None => None,
    };
    let values = attribution_values(
        starter,
        starter_id.as_deref(),
        accountable,
        accountable_id.as_deref(),
        device,
    );
    let mut cols: AttributionCols = std::array::from_fn(|_| None);
    for (slot, v) in cols.iter_mut().zip(values) {
        *slot = match v {
            rusqlite::types::Value::Text(s) => Some(s),
            _ => None,
        };
    }
    Ok(cols)
}

fn cols_have_person(cols: &AttributionCols) -> bool {
    // issuer and subject of the accountable person sit at 8 and 9.
    cols[8].is_some() && cols[9].is_some()
}

fn cols_with_starter(cols: &AttributionCols, starter: &StarterInput) -> AttributionCols {
    let mut out = cols.clone();
    out[0] = Some(starter.kind().as_str().into());
    out[1] = starter.r#ref();
    out[2..7].fill(None);
    out
}

/// Who recorded a generation start by actor, not by person.
pub enum GenerationActor<'a> {
    Coordinator,
    Quark(&'a str),
}

#[allow(clippy::too_many_arguments)]
fn hold_pending_generation(
    tx: &rusqlite::Transaction,
    project_id: &str,
    engine_id: &str,
    generation: &str,
    cause: quark_systems::GenerationCause,
    held: Option<&AttributionCols>,
    started_at: &str,
    catchup: bool,
    harness: Option<&str>,
    model: Option<&str>,
) -> Result<()> {
    let cols = held
        .cloned()
        .unwrap_or_else(|| std::array::from_fn(|_| None));
    let mut params: Vec<rusqlite::types::Value> = cols
        .iter()
        .map(|c| match c {
            Some(s) => rusqlite::types::Value::Text(s.clone()),
            None => rusqlite::types::Value::Null,
        })
        .collect();
    params.push(rusqlite::types::Value::Text(new_id("gen")));
    params.push(rusqlite::types::Value::Text(project_id.into()));
    params.push(rusqlite::types::Value::Text(engine_id.into()));
    params.push(rusqlite::types::Value::Text(generation.into()));
    params.push(rusqlite::types::Value::Text(cause.as_str().into()));
    params.push(match harness {
        Some(h) => rusqlite::types::Value::Text(h.into()),
        None => rusqlite::types::Value::Null,
    });
    params.push(match model {
        Some(m) => rusqlite::types::Value::Text(m.into()),
        None => rusqlite::types::Value::Null,
    });
    params.push(rusqlite::types::Value::Integer(if catchup { 1 } else { 0 }));
    params.push(rusqlite::types::Value::Text(started_at.into()));
    tx.execute(
        "INSERT INTO pending_agent_generations \
         (started_by_kind, started_by_ref, started_by_issuer, started_by_subject, \
          started_by_name, started_by_proof, started_by_id, accountable_source, \
          accountable_issuer, accountable_subject, accountable_name, accountable_proof, \
          accountable_id, provenance_device_id, id, project_id, engine_id, \
          generation, cause, harness, model, catchup, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
                 ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)",
        rusqlite::params_from_iter(params),
    )?;
    Ok(())
}

/// The accountable input for a start: a prior task start's
/// accountable in the shape it was recorded, else the Project's
/// owner as they are now, else the declared person, else not
/// known.
pub fn accountable_for_prior<'a>(
    prior: Option<&'a PriorAccountable>,
    owner: Option<&'a super::owners::ProjectOwner>,
    local: Option<&'a Person>,
) -> AccountableInput<'a> {
    match prior {
        Some(PriorAccountable::Asked(p)) => AccountableInput::Asked(p),
        Some(PriorAccountable::Owner(o)) => AccountableInput::Owner(o),
        Some(PriorAccountable::Declared(p)) => AccountableInput::Declared(p),
        None => accountable_for(None, owner, local),
    }
}

/// Resolves a generation's attribution columns from a held start
/// (by launch id), the task row and a fallback accountable.
/// A held start wins; a `Spawn` copies the task row; a `Recover`
/// is Quark's; anything else is not known, never a guess.
fn resolve_generation_cols(
    task_cols: &AttributionCols,
    held: Option<&AttributionCols>,
    cause: quark_systems::GenerationCause,
    fallback: Option<&AttributionCols>,
) -> AttributionCols {
    let mut cols = if let Some(held) = held {
        held.clone()
    } else if cause == quark_systems::GenerationCause::Spawn {
        task_cols.clone()
    } else if cause == quark_systems::GenerationCause::Recover {
        cols_with_starter(task_cols, &StarterInput::Quark("recover"))
    } else {
        cols_with_starter(task_cols, &StarterInput::Unknown)
    };
    if !cols_have_person(&cols) {
        if cols[8].is_none() && task_cols[8].is_some() {
            for (dst, src) in cols[7..14].iter_mut().zip(&task_cols[7..14]) {
                *dst = src.clone();
            }
        }
        if !cols_have_person(&cols) {
            if let Some(fb) = fallback {
                for (dst, src) in cols[7..14].iter_mut().zip(&fb[7..14]) {
                    *dst = src.clone();
                }
            }
        }
    }
    // A device id belongs only to the start that named it: a
    // held start's own, or the task's for a Spawn (the task
    // start is this generation's start). Any other starter
    // leaves it empty.
    cols[13] = match held {
        Some(h) => h[13].clone(),
        None if cause == quark_systems::GenerationCause::Spawn => task_cols[13].clone(),
        None => None,
    };
    cols
}

fn kind_from_task_cols(task_cols: &AttributionCols) -> quark_systems::AgentKind {
    match task_cols[1].as_deref() {
        Some("review") => quark_systems::AgentKind::Reviewer,
        Some("verification") => quark_systems::AgentKind::Verifier,
        _ => quark_systems::AgentKind::Worker,
    }
}

impl Store {
    #[allow(clippy::too_many_arguments)]
    fn insert_agent_generation(
        tx: &rusqlite::Transaction,
        project_id: &str,
        task_id: Option<&str>,
        kind: quark_systems::AgentKind,
        generation: &str,
        cause: quark_systems::GenerationCause,
        cols: &AttributionCols,
        started_at: &str,
        harness: Option<&str>,
        model: Option<&str>,
    ) -> Result<()> {
        let mut params: Vec<rusqlite::types::Value> = cols
            .iter()
            .map(|c| match c {
                Some(s) => rusqlite::types::Value::Text(s.clone()),
                None => rusqlite::types::Value::Null,
            })
            .collect();
        let id = new_id("gen");
        params.push(rusqlite::types::Value::Text(id.clone()));
        params.push(rusqlite::types::Value::Text(project_id.into()));
        params.push(match task_id {
            Some(t) => rusqlite::types::Value::Text(t.into()),
            None => rusqlite::types::Value::Null,
        });
        params.push(rusqlite::types::Value::Text(kind.as_str().into()));
        params.push(rusqlite::types::Value::Text(generation.into()));
        params.push(rusqlite::types::Value::Text(cause.as_str().into()));
        params.push(rusqlite::types::Value::Text(started_at.into()));
        params.push(match harness {
            Some(h) => rusqlite::types::Value::Text(h.into()),
            None => rusqlite::types::Value::Null,
        });
        params.push(match model {
            Some(m) => rusqlite::types::Value::Text(m.into()),
            None => rusqlite::types::Value::Null,
        });
        tx.execute(
            "INSERT INTO agent_generations \
             (started_by_kind, started_by_ref, started_by_issuer, started_by_subject, \
              started_by_name, started_by_proof, started_by_id, accountable_source, \
              accountable_issuer, accountable_subject, accountable_name, accountable_proof, \
              accountable_id, provenance_device_id, id, project_id, task_id, kind, \
              generation, cause, started_at, harness, model) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
                     ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23) \
             ON CONFLICT (project_id, task_id, generation) WHERE task_id IS NOT NULL DO NOTHING",
            rusqlite::params_from_iter(params),
        )?;
        Ok(())
    }

    /// Records a start under an opaque random id, to be carried
    /// by the launch that follows it. Returns the id.
    #[allow(clippy::too_many_arguments)]
    pub fn record_generation_start(
        &self,
        project_id: &str,
        engine_id: &str,
        cause: quark_systems::GenerationCause,
        starter: StarterInput,
        accountable: &AccountableInput,
        device: Option<&str>,
    ) -> Result<String> {
        let id = new_id("start");
        let id2 = id.clone();
        self.write(|tx, _events| {
            let cols = attribution_cols_from_input(tx, &starter, accountable, device)?;
            let mut params: Vec<rusqlite::types::Value> = cols
                .iter()
                .map(|c| match c {
                    Some(s) => rusqlite::types::Value::Text(s.clone()),
                    None => rusqlite::types::Value::Null,
                })
                .collect();
            params.push(rusqlite::types::Value::Text(id2));
            params.push(rusqlite::types::Value::Text(project_id.into()));
            params.push(rusqlite::types::Value::Text(engine_id.into()));
            params.push(rusqlite::types::Value::Text(cause.as_str().into()));
            params.push(rusqlite::types::Value::Text(now_rfc3339()));
            tx.execute(
                "INSERT INTO generation_starts \
                 (started_by_kind, started_by_ref, started_by_issuer, started_by_subject, \
                  started_by_name, started_by_proof, started_by_id, accountable_source, \
                  accountable_issuer, accountable_subject, accountable_name, accountable_proof, \
                  accountable_id, provenance_device_id, id, project_id, engine_id, \
                  cause, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
                         ?15, ?16, ?17, ?18, ?19)",
                rusqlite::params_from_iter(params),
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    /// Records a start for a launch about to happen and returns
    /// its id. The starter is the given person, else this Quark's
    /// declared person, else not known; accountable is the
    /// task's recorded accountable, else the owner now, else the
    /// declared person, else not known.
    pub fn record_generation_start_by_person(
        &self,
        project_id: &str,
        engine_id: &str,
        cause: quark_systems::GenerationCause,
        person: Option<&Person>,
        declared_fallback: bool,
    ) -> Result<String> {
        let local = if person.is_none() && declared_fallback {
            self.local_person()?
        } else {
            None
        };
        let owner = self.project_owner(project_id)?;
        let prior = self.task_accountable(project_id, engine_id)?;
        let starter = match person.or(local.as_ref()) {
            Some(p) => StarterInput::Person(p),
            None => StarterInput::Unknown,
        };
        // Task's own copy first, then the person who asked,
        // then the owner, then the declared person.
        let accountable = match prior.as_ref() {
            Some(prior) => match prior {
                PriorAccountable::Asked(p) => AccountableInput::Asked(p),
                PriorAccountable::Owner(o) => AccountableInput::Owner(o),
                PriorAccountable::Declared(p) => AccountableInput::Declared(p),
            },
            None => accountable_for(person, owner.as_ref(), local.as_ref()),
        };
        self.record_generation_start(project_id, engine_id, cause, starter, &accountable, None)
    }

    /// Records a start by the coordinator, or by Quark itself
    /// (a short ref for Quark), and returns its id.
    pub fn record_generation_start_by_actor(
        &self,
        project_id: &str,
        engine_id: &str,
        cause: quark_systems::GenerationCause,
        actor: GenerationActor,
    ) -> Result<String> {
        let owner = self.project_owner(project_id)?;
        let local = self.local_person()?;
        let prior = self.task_accountable(project_id, engine_id)?;
        let accountable = accountable_for_prior(prior.as_ref(), owner.as_ref(), local.as_ref());
        let starter = match actor {
            GenerationActor::Coordinator => StarterInput::Coordinator,
            GenerationActor::Quark(r#ref) => StarterInput::Quark(r#ref),
        };
        self.record_generation_start(project_id, engine_id, cause, starter, &accountable, None)
    }

    /// Takes a recorded start by its id, deleting it. `None` when
    /// there is no such start (never recorded, or already taken).
    fn take_generation_start(
        tx: &rusqlite::Transaction,
        id: &str,
        project_id: &str,
        engine_id: &str,
    ) -> Result<Option<AttributionCols>> {
        let row: Option<AttributionCols> = tx
            .query_row(
                &format!(
                    "SELECT {START_COLUMNS} FROM generation_starts \
                     WHERE id = ?1 AND project_id = ?2 AND engine_id = ?3"
                ),
                [id, project_id, engine_id],
                attribution_cols,
            )
            .optional()?;
        if row.is_some() {
            tx.execute(
                "DELETE FROM generation_starts \
                 WHERE id = ?1 AND project_id = ?2 AND engine_id = ?3",
                [id, project_id, engine_id],
            )?;
        }
        Ok(row)
    }

    /// Records one worker (or reviewer / verifier) generation from
    /// the supervisor's `Launched` event. The starter is the start
    /// recorded under the launch's id when one was carried; else
    /// the task's own `started_by` for a `Spawn`, Quark for a
    /// `Recover`, and not known otherwise. A launch whose task row
    /// or recorded start has not landed yet is held and flushed
    /// when it arrives.
    #[allow(clippy::too_many_arguments)]
    pub fn record_worker_generation(
        &self,
        project_id: &str,
        engine_id: &str,
        generation: &str,
        cause: quark_systems::GenerationCause,
        start_id: Option<&str>,
        started_at: &str,
        harness: Option<&str>,
        model: Option<&str>,
        catchup: bool,
    ) -> Result<()> {
        let owner = self.project_owner(project_id)?;
        let local = self.local_person()?;
        self.write(|tx, _events| {
            let fallback_input = accountable_for(None, owner.as_ref(), local.as_ref());
            let fallback = attribution_cols_from_input(
                tx,
                &StarterInput::Unknown,
                &fallback_input,
                None,
            )?;
            let held = match start_id {
                Some(id) => Self::take_generation_start(tx, id, project_id, engine_id)?,
                None => None,
            };
            let task_row: Option<(String, AttributionCols)> = tx
                .query_row(
                    &format!(
                        "SELECT id, {START_COLUMNS} FROM tasks WHERE project_id = ?1 AND engine_id = ?2"
                    ),
                    [project_id, engine_id],
                    |r| Ok((r.get(0)?, attribution_cols_at(r, 1)?)),
                )
                .optional()?;
            let Some((task_id, task_cols)) = task_row else {
                return hold_pending_generation(
                    tx,
                    project_id,
                    engine_id,
                    generation,
                    cause,
                    held.as_ref(),
                    started_at,
                    catchup,
                    harness,
                    model,
                );
            };
            if cause == quark_systems::GenerationCause::Spawn && task_cols[0].is_none() {
                return hold_pending_generation(
                    tx,
                    project_id,
                    engine_id,
                    generation,
                    cause,
                    held.as_ref(),
                    started_at,
                    catchup,
                    harness,
                    model,
                );
            }
            let kind = kind_from_task_cols(&task_cols);
            // A catch-up launch fills nothing from today: the
            // held start and the task's own copy still count.
            let cols = resolve_generation_cols(
                &task_cols,
                held.as_ref(),
                cause,
                if catchup { None } else { Some(&fallback) },
            );
            Self::insert_agent_generation(
                tx,
                project_id,
                Some(&task_id),
                kind,
                generation,
                cause,
                &cols,
                started_at,
                harness,
                model,
            )
        })
    }

    /// Records a coordinator generation. The starter is the start
    /// recorded under the launch's id when one was carried; else,
    /// for a first start, the Project's recorded starter; else
    /// Quark. Accountable is the Project's owner at the launch,
    /// else the Project's recorded accountable person, else the
    /// person who asked (from a start carried by the launch),
    /// else the declared person, else not known.
    #[allow(clippy::too_many_arguments)]
    pub fn record_coordinator_generation(
        &self,
        project_id: &str,
        cause: quark_systems::GenerationCause,
        start_id: Option<&str>,
        first_start: bool,
        quark_starter: bool,
        harness: Option<&str>,
        model: Option<&str>,
    ) -> Result<()> {
        let owner = self.project_owner(project_id)?;
        let local = self.local_person()?;
        self.write(|tx, _events| {
            let held = match start_id {
                Some(id) => Self::take_generation_start(tx, id, project_id, project_id)?,
                None => None,
            };
            let had_held = held.is_some();
            let project_cols: Option<AttributionCols> = tx
                .query_row(
                    &format!("SELECT {START_COLUMNS} FROM projects WHERE id = ?1"),
                    [project_id],
                    attribution_cols,
                )
                .optional()?;
            let mut cols = held.unwrap_or_else(|| {
                let mut c = project_cols
                    .clone()
                    .unwrap_or_else(|| std::array::from_fn(|_| None));
                if first_start && c[0].is_some() {
                    // Keep the Project's recorded starter.
                } else if first_start {
                    c[0] = Some("unknown".into());
                } else if quark_starter {
                    c = cols_with_starter(&c, &StarterInput::Quark(cause.as_str()));
                } else {
                    c = cols_with_starter(&c, &StarterInput::Unknown);
                }
                c
            });
            // The device id is decided here only: a held
            // start's own (already in `cols`), the Project's
            // for a first start keeping its recorded starter,
            // otherwise empty. The accountable copies below
            // use ACCOUNTABLE_RANGE and never touch it.
            if !had_held && !(first_start && project_cols.as_ref().is_some_and(|c| c[0].is_some()))
            {
                cols[13] = None;
            }
            // Accountable: owner now, else the Project's recorded
            // accountable person, else declared, else not known.
            let accountable = if owner.is_some() {
                accountable_for(None, owner.as_ref(), local.as_ref())
            } else if let Some(pc) = &project_cols {
                if pc[8].is_some() && pc[9].is_some() {
                    for (dst, src) in cols[ACCOUNTABLE_RANGE]
                        .iter_mut()
                        .zip(&pc[ACCOUNTABLE_RANGE])
                    {
                        *dst = src.clone();
                    }
                    return Self::insert_agent_generation(
                        tx,
                        project_id,
                        None,
                        quark_systems::AgentKind::Coordinator,
                        &new_id("gen"),
                        cause,
                        &cols,
                        &now_rfc3339(),
                        harness,
                        model,
                    );
                }
                accountable_for(None, None, local.as_ref())
            } else {
                accountable_for(None, None, local.as_ref())
            };
            if !had_held
                && (owner.is_some() || project_cols.as_ref().is_none_or(|pc| pc[8].is_none()))
            {
                let fb =
                    attribution_cols_from_input(tx, &StarterInput::Unknown, &accountable, None)?;
                for (dst, src) in cols[ACCOUNTABLE_RANGE]
                    .iter_mut()
                    .zip(&fb[ACCOUNTABLE_RANGE])
                {
                    *dst = src.clone();
                }
            }
            Self::insert_agent_generation(
                tx,
                project_id,
                None,
                quark_systems::AgentKind::Coordinator,
                &new_id("gen"),
                cause,
                &cols,
                &now_rfc3339(),
                harness,
                model,
            )
        })
    }

    /// Flushes launches held for a task whose row just landed, or
    /// whose start was just recorded, inside its transaction.
    /// Resolution is the direct path's: a held start wins, a
    /// `Spawn` takes the task row, a `Recover` is Quark's, else
    /// not known; accountable takes the held start's person, else
    /// the task row's, else the fallback.
    #[allow(clippy::type_complexity)]
    pub(crate) fn flush_pending_agent_generations(
        tx: &rusqlite::Transaction,
        project_id: &str,
        task_id: &str,
        engine_id: &str,
        fallback: Option<&AttributionCols>,
    ) -> Result<()> {
        let task_cols: Option<AttributionCols> = tx
            .query_row(
                &format!("SELECT {START_COLUMNS} FROM tasks WHERE id = ?1"),
                [task_id],
                attribution_cols,
            )
            .optional()?;
        // id, generation, cause, START_COLUMNS (3..17), started_at,
        // harness, model, catchup
        let pending: Vec<(
            String,
            String,
            String,
            AttributionCols,
            String,
            Option<String>,
            Option<String>,
            bool,
        )> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, generation, cause, {START_COLUMNS}, created_at, harness, model, catchup FROM pending_agent_generations \
                 WHERE project_id = ?1 AND engine_id = ?2"
            ))?;
            let rows = stmt.query_map([project_id, engine_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    attribution_cols_at(r, 3)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, Option<String>>(18)?,
                    r.get::<_, Option<String>>(19)?,
                    r.get::<_, i64>(20)? != 0,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(super::StoreError::from)?
        };
        let mut flushed = Vec::new();
        for (id, generation, cause_s, held_cols, started_at, harness, model, catchup) in pending {
            let cause = quark_systems::GenerationCause::parse(&cause_s)
                .unwrap_or(quark_systems::GenerationCause::Unknown);
            // A Spawn whose task has no recorded start yet stays
            // held: `record_task_start` flushes it, and the
            // cleaning takes the rest. Writing it now would name
            // nobody and lose the start that arrives a moment
            // later.
            if cause == quark_systems::GenerationCause::Spawn
                && held_cols[0].is_none()
                && task_cols.as_ref().is_some_and(|c| c[0].is_none())
            {
                continue;
            }
            let held = if held_cols[0].is_some() {
                Some(&held_cols)
            } else {
                None
            };
            let cols = match &task_cols {
                Some(task_cols) => resolve_generation_cols(
                    task_cols,
                    held,
                    cause,
                    if catchup { None } else { fallback },
                ),
                None => held_cols,
            };
            let kind = task_cols
                .as_ref()
                .map(kind_from_task_cols)
                .unwrap_or_default();
            Self::insert_agent_generation(
                tx,
                project_id,
                Some(task_id),
                kind,
                &generation,
                cause,
                &cols,
                &started_at,
                harness.as_deref(),
                model.as_deref(),
            )?;
            flushed.push(id);
        }
        for id in flushed {
            tx.execute("DELETE FROM pending_agent_generations WHERE id = ?1", [id])?;
        }
        Ok(())
    }

    /// Cleans up stale starts: held launches older than a day
    /// are resolved from their task row when one exists (the
    /// direct path's resolution), and dropped when it does not.
    /// Recorded starts older than 30 days are deleted: a
    /// message waiting for a stopped worker can survive that
    /// long, a start from a launch that already happened
    /// cannot be used by a later one.
    #[allow(clippy::type_complexity)]
    pub fn expire_pending_agent_generations(&self) -> Result<()> {
        let cutoff = (time::OffsetDateTime::now_utc() - time::Duration::days(1))
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|e| super::StoreError::Invalid(format!("formatting a cutoff: {e}")))?;
        // id, project_id, engine_id, generation, cause, START_COLUMNS,
        // created_at, harness, model, catchup
        let stale: Vec<(
            String,
            String,
            String,
            String,
            String,
            AttributionCols,
            String,
            Option<String>,
            Option<String>,
            bool,
        )> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT id, project_id, engine_id, generation, cause, {START_COLUMNS}, created_at, harness, model, catchup FROM pending_agent_generations WHERE created_at < ?1"
            ))?;
            let rows = stmt.query_map([cutoff], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    attribution_cols_at(r, 5)?,
                    r.get::<_, String>(19)?,
                    r.get::<_, Option<String>>(20)?,
                    r.get::<_, Option<String>>(21)?,
                    r.get::<_, i64>(22)? != 0,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(super::StoreError::from)
        })?;
        let mut fallback_inputs: std::collections::HashMap<
            String,
            (Option<super::owners::ProjectOwner>, Option<Person>),
        > = std::collections::HashMap::new();
        for (_, project_id, _, _, _, _, _, _, _, _) in &stale {
            if fallback_inputs.contains_key(project_id) {
                continue;
            }
            fallback_inputs.insert(
                project_id.clone(),
                (self.project_owner(project_id)?, self.local_person()?),
            );
        }
        self.write(|tx, _events| {
            let mut fallbacks: std::collections::HashMap<String, AttributionCols> =
                std::collections::HashMap::new();
            for (project_id, (owner, local)) in &fallback_inputs {
                let input = accountable_for(None, owner.as_ref(), local.as_ref());
                fallbacks.insert(
                    project_id.clone(),
                    attribution_cols_from_input(tx, &StarterInput::Unknown, &input, None)?,
                );
            }
            for (
                id,
                project_id,
                engine_id,
                generation,
                cause_s,
                held_cols,
                created_at,
                harness,
                model,
                catchup,
            ) in stale
            {
                let task_row: Option<(String, AttributionCols)> = tx
                    .query_row(
                        &format!("SELECT id, {START_COLUMNS} FROM tasks WHERE project_id = ?1 AND engine_id = ?2"),
                        [&project_id, &engine_id],
                        |r| Ok((r.get(0)?, attribution_cols_at(r, 1)?)),
                    )
                    .optional()?;
                if let Some((task_id, task_cols)) = task_row {
                    let cause = quark_systems::GenerationCause::parse(&cause_s)
                        .unwrap_or(quark_systems::GenerationCause::Unknown);
                    let held = if held_cols[0].is_some() {
                        Some(&held_cols)
                    } else {
                        None
                    };
                    let fallback = if catchup {
                        None
                    } else {
                        fallbacks.get(&project_id)
                    };
                    let cols = resolve_generation_cols(&task_cols, held, cause, fallback);
                    Self::insert_agent_generation(
                        tx,
                        &project_id,
                        Some(&task_id),
                        kind_from_task_cols(&task_cols),
                        &generation,
                        cause,
                        &cols,
                        &created_at,
                        harness.as_deref(),
                        model.as_deref(),
                    )?;
                }
                tx.execute(
                    "DELETE FROM pending_agent_generations WHERE id = ?1",
                    [id],
                )?;
            }
            let old = (time::OffsetDateTime::now_utc() - time::Duration::days(30))
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|e| super::StoreError::Invalid(format!("formatting a cutoff: {e}")))?;
            tx.execute("DELETE FROM generation_starts WHERE created_at < ?1", [old])?;
            Ok(())
        })
    }

    /// Agent generations for a Project, newest first. `before` is
    /// the id of the oldest generation of the previous page;
    /// paging by rowid does not skip or repeat when a new one
    /// arrives between pages.
    pub fn list_agent_generations(
        &self,
        project_id: &str,
        limit: usize,
        before: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<Vec<quark_systems::AgentGeneration>> {
        self.read(|c| {
            let before_rowid: Option<i64> = match before {
                Some(id) => Some(
                    c.query_row(
                        "SELECT rowid FROM agent_generations WHERE id = ?1 AND project_id = ?2",
                        [id, project_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .ok_or_else(|| {
                        super::StoreError::Invalid(format!("unknown `before` generation {id}"))
                    })?,
                ),
                None => None,
            };
            let mut stmt = c.prepare(
                "SELECT id, project_id, task_id, kind, generation, cause, \
                 started_by_kind, started_by_ref, started_by_issuer, \
                 started_by_subject, started_by_name, started_by_proof, \
                 started_by_id, accountable_source, accountable_issuer, \
                 accountable_subject, accountable_name, accountable_proof, \
                 accountable_id, provenance_device_id, started_at, harness, model \
                 FROM agent_generations \
                 WHERE project_id = ?1 AND (?2 IS NULL OR task_id = ?2) \
                 AND (?3 IS NULL OR rowid < ?3) \
                 ORDER BY rowid DESC LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                rusqlite::params![project_id, task_id, before_rowid, limit as i64],
                |r| {
                    Ok(quark_systems::AgentGeneration {
                        id: r.get(0)?,
                        project_id: r.get(1)?,
                        task_id: r.get(2)?,
                        kind: quark_systems::AgentKind::parse(&r.get::<_, String>(3)?)
                            .unwrap_or_default(),
                        generation: r.get(4)?,
                        cause: quark_systems::GenerationCause::parse(&r.get::<_, String>(5)?)
                            .unwrap_or_default(),
                        started_by: started_by_from_row_at(r, 6, 12)?,
                        accountable: accountable_from_row_at(r, 13, 18)?,
                        harness: r.get(21)?,
                        model: r.get(22)?,
                        started_at: r.get(20)?,
                    })
                },
            )?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(super::StoreError::from)
        })
    }

    /// How far the generation recorder has read the event log, or
    /// `None` before it first ran.
    pub fn generation_cursor(&self) -> Result<Option<u64>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT seq FROM agent_generation_cursor WHERE id = 1",
                [],
                |r| r.get::<_, i64>(0).map(|s| s as u64),
            )
            .optional()?)
        })
    }

    /// The newest recorded start for a Project, as
    /// `(engine_id, accountable_name, accountable_source)`.
    #[allow(clippy::type_complexity)]
    pub fn latest_recorded_start(
        &self,
        project_id: &str,
    ) -> Result<Option<(String, Option<String>, Option<String>)>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT engine_id, accountable_name, accountable_source \
                 FROM generation_starts WHERE project_id = ?1 \
                 ORDER BY rowid DESC LIMIT 1",
                [project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })
    }

    /// Advances the generation recorder's cursor, never backwards.
    pub fn set_generation_cursor(&self, seq: u64) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "INSERT INTO agent_generation_cursor (id, seq) VALUES (1, ?1) \
                 ON CONFLICT(id) DO UPDATE SET seq = MAX(seq, excluded.seq)",
                [seq as i64],
            )?;
            Ok(())
        })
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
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
    fn project_with_task(s: &Store, engine_id: &str) -> String {
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_task_start(
            &p.id,
            engine_id,
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: engine_id.into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        p.id
    }

    const AT: &str = "2026-01-01T00:00:00Z";

    #[test]
    fn a_spawn_generation_copies_the_task_start() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].kind, quark_systems::AgentKind::Worker);
        assert_eq!(gens[0].cause, quark_systems::GenerationCause::Spawn);
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Coordinator
        );
        assert!(gens[0].task_id.is_some());
        assert_eq!(gens[0].started_at, AT);
    }

    #[test]
    fn a_relaunch_by_a_person_names_that_person() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let person = oidc("https://id.example", "usr_1", Some("Ada"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&person),
                true,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        let sb = gens[0].started_by.clone().unwrap();
        assert_eq!(sb.kind, StarterKind::Person);
        assert_eq!(sb.person.unwrap().name.as_deref(), Some("Ada"));
    }

    #[test]
    fn a_relaunch_by_the_coordinator_names_the_coordinator() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let id = s
            .record_generation_start_by_actor(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                GenerationActor::Coordinator,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Coordinator
        );
    }

    #[test]
    fn a_relaunch_without_a_start_id_is_not_known_never_quark() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Unknown
        );
    }

    #[test]
    fn a_recovery_is_quarks_and_a_failover_move_names_quark() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Recover,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let id = s
            .record_generation_start_by_actor(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                GenerationActor::Quark("failover"),
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g3",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(gens.len(), 2);
        assert_eq!(gens[0].started_by.clone().unwrap().kind, StarterKind::Quark);
        assert_eq!(
            gens[0].started_by.clone().unwrap().r#ref.as_deref(),
            Some("failover")
        );
        assert_eq!(gens[1].started_by.clone().unwrap().kind, StarterKind::Quark);
        assert_eq!(
            gens[1].started_by.clone().unwrap().r#ref.as_deref(),
            Some("recover")
        );
    }

    #[test]
    fn a_wake_by_a_person_names_that_person() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let person = oidc("https://id.example", "usr_1", Some("Ada"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Wake,
                Some(&person),
                true,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Wake,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Person
        );
    }

    #[test]
    fn a_launch_before_the_task_row_is_held_and_flushed_once() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // Launch, then the task row: no start yet, so the launch
        // stays held and no row is written.
        s.record_worker_generation(
            &p.id,
            "eng_9",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_9".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        assert!(s
            .list_agent_generations(&p.id, 10, None, None)
            .unwrap()
            .is_empty());
        // The start arrives: one row, naming the coordinator.
        s.record_task_start(
            &p.id,
            "eng_9",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].generation, "g1");
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Coordinator
        );
    }

    #[test]
    fn a_launch_after_the_start_is_flushed_when_the_row_arrives() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // Start first (held), then the launch, then the row.
        s.record_task_start(
            &p.id,
            "eng_9",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_9",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        assert!(s
            .list_agent_generations(&p.id, 10, None, None)
            .unwrap()
            .is_empty());
        let task = crate::engine::EngineTask {
            id: "eng_9".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(
            gens[0].started_by.clone().unwrap().kind,
            StarterKind::Coordinator
        );
    }

    #[test]
    fn coordinator_generations_name_the_owner_at_the_launch() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_ada",
            "Ada",
        );
        s.set_project_owner_by(&p.id, &owner, Some(&ada)).unwrap();
        s.set_project_attribution(
            &p.id,
            Some(&ada),
            &accountable_for(Some(&ada), None, None),
            None,
        )
        .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Spawn,
            None,
            true,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        // Owner and name change afterwards: the old row is
        // unchanged, and a new coordinator start names the new
        // owner.
        let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
        let owner2 = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_bob",
            "Bob",
        );
        s.set_project_owner_by(&p.id, &owner2, Some(&bob)).unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Recover,
            None,
            false,
            true,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 2);
        assert_eq!(gens[0].kind, quark_systems::AgentKind::Coordinator);
        assert_eq!(gens[0].cause, quark_systems::GenerationCause::Recover);
        assert_eq!(gens[0].started_by.clone().unwrap().kind, StarterKind::Quark);
        assert_eq!(
            gens[0]
                .accountable
                .clone()
                .unwrap()
                .person
                .unwrap()
                .name
                .as_deref(),
            Some("Bob")
        );
        assert_eq!(
            gens[1]
                .accountable
                .clone()
                .unwrap()
                .person
                .unwrap()
                .name
                .as_deref(),
            Some("Ada")
        );
        assert_eq!(
            gens[1].started_by.clone().unwrap().kind,
            StarterKind::Person
        );
    }

    #[test]
    fn a_reviewer_generation_reads_as_a_reviewer() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_task_start(
            &p.id,
            "eng_r",
            StarterInput::Quark("review"),
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_r".into(),
            title: "Review".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_r",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens[0].kind, quark_systems::AgentKind::Reviewer);
        assert_eq!(
            gens[0].started_by.clone().unwrap().r#ref.as_deref(),
            Some("review")
        );
    }

    #[test]
    fn a_reviewer_stays_a_reviewer_when_relaunched_or_woken() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_task_start(
            &p.id,
            "eng_r",
            StarterInput::Quark("review"),
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_r".into(),
            title: "Review".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        for (gen, cause) in [
            ("g1", quark_systems::GenerationCause::Spawn),
            ("g2", quark_systems::GenerationCause::Relaunch),
            ("g3", quark_systems::GenerationCause::Wake),
        ] {
            s.record_worker_generation(
                &p.id,
                "eng_r",
                gen,
                cause,
                None,
                AT,
                Some("claude"),
                None,
                false,
            )
            .unwrap();
        }
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 3);
        assert!(gens
            .iter()
            .all(|g| g.kind == quark_systems::AgentKind::Reviewer));
    }

    #[test]
    fn expiry_resolves_a_held_launch_from_its_task_and_drops_orphans() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // Task row exists, but no recorded start: the launch is held.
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            "2026-01-01T00:00:00Z",
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_gone",
            "g2",
            quark_systems::GenerationCause::Spawn,
            None,
            "2026-01-01T00:00:00Z",
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        assert!(s
            .list_agent_generations(&p.id, 10, None, None)
            .unwrap()
            .is_empty());
        s.expire_pending_agent_generations().unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].generation, "g1");
        assert!(gens[0].task_id.is_some());
    }

    #[test]
    fn a_launch_recorded_twice_writes_one_row() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        for _ in 0..2 {
            s.record_worker_generation(
                &pid,
                "eng_1",
                "g1",
                quark_systems::GenerationCause::Spawn,
                None,
                AT,
                Some("claude"),
                None,
                false,
            )
            .unwrap();
        }
        assert_eq!(
            s.list_agent_generations(&pid, 10, None, None)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn recorded_starts_older_than_thirty_days_are_deleted_younger_stay() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let old = s
            .record_generation_start_by_person(
                &p.id,
                "eng_1",
                quark_systems::GenerationCause::Wake,
                None,
                true,
            )
            .unwrap();
        let young = s
            .record_generation_start_by_person(
                &p.id,
                "eng_1",
                quark_systems::GenerationCause::Wake,
                None,
                true,
            )
            .unwrap();
        s.write(|tx, _| {
            tx.execute(
                "UPDATE generation_starts SET created_at = '2026-01-01T00:00:00Z' WHERE id = ?1",
                [&old],
            )?;
            Ok(())
        })
        .unwrap();
        s.expire_pending_agent_generations().unwrap();
        let remaining: i64 = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM generation_starts WHERE id = ?1",
                    [&young],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(remaining, 1);
        let gone: i64 = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM generation_starts WHERE id = ?1",
                    [&old],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(gone, 0);
    }

    #[test]
    fn a_restart_by_a_person_names_that_person_and_is_a_relaunch() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let person = oidc("https://id.example", "usr_1", Some("Ada"));
        let start_id = s
            .record_generation_start_by_person(
                &p.id,
                &p.id,
                quark_systems::GenerationCause::Relaunch,
                Some(&person),
                true,
            )
            .unwrap();
        let agent = quark_systems::AgentConfig {
            harness: "claude".into(),
            model: None,
            effort: None,
            pool: None,
        };
        let switch = s
            .start_switch(
                &p.id,
                &agent,
                quark_systems::SwitchKind::Resume,
                Some(&start_id),
            )
            .unwrap();
        let taken = s.take_switch_start(&switch.id).unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Relaunch,
            taken.as_deref(),
            false,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].cause, quark_systems::GenerationCause::Relaunch);
        let sb = gens[0].started_by.clone().unwrap();
        assert_eq!(sb.kind, StarterKind::Person);
        assert_eq!(sb.person.unwrap().name.as_deref(), Some("Ada"));
    }

    #[test]
    fn list_is_newest_first_paged_by_before_and_filterable() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let person = oidc("https://id.example", "usr_secret", Some("Ada"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&person),
                true,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let all = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].generation, "g2");
        // `before` is the id of the oldest entry of the page.
        let page = s
            .list_agent_generations(&pid, 10, Some(&all[0].id), None)
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].generation, "g1");
        let filtered = s
            .list_agent_generations(&pid, 10, None, Some(&all[0].task_id.clone().unwrap()))
            .unwrap();
        assert_eq!(filtered.len(), 2);
        assert!(s
            .list_agent_generations(&pid, 10, None, Some("tsk_nope"))
            .unwrap()
            .is_empty());
        let json = serde_json::to_string(&all).unwrap();
        assert!(!json.contains("usr_secret"), "{json}");
        assert!(!json.contains("https://id.example"), "{json}");
        assert!(!json.contains('@'), "{json}");
    }

    #[test]
    fn an_unknown_stored_kind_and_cause_read_as_not_known() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        s.write(|tx, _events| {
            tx.execute(
                "UPDATE agent_generations SET started_by_kind = 'future_kind', accountable_source = 'future_source', kind = 'future_kind', cause = 'future'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert!(gens[0].started_by.is_none());
        assert!(gens[0].accountable.is_none());
        assert_eq!(gens[0].kind, quark_systems::AgentKind::Unknown);
        assert_eq!(gens[0].cause, quark_systems::GenerationCause::Unknown);
    }

    #[test]
    fn the_cursor_never_goes_backwards() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.generation_cursor().unwrap(), None);
        s.set_generation_cursor(5).unwrap();
        s.set_generation_cursor(3).unwrap();
        assert_eq!(s.generation_cursor().unwrap(), Some(5));
    }

    #[test]
    fn deleting_a_project_deletes_its_generation_rows() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let _start = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                None,
                true,
            )
            .unwrap();
        // A held launch and a switch start for the Project.
        s.record_worker_generation(
            &pid,
            "eng_held",
            "gh",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let agent = quark_systems::AgentConfig {
            harness: "claude".into(),
            model: None,
            effort: None,
            pool: None,
        };
        s.start_switch(
            &pid,
            &agent,
            quark_systems::SwitchKind::Resume,
            Some("start_x"),
        )
        .unwrap();
        let switch_starts_before: i64 = s
            .read(|c| {
                Ok(
                    c.query_row("SELECT COUNT(*) FROM coordinator_switch_starts", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(switch_starts_before, 1);
        s.delete_project(&pid).unwrap();
        let pending: i64 = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM pending_agent_generations WHERE project_id = ?1",
                    [&pid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(pending, 0);
        // The whole table, not a subquery on the Project's
        // switches (which the cascade may already have emptied
        // for another reason).
        let switch_starts: i64 = s
            .read(|c| {
                Ok(
                    c.query_row("SELECT COUNT(*) FROM coordinator_switch_starts", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(switch_starts, 0);
        let count: i64 = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM agent_generations WHERE project_id = ?1",
                    [&pid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(count, 0);
        let starts: i64 = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM generation_starts WHERE project_id = ?1",
                    [&pid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(starts, 0);
    }

    #[test]
    fn a_start_recorded_for_another_task_or_project_is_not_used() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        // A second task in the same Project, and a second Project.
        s.record_task_start(
            &pid,
            "eng_2",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task2 = crate::engine::EngineTask {
            id: "eng_2".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&pid, &crate::engine::FleetSnapshot { tasks: vec![task2] })
            .unwrap();
        let other = project_with_task(&s, "eng_1");
        let person = oidc("https://id.example", "usr_1", Some("Ada"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&person),
                true,
            )
            .unwrap();
        // Wrong task: not used, and not deleted.
        s.record_worker_generation(
            &pid,
            "eng_2",
            "g_wrong",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        // Wrong Project: not used, and not deleted.
        s.record_worker_generation(
            &other,
            "eng_1",
            "g_wrong2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        // The right task still takes it.
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g_right",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        let by_gen = |g: &str| gens.iter().find(|x| x.generation == g).unwrap();
        assert_eq!(
            by_gen("g_wrong").started_by.clone().unwrap().kind,
            StarterKind::Unknown
        );
        assert_eq!(
            by_gen("g_right")
                .started_by
                .clone()
                .unwrap()
                .person
                .unwrap()
                .name
                .as_deref(),
            Some("Ada")
        );
        let other_gens = s.list_agent_generations(&other, 10, None, None).unwrap();
        assert_eq!(
            other_gens[0].started_by.clone().unwrap().kind,
            StarterKind::Unknown
        );
    }

    #[test]
    fn a_catchup_launch_fills_nothing_from_today_but_keeps_a_recorded_start() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_ada",
            "Ada",
        );
        s.set_project_owner_by(&pid, &owner, Some(&ada)).unwrap();
        // No recorded start: catch-up, so no owner from today.
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g1",
            quark_systems::GenerationCause::Relaunch,
            None,
            AT,
            Some("claude"),
            None,
            true,
        )
        .unwrap();
        let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&bob),
                true,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            true,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(gens.len(), 2);
        assert_eq!(
            gens[1].accountable.as_ref().map(|a| a.source),
            Some(quark_systems::AccountableSource::NotKnown)
        );
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Bob")
        );
    }

    #[test]
    fn a_catchup_held_launch_fills_nothing_from_today_when_flushed() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_ada",
            "Ada",
        );
        s.set_project_owner_by(&p.id, &owner, Some(&ada)).unwrap();
        // Task row first, no start: the launch is held, as catch-up.
        let task = crate::engine::EngineTask {
            id: "eng_9".into(),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_9",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("claude"),
            None,
            true,
        )
        .unwrap();
        assert!(s
            .list_agent_generations(&p.id, 10, None, None)
            .unwrap()
            .is_empty());
        // Recording the task's start flushes the held launch:
        // still no owner from today.
        s.record_task_start(
            &p.id,
            "eng_9",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(
            gens[0].accountable.as_ref().map(|a| a.source),
            Some(quark_systems::AccountableSource::NotKnown)
        );
    }

    #[test]
    fn a_worker_without_a_recorded_person_names_the_person_who_asked_over_the_owner() {
        let s = Store::open_in_memory().unwrap();
        let pid = project_with_task(&s, "eng_1");
        let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_bob",
            "Bob",
        );
        s.set_project_owner_by(&pid, &owner, Some(&bob)).unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        let id = s
            .record_generation_start_by_person(
                &pid,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&ada),
                true,
            )
            .unwrap();
        s.record_worker_generation(
            &pid,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let gens = s.list_agent_generations(&pid, 10, None, None).unwrap();
        assert_eq!(
            gens[0].accountable.as_ref().map(|a| a.source),
            Some(quark_systems::AccountableSource::Asked)
        );
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Ada")
        );
    }

    #[test]
    fn a_coordinator_start_names_the_recorded_person_before_the_person_who_asked() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        s.set_project_attribution(&p.id, Some(&ada), &AccountableInput::Asked(&ada), None)
            .unwrap();
        let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
        let id = s
            .record_coordinator_start_by_person(
                &p.id,
                quark_systems::GenerationCause::Relaunch,
                Some(&bob),
                true,
            )
            .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            false,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(
            gens[0]
                .started_by
                .clone()
                .unwrap()
                .person
                .unwrap()
                .name
                .as_deref(),
            Some("Bob")
        );
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Ada")
        );
    }

    #[test]
    fn a_first_start_keeps_the_projects_device_id_beside_its_starter() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        let owner = super::super::owners::ProjectOwner::without_github(
            "https://id.example",
            "usr_ada",
            "Ada",
        );
        s.set_project_owner_by(&p.id, &owner, Some(&ada)).unwrap();
        s.set_project_attribution(
            &p.id,
            Some(&ada),
            &AccountableInput::Asked(&ada),
            Some("device_1"),
        )
        .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Spawn,
            None,
            true,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        // Accountable still comes from the owner, as before;
        // only the device id of the Project's start survives.
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Ada")
        );
        let device: Option<String> = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT provenance_device_id FROM agent_generations",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(device.as_deref(), Some("device_1"));
    }

    #[test]
    fn a_first_start_without_a_held_start_keeps_the_projects_device_in_the_early_return() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        // No owner: the early return takes the Project's
        // recorded accountable person.
        s.set_project_attribution(
            &p.id,
            Some(&ada),
            &AccountableInput::Asked(&ada),
            Some("device_1"),
        )
        .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Spawn,
            None,
            true,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Ada")
        );
        let device: Option<String> = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT provenance_device_id FROM agent_generations",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(device.as_deref(), Some("device_1"));
    }

    #[test]
    fn a_held_start_keeps_its_own_device_in_the_early_return() {
        for first_start in [true, false] {
            let s = Store::open_in_memory().unwrap();
            let p = s
                .create_project(quark_systems::CreateProject {
                    name: "p".into(),
                    ..Default::default()
                })
                .unwrap();
            let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
            s.set_project_attribution(
                &p.id,
                Some(&ada),
                &AccountableInput::Asked(&ada),
                Some("device_project"),
            )
            .unwrap();
            let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
            let id = s
                .record_generation_start(
                    &p.id,
                    &p.id,
                    quark_systems::GenerationCause::Relaunch,
                    StarterInput::Person(&bob),
                    &AccountableInput::Asked(&bob),
                    Some("device_held"),
                )
                .unwrap();
            s.record_coordinator_generation(
                &p.id,
                quark_systems::GenerationCause::Relaunch,
                Some(&id),
                first_start,
                false,
                Some("claude"),
                None,
            )
            .unwrap();
            let device: Option<String> = s
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT provenance_device_id FROM agent_generations",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(
                device.as_deref(),
                Some("device_held"),
                "first_start={first_start}"
            );
        }
    }

    #[test]
    fn a_coordinator_generation_with_no_held_start_and_not_a_first_start_has_no_device() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        s.set_project_attribution(
            &p.id,
            Some(&ada),
            &AccountableInput::Asked(&ada),
            Some("device_1"),
        )
        .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Relaunch,
            None,
            false,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let device: Option<String> = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT provenance_device_id FROM agent_generations",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(device, None);
    }

    #[test]
    fn a_coordinator_start_without_a_recorded_person_names_the_person_who_asked() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let bob = oidc("https://id.example", "usr_bob", Some("Bob"));
        let id = s
            .record_coordinator_start_by_person(
                &p.id,
                quark_systems::GenerationCause::Relaunch,
                Some(&bob),
                true,
            )
            .unwrap();
        s.record_coordinator_generation(
            &p.id,
            quark_systems::GenerationCause::Relaunch,
            Some(&id),
            false,
            false,
            Some("claude"),
            None,
        )
        .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(
            gens[0].accountable.as_ref().map(|a| a.source),
            Some(quark_systems::AccountableSource::Asked)
        );
        assert_eq!(
            gens[0]
                .accountable
                .as_ref()
                .and_then(|a| a.person.as_ref())
                .and_then(|p| p.name.as_deref()),
            Some("Bob")
        );
    }

    #[test]
    fn a_relaunch_without_a_held_start_keeps_no_device_from_the_task_start() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = oidc("https://id.example", "usr_ada", Some("Ada"));
        s.record_task_start(
            &p.id,
            "eng_1",
            StarterInput::Person(&ada),
            &AccountableInput::Asked(&ada),
            Some("device_1"),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_1",
            "g2",
            quark_systems::GenerationCause::Relaunch,
            None,
            AT,
            Some("claude"),
            None,
            false,
        )
        .unwrap();
        let device: Option<String> = s
            .read(|c| {
                Ok(c.query_row(
                    "SELECT provenance_device_id FROM agent_generations WHERE generation = 'g2'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(device, None);
    }

    #[test]
    fn harness_and_model_survive_being_held() {
        let s = Store::open_in_memory().unwrap();
        let p = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_worker_generation(
            &p.id,
            "eng_9",
            "g1",
            quark_systems::GenerationCause::Spawn,
            None,
            AT,
            Some("codex"),
            Some("gpt-x"),
            false,
        )
        .unwrap();
        assert!(s
            .list_agent_generations(&p.id, 10, None, None)
            .unwrap()
            .is_empty());
        s.record_task_start(
            &p.id,
            "eng_9",
            StarterInput::Coordinator,
            &AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_9".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("codex".into()),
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
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(&p.id, &crate::engine::FleetSnapshot { tasks: vec![task] })
            .unwrap();
        let gens = s.list_agent_generations(&p.id, 10, None, None).unwrap();
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].harness.as_deref(), Some("codex"));
        assert_eq!(gens[0].model.as_deref(), Some("gpt-x"));
    }
}
