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
    /// The declared person of a Quark without sign-in, because no
    /// proven asker and no owner were given. Nobody checked them.
    Declared,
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
            Self::Declared => "declared",
            Self::NotKnown => "not_known",
            Self::NotRecorded => "not_recorded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "asked" => Self::Asked,
            "owner" => Self::Owner,
            "declared" => Self::Declared,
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

    pub fn declared(person: Person) -> Self {
        Self {
            person: AuditPerson::from_person(&person),
            source: AccountableSource::Declared,
        }
    }

    pub fn owner(owner: &super::ProjectOwner) -> Self {
        Self {
            person: AuditPerson::from_owner(owner),
            source: AccountableSource::Owner,
        }
    }

    pub fn not_known() -> Self {
        Self {
            person: AuditPerson::default(),
            source: AccountableSource::NotKnown,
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
    /// The declared person of a Quark without sign-in, for an entry
    /// made by a caller. Only the writer's fallback uses it, after
    /// the Project's owner: a proven asker and an owner both win.
    /// `None` for Quark's own background work, which never names
    /// the declared person.
    pub declared: Option<Person>,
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
            declared: None,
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
        // Plain INSERT only: INSERT OR IGNORE / ON CONFLICT can consume a number for a skipped row, which the audit page shows as a missing entry.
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

    /// Fallback only: the Project's owner, then the declared person
    /// when the entry carries one (a caller-made entry on a Quark
    /// without sign-in), else not known. An explicit accountable
    /// person (even `NotKnown`) never reaches here.
    fn resolve_accountable(&self, tx: &Transaction) -> Result<Accountable> {
        if let Some(project_id) = &self.project_id {
            let owner: Option<super::ProjectOwner> = tx
                .query_row(
                    &format!("{} WHERE project_id = ?1", super::owners::OWNER_SELECT),
                    [project_id],
                    super::ProjectOwner::from_row,
                )
                .optional()?;
            if let Some(owner) = owner {
                return Ok(Accountable::owner(&owner));
            }
        }
        match &self.declared {
            Some(person) => Ok(Accountable::declared(person.clone())),
            None => Ok(Accountable::not_known()),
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

/// The newest `format_version` this build writes and understands.
/// A row with a higher version is returned with its common fields
/// and flagged (`unknown_format`), never guessed at.
pub const KNOWN_AUDIT_FORMAT_VERSION: i64 = 1;

/// Default retention: one year.
pub const AUDIT_RETENTION_DEFAULT_DAYS: i64 = 365;
/// Shortest and longest retention periods allowed.
pub const AUDIT_RETENTION_MIN_DAYS: i64 = 30;
pub const AUDIT_RETENTION_MAX_DAYS: i64 = 3650;

/// The SQL and bound parameters for one chunk of
/// [`Store::list_audit_log`]. All filters are bound values, never
/// text in SQL. The time bounds are first, wider text filters on
/// the `audit_log_ts` index (one day outside the range, in UTC:
/// an offset is at most 14 hours, so one day is enough); the
/// exact comparison as times happens in Rust. A bound that does
/// not fit (year 0000 / 9999) leaves the text filter out.
fn audit_list_chunk_sql(
    q: &AuditLogQuery,
    cursor: Option<i64>,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut conds: Vec<&str> = Vec::new();
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    macro_rules! push {
        ($cond:expr, $v:expr) => {
            conds.push($cond);
            params.push($v);
        };
    }
    if let Some(v) = &q.project_id {
        push!("project_id = ?", rusqlite::types::Value::Text(v.clone()));
    }
    if let Some(v) = &q.action {
        if let Some(prefix) = v.strip_suffix('.') {
            let escaped = prefix
                .chars()
                .map(|ch| match ch {
                    '\\' | '%' | '_' => format!("\\{ch}"),
                    other => other.to_string(),
                })
                .collect::<String>()
                // Keep the dot, so `audit.` matches only
                // `audit.*`, not `audit_log.*`.
                + ".%";
            push!(
                "action LIKE ? ESCAPE '\\'",
                rusqlite::types::Value::Text(escaped)
            );
        } else {
            push!("action = ?", rusqlite::types::Value::Text(v.clone()));
        }
    }
    if let Some(v) = &q.result {
        push!("result = ?", rusqlite::types::Value::Text(v.clone()));
    }
    if let Some(v) = &q.target_kind {
        push!("target_kind = ?", rusqlite::types::Value::Text(v.clone()));
    }
    if let Some(v) = &q.target_id {
        push!("target_id = ?", rusqlite::types::Value::Text(v.clone()));
    }
    if let (Some(issuer), Some(subject)) = (&q.issuer, &q.subject) {
        conds.push(
            "((actor_issuer = ? AND actor_subject = ?) \
             OR (accountable_issuer = ? AND accountable_subject = ?))",
        );
        params.extend([
            rusqlite::types::Value::Text(issuer.clone()),
            rusqlite::types::Value::Text(subject.clone()),
            rusqlite::types::Value::Text(issuer.clone()),
            rusqlite::types::Value::Text(subject.clone()),
        ]);
    }
    if let Some(v) = q.before {
        push!("seq < ?", rusqlite::types::Value::Integer(v));
    }
    if let Some(v) = q.after {
        push!("seq > ?", rusqlite::types::Value::Integer(v));
    }
    if let Some(from) = q.from {
        if let Some(bound) = padded_text_bound(from, -1) {
            push!("ts >= ?", rusqlite::types::Value::Text(bound));
        }
    }
    if let Some(to) = q.to {
        if let Some(bound) = padded_text_bound(to, 1) {
            push!("ts < ?", rusqlite::types::Value::Text(bound));
        }
    }
    if let Some(v) = cursor {
        if q.oldest_first {
            push!("seq > ?", rusqlite::types::Value::Integer(v));
        } else {
            push!("seq < ?", rusqlite::types::Value::Integer(v));
        }
    }
    let order = if q.oldest_first { "ASC" } else { "DESC" };
    let where_clause = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT seq, id, format_version, ts, project_id, action, result, \
         target_kind, target_id, actor_kind, actor_issuer, actor_subject, \
         actor_name, actor_email, actor_proof, actor_device_id, actor_id, \
         accountable_issuer, accountable_subject, accountable_name, \
         accountable_email, accountable_proof, accountable_source, \
         before_issuer, before_subject, before_proof, \
         after_issuer, after_subject, after_proof, count \
         FROM audit_log {where_clause} ORDER BY seq {order} LIMIT 500"
    );
    (sql, params)
}

/// The SQL and bound parameters for one deletion-by-age chunk
/// over `audit_log`: the `ts` text bound (one day beyond the
/// cutoff, in UTC) plus the `(ts, seq)` cursor, in `ts` order so
/// the `audit_log_ts` index serves the range.
fn audit_prune_audit_sql(
    text_bound: Option<&str>,
    last: Option<&(String, i64)>,
) -> (String, Vec<rusqlite::types::Value>) {
    match text_bound {
        Some(bound) => (
            "SELECT seq, id, ts FROM audit_log \
             WHERE ts < ?1 AND (?2 IS NULL OR ts > ?2 OR (ts = ?2 AND seq > ?3)) \
             ORDER BY ts ASC, seq ASC LIMIT 1000"
                .to_string(),
            vec![
                rusqlite::types::Value::Text(bound.to_string()),
                last.as_ref()
                    .map(|(ts, _)| rusqlite::types::Value::Text(ts.clone()))
                    .unwrap_or(rusqlite::types::Value::Null),
                last.as_ref()
                    .map(|(_, seq)| rusqlite::types::Value::Integer(*seq))
                    .unwrap_or(rusqlite::types::Value::Null),
            ],
        ),
        None => (
            "SELECT seq, id, ts FROM audit_log \
             WHERE (?1 IS NULL OR ts > ?1 OR (ts = ?1 AND seq > ?2)) \
             ORDER BY ts ASC, seq ASC LIMIT 1000"
                .to_string(),
            vec![
                last.as_ref()
                    .map(|(ts, _)| rusqlite::types::Value::Text(ts.clone()))
                    .unwrap_or(rusqlite::types::Value::Null),
                last.as_ref()
                    .map(|(_, seq)| rusqlite::types::Value::Integer(*seq))
                    .unwrap_or(rusqlite::types::Value::Null),
            ],
        ),
    }
}

/// The SQL and bound parameters for one deletion-by-age chunk
/// over `secret_audit`: the `ts` text bound plus the `id`
/// cursor, in `id` order.
fn audit_prune_legacy_sql(
    text_bound: Option<&str>,
    last_id: Option<i64>,
) -> (String, Vec<rusqlite::types::Value>) {
    match text_bound {
        Some(bound) => (
            "SELECT id, ts FROM secret_audit \
             WHERE ts < ?1 AND (?2 IS NULL OR id > ?2) \
             ORDER BY id ASC LIMIT 1000"
                .to_string(),
            vec![
                rusqlite::types::Value::Text(bound.to_string()),
                last_id
                    .map(rusqlite::types::Value::Integer)
                    .unwrap_or(rusqlite::types::Value::Null),
            ],
        ),
        None => (
            "SELECT id, ts FROM secret_audit \
             WHERE ?1 IS NULL OR id > ?1 \
             ORDER BY id ASC LIMIT 1000"
                .to_string(),
            vec![last_id
                .map(rusqlite::types::Value::Integer)
                .unwrap_or(rusqlite::types::Value::Null)],
        ),
    }
}

/// How long audit entries are kept: a number of days, or everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditRetention {
    Days(i64),
    KeepAll,
}

impl AuditRetention {
    pub fn as_days(self) -> Option<i64> {
        match self {
            Self::Days(d) => Some(d),
            Self::KeepAll => None,
        }
    }
}

/// One audit entry, as read back. Person fields use the same shape
/// for actor and accountable person (issuer, subject, name, email,
/// proof); a `proof` of `declared` means not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLogEntry {
    pub seq: i64,
    pub id: String,
    pub format_version: i64,
    /// True when `format_version` is newer than this build knows.
    pub unknown_format: bool,
    pub ts: String,
    pub project_id: Option<String>,
    pub action: String,
    pub result: String,
    pub target_kind: String,
    pub target_id: String,
    pub actor_kind: String,
    pub actor: AuditPerson,
    pub actor_device_id: Option<String>,
    pub actor_id: Option<String>,
    pub accountable: AuditPerson,
    pub accountable_source: String,
    pub before: Option<TiePerson>,
    pub after: Option<TiePerson>,
    pub count: Option<i64>,
}

/// What age-based deletion has removed in total. Holds no person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditPruneMark {
    pub max_deleted_seq: i64,
    pub latest_deleted_ts: String,
    pub total_deleted: i64,
    pub pruned_at: String,
}

/// Filters for [`Store::list_audit_log`]. All values are bound
/// parameters, never text in SQL. `from`/`to` are compared as times,
/// so stored timestamps in different RFC 3339 shapes compare right.
#[derive(Debug, Clone, Default)]
pub struct AuditLogQuery {
    pub oldest_first: bool,
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub limit: usize,
    pub project_id: Option<String>,
    pub action: Option<String>,
    pub result: Option<String>,
    pub target_kind: Option<String>,
    pub target_id: Option<String>,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub from: Option<time::OffsetDateTime>,
    pub to: Option<time::OffsetDateTime>,
}

/// One page of audit entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLogPage {
    pub entries: Vec<AuditLogEntry>,
    /// More entries match beyond this page.
    pub has_more: bool,
    /// The last `seq` returned, when `has_more`: page on with
    /// `before` (newest first) or `after` (oldest first).
    pub next_cursor: Option<i64>,
}

fn parse_ts(s: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

fn format_ts(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .expect("UTC formats")
}

/// A text bound one day `days` from `t`, in UTC, or `None` when
/// that does not fit in the type (year 0000 minus a day, year
/// 9999 plus a day). The caller then leaves the text filter out
/// and the exact comparison as times decides; nothing panics
/// under the store lock.
fn padded_text_bound(t: time::OffsetDateTime, days: i64) -> Option<String> {
    let shifted = if days >= 0 {
        t.checked_add(time::Duration::days(days))
    } else {
        t.checked_sub(time::Duration::days(-days))
    }?;
    let shifted = shifted.to_offset(time::UtcOffset::UTC);
    // RFC 3339 formatting only fits years 0..=9999.
    if !(0..=9999).contains(&shifted.year()) {
        return None;
    }
    Some(format_ts(shifted))
}

fn stored_retention(tx: &Transaction) -> Result<Option<i64>> {
    // None in the row means keep everything; no row means the default.
    Ok(tx
        .query_row(
            "SELECT audit_log_retention_days FROM preferences WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(Some(AUDIT_RETENTION_DEFAULT_DAYS)))
}

fn retention_from_stored(stored: Option<i64>) -> Result<AuditRetention> {
    match stored {
        None => Ok(AuditRetention::KeepAll),
        Some(d) if (AUDIT_RETENTION_MIN_DAYS..=AUDIT_RETENTION_MAX_DAYS).contains(&d) => {
            Ok(AuditRetention::Days(d))
        }
        Some(d) => Err(crate::store::StoreError::Invalid(format!(
            "stored audit log retention {d} days is outside {AUDIT_RETENTION_MIN_DAYS}..={AUDIT_RETENTION_MAX_DAYS}"
        ))),
    }
}

impl Store {
    /// The stored retention period, validated. An unreadable or
    /// out-of-range stored value is an error, never a fallback.
    pub fn audit_retention(&self) -> Result<AuditRetention> {
        self.read(|c| {
            let stored: Option<Option<i64>> = c
                .query_row(
                    "SELECT audit_log_retention_days FROM preferences WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            retention_from_stored(stored.unwrap_or(Some(AUDIT_RETENTION_DEFAULT_DAYS)))
        })
    }

    /// The stored retention period as written (`None` = keep
    /// everything), without range validation: for reporting only.
    pub fn audit_retention_raw(&self) -> Result<Option<i64>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT audit_log_retention_days FROM preferences WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(Some(AUDIT_RETENTION_DEFAULT_DAYS)))
        })
    }

    /// Changes the retention period and records the change in the
    /// same transaction. `make_entry` receives the old and new
    /// period (days, or `None` for keep everything) and builds the
    /// `audit_log.change_retention` entry, so actor and accountable
    /// come from the caller exactly as elsewhere. A new period
    /// outside 30..=3650 days is refused and changes nothing.
    pub fn change_audit_retention(
        &self,
        new: Option<i64>,
        make_entry: impl FnOnce(Option<i64>, Option<i64>) -> AuditEntry,
    ) -> Result<AuditRetention> {
        if let Some(d) = new {
            if !(AUDIT_RETENTION_MIN_DAYS..=AUDIT_RETENTION_MAX_DAYS).contains(&d) {
                return Err(crate::store::StoreError::Invalid(format!(
                    "audit log retention {d} days is outside {AUDIT_RETENTION_MIN_DAYS}..={AUDIT_RETENTION_MAX_DAYS}"
                )));
            }
        }
        self.write(|tx, _events| {
            let old = stored_retention(tx)?;
            let entry = make_entry(old, new);
            Self::record_audit_in_tx(tx, &entry)?;
            tx.execute(
                "INSERT INTO preferences (id, audit_log_retention_days, updated_at) \
                 VALUES (1, ?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET \
                   audit_log_retention_days = excluded.audit_log_retention_days, \
                   updated_at = excluded.updated_at",
                rusqlite::params![new, crate::now_rfc3339()],
            )?;
            retention_from_stored(new)
        })
    }

    /// The prune checkpoint, if anything has ever been deleted by age.
    pub fn audit_prune_mark(&self) -> Result<Option<AuditPruneMark>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT max_deleted_seq, latest_deleted_ts, total_deleted, pruned_at \
                 FROM audit_log_prune WHERE id = 1",
                [],
                |r| {
                    Ok(AuditPruneMark {
                        max_deleted_seq: r.get(0)?,
                        latest_deleted_ts: r.get(1)?,
                        total_deleted: r.get(2)?,
                        pruned_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
    }

    /// Deletes up to `batch` entries older than the retention period
    /// from each of `audit_log` and `secret_audit`, in the same
    /// transaction, and updates the prune checkpoint in that
    /// transaction. Returns how many rows were deleted in both
    /// tables together (the checkpoint counts only `audit_log`).
    ///
    /// Times are compared as times. Rows with an unparseable or
    /// future timestamp are never deleted. If the cutoff is later
    /// than the newest entry, nothing is deleted: in a Quark that
    /// nobody uses, old entries stay until the next entry is
    /// written. The guard only holds while no entry has been
    /// written with the wrong clock: if the clock runs years
    /// ahead and something is recorded, older entries are
    /// deleted. An invalid
    /// stored period deletes nothing and warns. A failure rolls the
    /// whole batch back.
    pub fn prune_audit_log_batch(&self, now: time::OffsetDateTime, batch: usize) -> Result<usize> {
        let batch = batch.max(1);
        self.write(|tx, _events| {
            let retention = match retention_from_stored(stored_retention(tx)?) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(error = %e, "audit log retention is invalid; deleting nothing");
                    return Ok(0);
                }
            };
            let AuditRetention::Days(days) = retention else {
                return Ok(0);
            };
            // Checked: a `now` at the edge of the type must not
            // panic under the store lock. (In practice `now` is
            // the current time; the guard is for the same reason
            // as the text bounds below.)
            let Some(cutoff) = now.checked_sub(time::Duration::days(days)) else {
                return Ok(0);
            };
            if cutoff >= now {
                return Ok(0);
            }
            // Clock guard: a cutoff later than the newest entry
            // would delete everything; delete nothing while that
            // holds (it stops holding once an entry is written
            // with the wrong clock). The
            // newest timestamp is taken from the `ts` index (the
            // largest text), falling back to a bounded tail scan
            // when that one does not parse, so the guard never
            // scans the whole log on every batch.
            let newest: Option<time::OffsetDateTime> = {
                let top: Option<String> = tx
                    .query_row(
                        "SELECT ts FROM audit_log ORDER BY ts DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?;
                match top.as_deref().and_then(parse_ts) {
                    Some(at) => Some(at),
                    None => {
                        let mut stmt =
                            tx.prepare("SELECT ts FROM audit_log ORDER BY seq DESC LIMIT 100")?;
                        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                        let mut newest = None;
                        for row in rows {
                            if let Some(at) = parse_ts(&row?) {
                                newest =
                                    Some(newest.map_or(at, |n: time::OffsetDateTime| n.max(at)));
                            }
                        }
                        newest
                    }
                }
            };
            if newest.is_some_and(|n| cutoff > n) {
                tracing::warn!("audit log cutoff is later than the newest entry; deleting nothing");
                return Ok(0);
            }
            // First, wider filter in SQL on the `audit_log_ts`
            // index: text comparison against the date one day
            // beyond the cutoff. An offset is at most 14 hours, so
            // one day is enough for every row whose time is before
            // the cutoff to have text before the bound, and for
            // every row with text at or after the bound to have a
            // time after the cutoff. The exact comparison as
            // times below then decides. Without this, a log with
            // little or nothing old enough would be read and
            // parsed whole under the store lock.
            // If the padded bound does not fit, leave the text
            // filter out and let the exact comparison decide.
            let text_bound = padded_text_bound(cutoff, 1);
            // Oldest by time first, in `ts` order so the
            // `audit_log_ts` index serves the range instead of
            // scanning the table by `seq`; the `(ts, seq)` cursor
            // makes the next chunk start after the last row seen,
            // so unparseable rows are not refetched. The exact
            // comparison as times decides (unparseable and
            // future rows are skipped, not deleted).
            let mut doomed: Vec<(i64, String, time::OffsetDateTime)> = Vec::new();
            let mut last: Option<(String, i64)> = None;
            while doomed.len() < batch {
                let (sql, params) = audit_prune_audit_sql(text_bound.as_deref(), last.as_ref());
                let mut stmt = tx.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                let mut scanned = 0;
                for row in rows {
                    let (seq, id, ts) = row?;
                    scanned += 1;
                    last = Some((ts.clone(), seq));
                    if let Some(at) = parse_ts(&ts) {
                        if at < cutoff && at <= now {
                            doomed.push((seq, id, at));
                        }
                    }
                    if doomed.len() >= batch {
                        break;
                    }
                }
                if scanned < 1000 {
                    break;
                }
            }
            // `secret_audit` goes in the same transaction: opening
            // the database copies back any of its rows missing from
            // `audit_log`, so deleting only from `audit_log` would
            // resurrect them.
            // Bounded to `batch` per lock acquisition, like the
            // `audit_log` scan above; any remainder goes on the
            // next pass.
            let mut legacy_doomed: Vec<i64> = Vec::new();
            {
                let mut last_id: Option<i64> = None;
                while legacy_doomed.len() < batch {
                    let (sql, params) = audit_prune_legacy_sql(text_bound.as_deref(), last_id);
                    let mut stmt = tx.prepare(&sql)?;
                    let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?;
                    let mut scanned = 0;
                    for row in rows {
                        let (id, ts) = row?;
                        scanned += 1;
                        last_id = Some(id);
                        if let Some(at) = parse_ts(&ts) {
                            if at < cutoff && at <= now {
                                legacy_doomed.push(id);
                            }
                        }
                        if legacy_doomed.len() >= batch {
                            break;
                        }
                    }
                    if scanned < 1000 {
                        break;
                    }
                }
            }
            for (seq, _, _) in &doomed {
                tx.execute(
                    "DELETE FROM audit_log WHERE seq = ?1",
                    rusqlite::params![seq],
                )?;
            }
            // The legacy mirror of each deleted entry, by its
            // `backfill-<id>` identity, in this same transaction:
            // an independent `secret_audit` batch (ordered by id,
            // not by time) could leave a mirror behind while its
            // entry goes, and the next open would copy it back.
            for (_, id, _) in &doomed {
                // Only `backfill-<n>` entries have a legacy
                // mirror; delete it by its integer primary key
                // instead of scanning `secret_audit` per entry.
                if let Some(n) = id
                    .strip_prefix("backfill-")
                    .and_then(|n| n.parse::<i64>().ok())
                {
                    tx.execute(
                        "DELETE FROM secret_audit WHERE id = ?1",
                        rusqlite::params![n],
                    )?;
                }
            }
            for id in &legacy_doomed {
                tx.execute(
                    "DELETE FROM secret_audit WHERE id = ?1",
                    rusqlite::params![id],
                )?;
            }
            if !doomed.is_empty() {
                let max_seq = doomed.iter().map(|(s, _, _)| *s).max().unwrap();
                let newest_deleted = doomed.iter().map(|(_, _, at)| *at).max().unwrap();
                let (prev_max, prev_ts, prev_total) = tx
                    .query_row(
                        "SELECT max_deleted_seq, latest_deleted_ts, total_deleted \
                         FROM audit_log_prune WHERE id = 1",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?
                    .unwrap_or((0, String::new(), 0));
                let latest = match parse_ts(&prev_ts) {
                    Some(prev) if prev > newest_deleted => prev_ts,
                    _ => format_ts(newest_deleted),
                };
                tx.execute(
                    "INSERT INTO audit_log_prune \
                     (id, max_deleted_seq, latest_deleted_ts, total_deleted, pruned_at) \
                     VALUES (1, ?1, ?2, ?3, ?4) \
                     ON CONFLICT(id) DO UPDATE SET \
                       max_deleted_seq = excluded.max_deleted_seq, \
                       latest_deleted_ts = excluded.latest_deleted_ts, \
                       total_deleted = excluded.total_deleted, \
                       pruned_at = excluded.pruned_at",
                    rusqlite::params![
                        max_seq.max(prev_max),
                        latest,
                        prev_total + doomed.len() as i64,
                        format_ts(now)
                    ],
                )?;
            }
            // Rows deleted in both tables (the checkpoint counts
            // only `audit_log` rows).
            Ok(doomed.len() + legacy_doomed.len())
        })
    }

    /// One page of audit entries matching `q`. Rows are scanned in
    /// `seq` order in chunks, so entries arriving between pages
    /// (higher `seq`) never repeat or shift a page already started
    /// from a cursor.
    pub fn list_audit_log(&self, q: &AuditLogQuery) -> Result<AuditLogPage> {
        self.read(|c| {
            let mut collected: Vec<AuditLogEntry> = Vec::new();
            let mut cursor: Option<i64> = None;
            while collected.len() <= q.limit {
                let (sql, chunk_params) = audit_list_chunk_sql(q, cursor);
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk_params), |r| {
                    let tie =
                        |i: usize, s: usize, p: usize| -> rusqlite::Result<Option<TiePerson>> {
                            let issuer: Option<String> = r.get(i)?;
                            let subject: Option<String> = r.get(s)?;
                            let proof: Option<String> = r.get(p)?;
                            if issuer.is_none() && subject.is_none() && proof.is_none() {
                                Ok(None)
                            } else {
                                Ok(Some(TiePerson {
                                    issuer,
                                    subject,
                                    proof,
                                }))
                            }
                        };
                    Ok(AuditLogEntry {
                        seq: r.get(0)?,
                        id: r.get(1)?,
                        format_version: r.get(2)?,
                        unknown_format: false,
                        ts: r.get(3)?,
                        project_id: r.get(4)?,
                        action: r.get(5)?,
                        result: r.get(6)?,
                        target_kind: r.get(7)?,
                        target_id: r.get(8)?,
                        actor_kind: r.get(9)?,
                        actor: AuditPerson {
                            issuer: r.get(10)?,
                            subject: r.get(11)?,
                            name: r.get(12)?,
                            email: r.get(13)?,
                            proof: r.get(14)?,
                        },
                        actor_device_id: r.get(15)?,
                        actor_id: r.get(16)?,
                        accountable: AuditPerson {
                            issuer: r.get(17)?,
                            subject: r.get(18)?,
                            name: r.get(19)?,
                            email: r.get(20)?,
                            proof: r.get(21)?,
                        },
                        accountable_source: r.get(22)?,
                        before: tie(23, 24, 25)?,
                        after: tie(26, 27, 28)?,
                        count: r.get(29)?,
                    })
                })?;
                let mut scanned = 0;
                for row in rows {
                    let mut entry = row?;
                    scanned += 1;
                    cursor = Some(entry.seq);
                    entry.unknown_format = entry.format_version > KNOWN_AUDIT_FORMAT_VERSION;
                    if (q.from.is_some() || q.to.is_some()) && parse_ts(&entry.ts).is_none() {
                        continue;
                    }
                    if let Some(from) = q.from {
                        if parse_ts(&entry.ts).is_none_or(|at| at < from) {
                            continue;
                        }
                    }
                    if let Some(to) = q.to {
                        if parse_ts(&entry.ts).is_none_or(|at| at >= to) {
                            continue;
                        }
                    }
                    collected.push(entry);
                    if collected.len() > q.limit {
                        break;
                    }
                }
                if scanned < 500 {
                    break;
                }
            }
            let has_more = collected.len() > q.limit;
            collected.truncate(q.limit);
            let next_cursor = if has_more {
                collected.last().map(|e| e.seq)
            } else {
                None
            };
            Ok(AuditLogPage {
                entries: collected,
                has_more,
                next_cursor,
            })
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

    fn insert_at(
        store: &Store,
        ts: &str,
        action: &str,
        result: &str,
        target_kind: &str,
        target_id: &str,
    ) -> i64 {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO audit_log (format_version, id, ts, project_id, action, result, \
             target_kind, target_id, actor_kind, accountable_source) \
             VALUES (1, ?1, ?2, 'proj_1', ?3, ?4, ?5, ?6, 'unknown', 'not_known')",
            rusqlite::params![
                format!("id_{ts}_{target_id}"),
                ts,
                action,
                result,
                target_kind,
                target_id
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn query(limit: usize) -> AuditLogQuery {
        AuditLogQuery {
            limit,
            ..Default::default()
        }
    }

    #[test]
    fn listing_is_newest_first_by_default_and_oldest_on_request() {
        let store = Store::open_in_memory().unwrap();
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        insert_at(
            &store,
            "2026-12-02T00:00:00Z",
            "secret.delete",
            "done",
            "project_secret",
            "sec_2",
        );
        let page = store.list_audit_log(&query(10)).unwrap();
        assert_eq!(
            page.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![2, 1]
        );
        let page = store
            .list_audit_log(&AuditLogQuery {
                oldest_first: true,
                ..query(10)
            })
            .unwrap();
        assert_eq!(
            page.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn paging_by_seq_is_stable_when_new_entries_arrive() {
        let store = Store::open_in_memory().unwrap();
        for i in 1..=5 {
            insert_at(
                &store,
                &format!("2026-12-0{i}T00:00:00Z"),
                "secret.create",
                "done",
                "project_secret",
                &format!("sec_{i}"),
            );
        }
        let first = store.list_audit_log(&query(2)).unwrap();
        assert_eq!(
            first.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![5, 4]
        );
        assert!(first.has_more);
        assert_eq!(first.next_cursor, Some(4));
        // A new entry arrives between pages.
        insert_at(
            &store,
            "2026-12-06T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_6",
        );
        let second = store
            .list_audit_log(&AuditLogQuery {
                before: first.next_cursor,
                ..query(2)
            })
            .unwrap();
        assert_eq!(
            second.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![3, 2],
            "no repeat, no skip, and the new entry does not shift the page"
        );
    }

    #[test]
    fn filters_match_exactly_and_by_domain() {
        let store = Store::open_in_memory().unwrap();
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        insert_at(
            &store,
            "2026-12-01T01:00:00Z",
            "credential.create",
            "done",
            "project_credential",
            "cred_1",
        );
        insert_at(
            &store,
            "2026-12-01T02:00:00Z",
            "secret.delete",
            "failed",
            "project_secret",
            "sec_1",
        );
        let by_domain = store
            .list_audit_log(&AuditLogQuery {
                action: Some("secret.".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_domain.entries.len(), 2);
        let exact = store
            .list_audit_log(&AuditLogQuery {
                action: Some("secret.delete".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(exact.entries.len(), 1);
        // A domain keeps its dot: `secret.` must not match
        // `secret_audit.*` (or any longer name sharing the stem).
        insert_at(
            &store,
            "2026-12-01T03:00:00Z",
            "secret_audit.x",
            "done",
            "project_secret",
            "sec_9",
        );
        let by_domain = store
            .list_audit_log(&AuditLogQuery {
                action: Some("secret.".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_domain.entries.len(), 2, "only secret.* actions");
        assert_eq!(exact.entries[0].result, "failed");
        let by_result = store
            .list_audit_log(&AuditLogQuery {
                result: Some("failed".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_result.entries.len(), 1);
        let by_target = store
            .list_audit_log(&AuditLogQuery {
                target_kind: Some("project_secret".into()),
                target_id: Some("sec_1".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_target.entries.len(), 2);
        // Injection-like text is a bound value, not SQL.
        let none = store
            .list_audit_log(&AuditLogQuery {
                action: Some("secret.create' OR '1'='1".into()),
                ..query(10)
            })
            .unwrap();
        assert!(none.entries.is_empty());
    }

    #[test]
    fn person_filter_matches_actor_or_accountable_and_times_compare_as_times() {
        let store = Store::open_in_memory().unwrap();
        store
            .record_audit(
                &AuditEntry::new("secret.create", "project_secret", "sec_1")
                    .by_person(person(), None),
            )
            .unwrap();
        let mut accountable =
            AuditEntry::new("secret.create", "project_secret", "sec_2").by_person(person(), None);
        accountable.accountable = Some(Accountable {
            person: AuditPerson {
                issuer: Some("https://id.example".into()),
                subject: Some("sub_accountable".into()),
                name: None,
                email: None,
                proof: Some("oidc".into()),
            },
            source: AccountableSource::Asked,
        });
        store.record_audit(&accountable).unwrap();
        let by_actor = store
            .list_audit_log(&AuditLogQuery {
                issuer: Some("https://id.example".into()),
                subject: Some("sub_1".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_actor.entries.len(), 2, "both entries have this actor");
        let by_accountable = store
            .list_audit_log(&AuditLogQuery {
                issuer: Some("https://id.example".into()),
                subject: Some("sub_accountable".into()),
                ..query(10)
            })
            .unwrap();
        assert_eq!(by_accountable.entries.len(), 1);
        // Same instant written with an offset, not Z: compared as
        // times, so the range includes it.
        insert_at(
            &store,
            "2026-12-01T01:00:00+01:00",
            "secret.set",
            "done",
            "project_secret",
            "sec_3",
        );
        let ranged = store
            .list_audit_log(&AuditLogQuery {
                from: Some(
                    time::OffsetDateTime::parse(
                        "2026-12-01T00:00:00Z",
                        &time::format_description::well_known::Rfc3339,
                    )
                    .unwrap(),
                ),
                to: Some(
                    time::OffsetDateTime::parse(
                        "2026-12-01T00:00:01Z",
                        &time::format_description::well_known::Rfc3339,
                    )
                    .unwrap(),
                ),
                ..query(10)
            })
            .unwrap();
        assert_eq!(
            ranged.entries.len(),
            1,
            "offset form of 00:00:00Z is in range"
        );
        assert_eq!(ranged.entries[0].target_id, "sec_3");
    }

    #[test]
    fn newer_format_is_flagged_and_declared_and_refusals_come_through() {
        let store = Store::open_in_memory().unwrap();
        let declared = Person {
            issuer: "urn:quark:instance:inst_1".into(),
            subject: "rand_1".into(),
            name: None,
            email: None,
            proof: crate::person::Proof::Declared,
        };
        let mut e = AuditEntry::new("auth.refuse", "auth_attempt", "oidc_missing")
            .by_person(declared, None)
            .with_result(AuditResult::Refused)
            .with_count(7);
        e.accountable = Some(Accountable {
            person: AuditPerson::default(),
            source: AccountableSource::NotKnown,
        });
        store.record_audit(&e).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE audit_log SET format_version = 99 WHERE target_id = 'oidc_missing'",
                [],
            )
            .unwrap();
        }
        let page = store.list_audit_log(&query(10)).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert!(page.entries[0].unknown_format);
        assert_eq!(page.entries[0].format_version, 99);
        assert_eq!(page.entries[0].actor.proof.as_deref(), Some("declared"));
        assert_eq!(page.entries[0].count, Some(7));
    }

    #[test]
    fn retention_defaults_to_365_and_a_change_is_recorded_in_the_same_transaction() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.audit_retention().unwrap(), AuditRetention::Days(365));
        let changed = store
            .change_audit_retention(Some(90), |_old, _new| {
                AuditEntry::new(
                    "audit_log.change_retention",
                    "audit_log",
                    "retention:365->90",
                )
                .with_result(AuditResult::Done)
            })
            .unwrap();
        assert_eq!(changed, AuditRetention::Days(90));
        assert_eq!(store.audit_retention().unwrap(), AuditRetention::Days(90));
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "audit_log.change_retention");
        // Out of range: refused, nothing changes.
        assert!(store
            .change_audit_retention(Some(10), |_, _| {
                AuditEntry::new("audit_log.change_retention", "audit_log", "x")
            })
            .is_err());
        assert_eq!(store.audit_retention().unwrap(), AuditRetention::Days(90));
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
        // Keep everything.
        store
            .change_audit_retention(None, |_, _| {
                AuditEntry::new(
                    "audit_log.change_retention",
                    "audit_log",
                    "retention:90->keep_all",
                )
            })
            .unwrap();
        assert_eq!(store.audit_retention().unwrap(), AuditRetention::KeepAll);
    }

    fn at(s: &str) -> time::OffsetDateTime {
        time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).unwrap()
    }

    #[test]
    fn prune_deletes_just_past_the_limit_in_both_tables_and_stays_deleted_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        {
            let store = Store::open(&path).unwrap();
            store
                .change_audit_retention(Some(30), |_, _| {
                    AuditEntry::new(
                        "audit_log.change_retention",
                        "audit_log",
                        "retention:365->30",
                    )
                })
                .unwrap();
            insert_at(
                &store,
                "2026-12-31T00:00:00Z",
                "secret.create",
                "done",
                "project_secret",
                "old_kept",
            );
            insert_at(
                &store,
                "2026-11-30T00:00:00Z",
                "secret.create",
                "done",
                "project_secret",
                "old_gone",
            );
            insert_at(
                &store,
                "2027-01-15T00:00:00Z",
                "secret.create",
                "done",
                "project_secret",
                "new",
            );
            {
                let conn = store.conn.lock().unwrap();
                conn.execute(
                    "INSERT INTO secret_audit (ts, project_id, kind, action, secret_name, \
                     person_known, provenance_kind) VALUES \
                     ('2026-11-30T00:00:00Z', NULL, 'account_key', 'deleted', 'acct_1', 0, 'unknown'), \
                     ('2027-01-15T00:00:00Z', NULL, 'account_key', 'deleted', 'acct_2', 0, 'unknown')",
                    [],
                )
                .unwrap();
            }
            // Cutoff for now=2027-01-01 minus 30 days is 2026-12-02:
            // the 2026-12-31 and 2027-01-15 entries stay, the
            // 2026-11-30 entry and its legacy mirror go.
            assert_eq!(
                store
                    .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 10)
                    .unwrap(),
                2
            );
            let mark = store.audit_prune_mark().unwrap().unwrap();
            assert_eq!(mark.total_deleted, 1);
            assert_eq!(mark.latest_deleted_ts, "2026-11-30T00:00:00Z");
            let rows = store.audit_log_rows_for_tests().unwrap();
            assert_eq!(
                rows.iter()
                    .map(|r| r.target_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["retention:365->30", "old_kept", "new"]
            );
        }
        // Reopening must not copy the deleted legacy row back. The
        // newer legacy row (still in `secret_audit`) is backfilled
        // as it should be: it was never in `audit_log`.
        let store = Store::open(&path).unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().any(|r| r.target_id == "acct_2"));
        assert!(!rows.iter().any(|r| r.target_id == "acct_1"));
        assert_eq!(store.audit_prune_mark().unwrap().unwrap().total_deleted, 1);
    }

    #[test]
    fn prune_batches_and_keep_all_deletes_nothing() {
        let store = Store::open_in_memory().unwrap();
        store
            .change_audit_retention(Some(30), |_, _| {
                AuditEntry::new(
                    "audit_log.change_retention",
                    "audit_log",
                    "retention:365->30",
                )
            })
            .unwrap();
        for i in 0..5 {
            insert_at(
                &store,
                "2026-01-01T00:00:00Z",
                "secret.create",
                "done",
                "project_secret",
                &format!("sec_{i}"),
            );
        }
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 2)
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 2)
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 2)
                .unwrap(),
            1
        );
        assert_eq!(store.audit_prune_mark().unwrap().unwrap().total_deleted, 5);
        store
            .change_audit_retention(None, |_, _| {
                AuditEntry::new(
                    "audit_log.change_retention",
                    "audit_log",
                    "retention:30->keep_all",
                )
            })
            .unwrap();
        insert_at(
            &store,
            "2026-01-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "kept",
        );
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 10)
                .unwrap(),
            0
        );
    }

    #[test]
    fn prune_uses_time_not_text_for_offset_timestamps() {
        let store = Store::open_in_memory().unwrap();
        store
            .change_audit_retention(Some(30), |_, _| {
                AuditEntry::new(
                    "audit_log.change_retention",
                    "audit_log",
                    "retention:365->30",
                )
            })
            .unwrap();
        // Cutoff for now 2027-01-01 minus 30 days: 2026-12-02T00:00:00Z.
        // Exactly at the cutoff, written with -12:00: kept.
        insert_at(
            &store,
            "2026-12-02T12:00:00-12:00",
            "secret.create",
            "done",
            "project_secret",
            "at_cutoff",
        );
        // Before the cutoff, written with +14:00: deleted.
        insert_at(
            &store,
            "2026-12-01T23:59:59+14:00",
            "secret.create",
            "done",
            "project_secret",
            "before_cutoff",
        );
        // After the cutoff, written with -14:00: kept.
        insert_at(
            &store,
            "2026-12-02T12:00:00-14:00",
            "secret.create",
            "done",
            "project_secret",
            "after_cutoff",
        );
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 10)
                .unwrap(),
            1
        );
        let ids: Vec<String> = store
            .audit_log_rows_for_tests()
            .unwrap()
            .into_iter()
            .map(|r| r.target_id)
            .collect();
        assert!(ids.contains(&"at_cutoff".to_string()));
        assert!(!ids.contains(&"before_cutoff".to_string()));
        assert!(ids.contains(&"after_cutoff".to_string()));
    }

    #[test]
    fn time_range_uses_time_not_text_for_offset_timestamps() {
        let store = Store::open_in_memory().unwrap();
        // Exactly at `from`, written with +14:00: included.
        insert_at(
            &store,
            "2026-12-01T14:00:00+14:00",
            "secret.set",
            "done",
            "project_secret",
            "at_from",
        );
        // Exactly at `to`, written with -12:00: excluded.
        insert_at(
            &store,
            "2026-12-01T12:00:00-12:00",
            "secret.set",
            "done",
            "project_secret",
            "at_to",
        );
        // After `to`, written with -12:00: excluded.
        insert_at(
            &store,
            "2026-12-01T23:00:00-12:00",
            "secret.set",
            "done",
            "project_secret",
            "after_to",
        );
        let page = store
            .list_audit_log(&AuditLogQuery {
                from: Some(at("2026-12-01T00:00:00Z")),
                to: Some(at("2026-12-02T00:00:00Z")),
                ..query(10)
            })
            .unwrap();
        assert_eq!(
            page.entries
                .iter()
                .map(|e| e.target_id.as_str())
                .collect::<Vec<_>>(),
            vec!["at_from"]
        );
    }

    #[test]
    fn time_range_bounds_with_offsets_keep_the_same_instant() {
        let store = Store::open_in_memory().unwrap();
        // The same instant as `from` (2026-12-01T10:00:00Z),
        // written with -12:00: included.
        insert_at(
            &store,
            "2026-11-30T22:00:00-12:00",
            "secret.set",
            "done",
            "project_secret",
            "at_from_offset",
        );
        // Before `from`: excluded.
        insert_at(
            &store,
            "2026-12-01T09:59:59Z",
            "secret.set",
            "done",
            "project_secret",
            "before_from",
        );
        // Inside the range, written with +14:00: included.
        insert_at(
            &store,
            "2026-12-02T02:00:00+14:00",
            "secret.set",
            "done",
            "project_secret",
            "inside_offset",
        );
        // The same instant as `to` (2026-12-02T12:00:00Z),
        // written with +14:00: excluded.
        insert_at(
            &store,
            "2026-12-03T02:00:00+14:00",
            "secret.set",
            "done",
            "project_secret",
            "at_to_offset",
        );
        let page = store
            .list_audit_log(&AuditLogQuery {
                from: Some(at("2026-12-02T00:00:00+14:00")),
                to: Some(at("2026-12-02T00:00:00-12:00")),
                ..query(10)
            })
            .unwrap();
        assert_eq!(
            page.entries
                .iter()
                .map(|e| e.target_id.as_str())
                .collect::<Vec<_>>(),
            vec!["inside_offset", "at_from_offset"]
        );
    }

    #[test]
    fn prune_deletes_the_legacy_mirror_of_each_entry_in_the_same_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        {
            let store = Store::open(&path).unwrap();
            // Legacy rows out of id/time order: id 1 is the newer
            // one, id 2 the older one.
            {
                let conn = store.conn.lock().unwrap();
                conn.execute(
                    "INSERT INTO secret_audit (ts, project_id, kind, action, secret_name, \
                     person_known, provenance_kind) VALUES \
                     ('2027-01-15T00:00:00Z', NULL, 'account_key', 'deleted', 'acct_new', 0, 'unknown'), \
                     ('2027-01-05T00:00:00Z', NULL, 'account_key', 'deleted', 'acct_old', 0, 'unknown')",
                    [],
                )
                .unwrap();
            }
            drop(store);
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 2);
        // Set the period directly, so no (older) retention entry
        // competes for the first batch.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO preferences (id, audit_log_retention_days, updated_at) \
                 VALUES (1, 30, '2027-02-01T00:00:00Z') \
                 ON CONFLICT(id) DO UPDATE SET audit_log_retention_days = 30",
                [],
            )
            .unwrap();
        }
        // A recent entry, so the clock guard (cutoff later than
        // the newest entry) does not stop the prune.
        insert_at(
            &store,
            "2027-02-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "recent",
        );
        // One audit row per batch: the older audit entry (acct_old,
        // legacy id 2) goes first, with its own mirror. The
        // independent legacy sweep may also clear the other
        // mirror in the same call: safe, because its audit entry
        // still exists, so reopening copies nothing back.
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-03-01T00:00:00Z"), 1)
                .unwrap(),
            2
        );
        {
            let conn = store.conn.lock().unwrap();
            let legacy: Vec<String> = conn
                .prepare("SELECT secret_name FROM secret_audit ORDER BY id")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(!legacy.contains(&"acct_old".to_string()));
        }
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-03-01T00:00:00Z"), 1)
                .unwrap(),
            1
        );
        drop(store);
        // Reopening resurrects neither mirror.
        let store = Store::open(&path).unwrap();
        let rows = store.audit_log_rows_for_tests().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, "recent");
    }

    #[test]
    fn time_range_bounds_at_the_edges_of_the_type_do_not_panic() {
        let store = Store::open_in_memory().unwrap();
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        // Year 0000 minus a day / year 9999 plus a day do not
        // fit: the text filter is left out, the exact comparison
        // still decides, and nothing panics.
        let page = store
            .list_audit_log(&AuditLogQuery {
                from: Some(at("0000-01-01T00:00:00Z")),
                to: Some(at("9999-12-31T23:59:59Z")),
                ..query(10)
            })
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        let page = store
            .list_audit_log(&AuditLogQuery {
                from: Some(at("9999-12-31T23:59:59Z")),
                ..query(10)
            })
            .unwrap();
        assert!(page.entries.is_empty());
    }

    #[test]
    fn prune_at_the_edge_of_the_type_does_not_panic() {
        let store = Store::open_in_memory().unwrap();
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        // `now` at year 0000 minus 30 days does not fit: delete
        // nothing instead of panicking under the store lock.
        assert_eq!(
            store
                .prune_audit_log_batch(at("0000-01-01T00:00:00Z"), 10)
                .unwrap(),
            0
        );
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
    }

    #[test]
    fn the_ts_pre_filter_uses_the_ts_index() {
        let store = Store::open_in_memory().unwrap();
        // Enough recent rows that a full scan is not the cheapest
        // plan, plus one old row inside the pre-filter range.
        {
            let conn = store.conn.lock().unwrap();
            for i in 0..2000 {
                conn.execute(
                    "INSERT INTO audit_log (format_version, id, ts, project_id, action, result, \
                     target_kind, target_id, actor_kind, accountable_source) \
                     VALUES (1, ?1, '2027-01-01T00:00:00Z', 'proj_1', 'secret.create', 'done', \
                     'project_secret', ?2, 'unknown', 'not_known')",
                    rusqlite::params![format!("recent_{i}"), format!("sec_{i}")],
                )
                .unwrap();
            }
        }
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        let plan = |sql: &str, params: Vec<rusqlite::types::Value>| {
            let conn = store.conn.lock().unwrap();
            let mut stmt = conn.prepare(sql).unwrap();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    r.get::<_, String>(3)
                })
                .unwrap();
            rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        let explain = |sql: String, params: Vec<rusqlite::types::Value>| {
            plan(&format!("EXPLAIN QUERY PLAN {sql}"), params)
        };
        // A range with both ends uses `audit_log_ts`.
        let (sql, params) = audit_list_chunk_sql(
            &AuditLogQuery {
                from: Some(at("2026-12-01T00:00:00Z")),
                to: Some(at("2026-12-02T00:00:00Z")),
                limit: 500,
                ..Default::default()
            },
            None,
        );
        let rows = explain(sql, params);
        assert!(
            rows.iter().any(|r| r.contains("audit_log_ts")),
            "both-ends range should use the ts index, plan: {rows:?}"
        );
        // Only `from`, newest first: reads in `seq` order and
        // stops at the limit, no sort.
        let (sql, params) = audit_list_chunk_sql(
            &AuditLogQuery {
                from: Some(at("2026-12-01T00:00:00Z")),
                limit: 500,
                ..Default::default()
            },
            None,
        );
        let rows = explain(sql, params);
        assert!(
            !rows.iter().any(|r| r.contains("USE TEMP B-TREE")),
            "from-only newest-first should not sort, plan: {rows:?}"
        );
        // Deletion by age uses `audit_log_ts`.
        let (sql, params) = audit_prune_audit_sql(Some("2026-12-03T00:00:00Z"), None);
        let rows = explain(sql, params);
        assert!(
            rows.iter().any(|r| r.contains("audit_log_ts")),
            "prune should use the ts index, plan: {rows:?}"
        );
    }

    #[test]
    fn prune_clock_guard_and_invalid_setting_delete_nothing() {
        let store = Store::open_in_memory().unwrap();
        insert_at(
            &store,
            "2026-12-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "sec_1",
        );
        // Cutoff (2027-11-01) is later than the newest entry: the
        // clock has jumped; do not empty the log.
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-12-02T00:00:00Z"), 10)
                .unwrap(),
            0
        );
        assert_eq!(store.audit_log_rows_for_tests().unwrap().len(), 1);
        // An invalid stored period deletes nothing: the validator
        // (and the column's CHECK) refuse it rather than falling
        // back to a shorter period.
        assert!(retention_from_stored(Some(5)).is_err());
        assert!(retention_from_stored(Some(3651)).is_err());
        assert_eq!(
            retention_from_stored(Some(365)).unwrap(),
            AuditRetention::Days(365)
        );
        assert_eq!(
            retention_from_stored(None).unwrap(),
            AuditRetention::KeepAll
        );
        {
            let conn = store.conn.lock().unwrap();
            assert!(conn
                .execute(
                    "INSERT INTO preferences (id, audit_log_retention_days, updated_at) \
                     VALUES (1, 5, '2026-12-01T00:00:00Z')",
                    [],
                )
                .is_err());
        }
        // A future-dated entry is never deleted.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE preferences SET audit_log_retention_days = 30 WHERE id = 1",
                [],
            )
            .unwrap();
        }
        insert_at(
            &store,
            "2027-06-01T00:00:00Z",
            "secret.create",
            "done",
            "project_secret",
            "future",
        );
        assert_eq!(
            store
                .prune_audit_log_batch(at("2027-01-01T00:00:00Z"), 10)
                .unwrap(),
            0
        );
    }
}
