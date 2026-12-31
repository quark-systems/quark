//! SQLite projection and append-only event log.
//!
//! The engine's files are the source of truth for orchestration state; this
//! database is a rebuildable read model. Every projection change and the
//! events it produces commit in one transaction, and events are published to
//! live subscribers only after that commit, in `seq` order.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::engine::{EngineTask, FleetSnapshot, Hold, StatusEntry};
use quark_systems::{
    AgentConfig, CreateProject, Decision, DecisionBrief, DecisionState, DeliveryPolicy,
    DispatchPreset, DispatchRecord, DispatchTrigger, Event, EventType, MergeTargets, Project,
    ProjectDeleted, ProjectStatus, RepoSource, Task, TaskEvent, TaskKind, TaskState,
    TranscriptEntry, TranscriptItem, UpdateProject,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use tokio::sync::broadcast;

use crate::now_rfc3339;

mod accounts;
mod artifact_comments;
mod artifacts;
pub mod attribution;
mod beads;
mod cloud_accounts;
mod collections;
mod coordinator;
mod credentials;
mod decisions;
mod driver_asks;
pub mod pairing;
pub use driver_asks::{CREATE as DRIVER_CREATE, MAINTAIN as DRIVER_MAINTAIN};
mod devices;
mod failover;
mod issue_tracking;
mod memory;
mod memory_book;
mod memory_curator;
mod migrations;
mod outbox;
mod owners;
mod preferences;
mod project_links;
pub use project_links::LinkKey;
mod audit;
mod project_moves;
mod project_secrets;
pub(crate) mod project_splits;
pub(crate) mod project_transfers;
mod pull_requests;
mod request_answers;
mod review_escalations;
mod review_rounds;
mod screen_prompts;
mod side_chats;
mod switches;
mod task_issues;
pub use issue_tracking::DecisionRecord;
pub use memory_book::BookEntry;
pub use memory_curator::NewCuration;
pub use switches::SwitchRow;
pub use task_issues::TaskIssueLink;

pub use accounts::{default_account_id, AccountRow, AccountState, KEYCHAIN_PREFIX, TOKEN_ACCOUNT};
pub use artifacts::{ArtifactFilter, PendingArtifact, ARTIFACT_REFUSED_KIND, ARTIFACT_VERB};
pub use audit::{
    Accountable, AccountableSource, AuditActorKind, AuditEntry, AuditLogEntry, AuditLogPage,
    AuditLogQuery, AuditLogRow, AuditPerson, AuditPruneMark, AuditResult, AuditRetention,
    TiePerson, AUDIT_RETENTION_DEFAULT_DAYS, AUDIT_RETENTION_MAX_DAYS, AUDIT_RETENTION_MIN_DAYS,
    KNOWN_AUDIT_FORMAT_VERSION,
};
pub use coordinator::{
    child_decision_key, child_of_decision_key, coordinator_decision_id, coordinator_decision_key,
};
pub use credentials::CredentialRow;
pub use decisions::is_imported_decision;
pub use failover::is_daemon_decision;
pub use memory::{NewProposal, PendingLearning};
pub use owners::{ProjectOwner, WorkOwner};
pub use project_secrets::ProjectSecretRow;
pub use pull_requests::{
    artifact_id, artifact_path, BaseClosed, CoordinatorMerge, MergeTellState, MergeWaitRow,
    PrOwner, PrSyncTarget, Retarget, StrandedMerge,
};
pub use request_answers::RequestAnswer;
pub use review_escalations::{escalated_pull_request, Dispute, DISPUTED};
pub use screen_prompts::{coordinator_prompt_key, CoordinatorPrompt};
pub use side_chats::{
    one_line as side_chat_one_line, BriefBody, MessageExtra, SideChatSession, COMMENT_ANCHOR,
    ISSUE_DRAFT_ANCHOR,
};

/// One `worker.output` event to append.
#[derive(Debug, Clone)]
pub struct TerminalOutput {
    pub project_id: Option<String>,
    pub output: quark_systems::TerminalOutput,
}

/// A task whose status log the projector tails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailTarget {
    pub task_id: String,
    pub engine_id: String,
    pub offset: u64,
}

/// Capacity of the live event channel. A subscriber that falls further behind
/// than this catches up from the store instead.
const BUS_CAPACITY: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("not found")]
    NotFound,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// The schema version this build migrates `quark.db` to.
pub const SCHEMA_VERSION: i64 = migrations::SCHEMA_VERSION;
/// The oldest schema a quarkd must know to use this build's database.
pub const SCHEMA_MIN_READER: i64 = migrations::MIN_READER;

/// The schema version of the `quark.db` behind `conn`, or an error when a
/// newer quarkd migrated it past what this build can use. [`Store::open`]
/// refuses such a database itself; this is for a reader that opens the file
/// read-only (`quarkd diagnose`) and so never goes through it.
pub fn usable_schema(conn: &Connection) -> Result<i64> {
    migrations::usable_version(conn)
}

/// A transcript the daemon projects into events.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TranscriptSource {
    /// A Project's coordinator; its id is the Project id.
    Coordinator { project_id: String },
    /// A worker, by API task id.
    Task { task_id: String },
}

impl TranscriptSource {
    fn key(&self) -> String {
        match self {
            TranscriptSource::Coordinator { project_id } => format!("coordinator:{project_id}"),
            TranscriptSource::Task { task_id } => format!("task:{task_id}"),
        }
    }
}

/// The answerer's reason and channel, for [`Store::answer_decision_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnswerNote {
    pub why: Option<String>,
    pub via: Option<String>,
}

/// Engine coordinates of a decision, from [`Store::decision_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionTarget {
    pub project_id: String,
    /// The engine's id for the question ([`Hold::id`]).
    pub engine_id: String,
    pub open: bool,
    pub workspace_path: Option<String>,
}

/// Engine coordinates of a task, from [`Store::task_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskTarget {
    pub project_id: String,
    pub engine_id: String,
    pub workspace_path: Option<String>,
}

/// A task that ran a worker, from [`Store::task_agents`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAgent {
    pub engine_id: String,
    pub harness: String,
    /// Its working copy, while it exists.
    pub worktree: Option<String>,
    /// When the task took `worktree`, where the engine says.
    pub worktree_at: Option<SystemTime>,
}

/// `t` as RFC 3339, to the second.
fn rfc3339_at(t: SystemTime) -> String {
    let t = time::OffsetDateTime::from(t)
        .replace_nanosecond(0)
        .unwrap_or_else(|_| time::OffsetDateTime::from(t));
    t.format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formatting never fails for UTC")
}

fn epoch_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub struct Store {
    conn: Mutex<Connection>,
    bus: broadcast::Sender<Event>,
    /// The activity timeline folded from `events` (`crate::activity`).
    activity: Mutex<crate::activity::ActivityModel>,
    /// This Quark's own Quark Cloud address, set at start when the
    /// control plane is configured; empty stored owner issuers stand
    /// for it (see `crate::person::records_match`).
    own_issuer: Mutex<Option<String>>,
    /// `(instance_id, local_calls_are_declared)` set at start:
    /// whether a call without a person is the declared person.
    /// Unset means no instance id was recorded, so `local_person`
    /// returns `None` (not known) rather than inventing one.
    local_calls_are_declared: Mutex<Option<(String, bool)>>,
}

/// Types already reported as unknown, so each is logged once for the
/// life of the process, not once per row or per read.
static UNKNOWN_EVENT_TYPES: std::sync::OnceLock<Mutex<HashSet<String>>> =
    std::sync::OnceLock::new();

fn log_unknown_event_type(ty: &str) {
    let seen = UNKNOWN_EVENT_TYPES.get_or_init(|| Mutex::new(HashSet::new()));
    if seen.lock().unwrap().insert(ty.to_owned()) {
        tracing::warn!(event_type = %ty, "skipping stored event of unknown type");
    }
}

const FIRST_TERMINAL_OUTPUT_IS_SNAPSHOT_SQL: &str =
    "SELECT json_extract(payload, '$.kind') = 'snapshot' FROM events \
     WHERE subject = ?1 ORDER BY seq LIMIT 1";

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Store> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        // A rebuildable read model: with WAL, NORMAL can lose the last commits
        // on power loss but never corrupts, and it keeps terminal output
        // from costing an fsync per chunk.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrations::migrate(&mut conn)?;
        // A schema-92 binary can still write `secret_audit` while the
        // database is at schema 93; carry any such rows over now.
        audit::reconcile_legacy_secret_audit(&mut conn)?;
        let (bus, _) = broadcast::channel(BUS_CAPACITY);
        Ok(Store {
            conn: Mutex::new(conn),
            bus,
            activity: Mutex::new(Default::default()),
            own_issuer: Mutex::new(None),
            local_calls_are_declared: Mutex::new(None),
        })
    }

    /// This Quark's own Quark Cloud address, when set at start.
    pub fn own_issuer(&self) -> Option<String> {
        self.own_issuer.lock().ok().and_then(|g| g.clone())
    }

    /// Records this Quark's instance id and whether a call without
    /// a person is the declared person (see
    /// `Config::local_calls_are_declared`).
    pub fn set_local_calls_are_declared(&self, instance_id: &str, local_calls_are_declared: bool) {
        if let Ok(mut g) = self.local_calls_are_declared.lock() {
            *g = Some((instance_id.to_owned(), local_calls_are_declared));
        }
    }

    /// Whether a call without a person is the declared person;
    /// unset returns `false`, so `local_person` returns `None`
    /// (not known) rather than inventing a declared person.
    pub fn local_calls_are_declared(&self) -> bool {
        self.local_calls_are_declared
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .is_some_and(|(_, declared)| declared)
    }

    pub fn set_own_issuer(&self, issuer: &str) {
        if let Ok(mut g) = self.own_issuer.lock() {
            *g = Some(issuer.trim_end_matches('/').to_owned());
        }
    }

    /// Live events committed after this call.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.bus.subscribe()
    }

    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }

    /// Runs `f` in a transaction, then publishes the events it appended. The
    /// connection stays locked while publishing so live order matches `seq`.
    fn write<T>(&self, f: impl FnOnce(&Transaction, &mut Vec<Event>) -> Result<T>) -> Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut events = Vec::new();
        let out = f(&tx, &mut events)?;
        tx.commit()?;
        for event in events {
            crate::product_events::observe(&event);
            // No receivers is fine: clients replay from the store.
            let _ = self.bus.send(event);
        }
        Ok(out)
    }

    pub fn last_seq(&self) -> Result<i64> {
        self.read(
            |c| Ok(c.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?),
        )
    }

    /// Events with `seq > after`, oldest first, at most `limit`.
    ///
    /// Rows of a type this version does not know are skipped: a newer
    /// Quark may have stored them, and going back must not lose the
    /// rest of the stream. When rows are skipped the read continues
    /// from the last row seen until `limit` known events are found or
    /// the store has no more rows, so callers still get fewer than
    /// `limit` only when there is nothing more to read. At most one
    /// raw page is held at a time.
    pub fn events_after(&self, after: i64, limit: u32) -> Result<Vec<Event>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT seq, project_id, type, ts, payload FROM events
                 WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?;
            let mut out = Vec::new();
            let mut cursor = after;
            loop {
                // Ask for a full `limit` rows each time: asking for only
                // the still-missing count would turn every unknown row
                // behind the last known one into its own query.
                let rows: Vec<_> = stmt
                    .query_map(params![cursor, limit], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    })?
                    .collect::<std::result::Result<_, _>>()?;
                let short = rows.len() < limit as usize;
                for (seq, project_id, ty, ts, payload) in rows {
                    cursor = seq;
                    let Some(event_type) = EventType::parse(&ty) else {
                        log_unknown_event_type(&ty);
                        continue;
                    };
                    let mut payload = serde_json::from_str(&payload)?;
                    if event_type == EventType::CoordinatorOutbox {
                        outbox::restore_text(c, &mut payload)?;
                    }
                    out.push(Event {
                        seq,
                        project_id,
                        event_type,
                        ts,
                        payload,
                    });
                    if out.len() == limit as usize {
                        break;
                    }
                }
                if out.len() == limit as usize || short {
                    break;
                }
            }
            Ok(out)
        })
    }

    /// A page of `project`'s activity timeline, or of every Project's with
    /// `None`, after folding whatever was logged since the last read.
    pub fn activity_page(
        &self,
        project: Option<&str>,
        q: crate::activity::PageQuery,
    ) -> Result<quark_systems::ActivityPage> {
        const BATCH: u32 = 2000;
        let mut model = self.activity.lock().unwrap_or_else(|p| p.into_inner());
        let types: Vec<&str> = crate::activity::TYPES.iter().map(|t| t.as_str()).collect();
        let list = types
            .iter()
            .map(|t| format!("'{t}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT seq, project_id, type, ts, payload FROM events
             WHERE seq > ?1 AND type IN ({list}) ORDER BY seq LIMIT ?2"
        );
        loop {
            let batch = self.read(|c| {
                let mut stmt = c.prepare_cached(&sql)?;
                let rows = stmt.query_map(params![model.after(), BATCH], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (seq, project_id, ty, ts, payload) = row?;
                    let Some(event_type) = EventType::parse(&ty) else {
                        continue;
                    };
                    out.push(Event {
                        seq,
                        project_id,
                        event_type,
                        ts,
                        payload: serde_json::from_str(&payload).unwrap_or_default(),
                    });
                }
                Ok(out)
            })?;
            let full = batch.len() as u32 == BATCH;
            model.apply_all(&batch);
            if !full {
                break;
            }
        }
        let head = self.last_seq()?;
        Ok(model.page(project, q, head))
    }

    // Projects

    /// Active Projects: every one not archived. Background work (recovery,
    /// refreshes, triggers, Beads) runs over these only.
    pub fn list_projects(&self) -> Result<Vec<Project>> {
        self.list_projects_where(false)
    }

    /// Every Project, archived ones too.
    pub fn list_all_projects(&self) -> Result<Vec<Project>> {
        self.list_projects_where(true)
    }

    fn list_projects_where(&self, archived: bool) -> Result<Vec<Project>> {
        self.read(|c| {
            let filter = if archived {
                ""
            } else {
                " WHERE archived_at IS NULL"
            };
            let mut stmt =
                c.prepare(&format!("{PROJECT_SELECT}{filter} ORDER BY created_at, id"))?;
            let rows = stmt.query_map([], project_from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Archives the Project, or brings it back with `archived` false.
    /// Repeating either is a no-op that still returns the Project.
    /// Sets or clears Project `id`'s parent (quark#614). One level only: a
    /// parent may not have a parent, and a Project with children may not
    /// get one. Emits `project.updated`.
    pub fn set_project_parent(&self, id: &str, parent: Option<&str>) -> Result<Project> {
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            if project.parent_id.as_deref() == parent {
                return Ok(project);
            }
            if let Some(pid) = parent {
                if pid == id {
                    return Err(StoreError::Conflict(
                        "a Project cannot be its own parent".into(),
                    ));
                }
                let p = get_project(tx, pid).map_err(|e| match e {
                    StoreError::NotFound => {
                        StoreError::Invalid(format!("there is no Project {pid}"))
                    }
                    e => e,
                })?;
                if p.parent_id.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "{} already belongs to another Project; parents are one level deep",
                        p.name
                    )));
                }
                let children: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM projects WHERE parent_id = ?1",
                    [id],
                    |r| r.get(0),
                )?;
                if children > 0 {
                    return Err(StoreError::Conflict(format!(
                        "{} has its own Projects; parents are one level deep",
                        project.name
                    )));
                }
            }
            project.parent_id = parent.map(str::to_string);
            project.updated_at = now_rfc3339();
            tx.execute(
                "UPDATE projects SET parent_id = ?2, updated_at = ?3 WHERE id = ?1",
                params![project.id, project.parent_id, project.updated_at],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    /// The Projects whose parent is `id`, oldest first.
    pub fn project_children(&self, id: &str) -> Result<Vec<Project>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{PROJECT_SELECT} WHERE parent_id = ?1 ORDER BY created_at, id"
            ))?;
            let rows = stmt
                .query_map([id], project_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn set_project_archived(&self, id: &str, archived: bool) -> Result<Project> {
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            if project.archived_at.is_some() == archived {
                return Ok(project);
            }
            let now = now_rfc3339();
            project.archived_at = archived.then(|| now.clone());
            project.updated_at = now;
            tx.execute(
                "UPDATE projects SET archived_at = ?2, updated_at = ?3 WHERE id = ?1",
                params![project.id, project.archived_at, project.updated_at],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    /// Removes the Project and every row Quark keeps for it: tasks and their
    /// activity, decisions, rules, pull requests, memory proposals, drafts,
    /// dispatch records and adapter calls. The event history stays, ending
    /// with `project.deleted`. Writes no audit entry: this is the plain
    /// row removal, for internal cleanup with no actor to record (and
    /// for tests). The user-facing delete goes through
    /// [`Store::delete_project_audited`].
    pub fn delete_project(&self, id: &str) -> Result<()> {
        self.write(|tx, events| {
            delete_project_tx(tx, events, id, None)?;
            Ok(())
        })
    }

    /// [`Store::delete_project`], writing a `project.delete` entry in
    /// the same transaction: if the entry cannot be written the
    /// Project is not deleted either. The owner is read again inside
    /// this transaction, before the row goes, and passed to
    /// `build_entry` — an owner set or changed while the caller was
    /// stopping agents, removing secrets and files is the one named,
    /// not the one read at the start of the request. A proven person
    /// who asked stays accountable regardless; the owner only fills
    /// in when no proven person asked.
    pub fn delete_project_audited<F>(&self, id: &str, build_entry: F) -> Result<()>
    where
        F: FnOnce(Option<&ProjectOwner>) -> AuditEntry,
    {
        self.write(|tx, events| {
            let owner: Option<ProjectOwner> = tx
                .query_row(
                    &format!("{} WHERE project_id = ?1", owners::OWNER_SELECT),
                    [id],
                    ProjectOwner::from_row,
                )
                .optional()?;
            let entry = build_entry(owner.as_ref());
            delete_project_tx(tx, events, id, Some(&entry))?;
            Ok(())
        })
    }

    pub fn get_project(&self, id: &str) -> Result<Project> {
        self.read(|c| get_project(c, id))
    }

    /// Records a Project. One created with repos starts out `provisioning`;
    /// the caller then drives provisioning and reports through
    /// [`Store::set_project_status`].
    pub fn create_project(&self, input: CreateProject) -> Result<Project> {
        self.create_project_as(None, input)
    }

    /// [`Store::create_project`] under `id` when given, as an import that
    /// keeps the Project's id does (quark#614). Refuses an id already taken.
    pub fn create_project_as(&self, id: Option<String>, input: CreateProject) -> Result<Project> {
        if let Some(id) = &id {
            if !valid_project_id(id) {
                return Err(StoreError::Invalid(format!("{id:?} is not a Project id")));
            }
        }
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(StoreError::Invalid("name must not be empty".into()));
        }
        let project = self.write(|tx, events| {
            let now = now_rfc3339();
            let provisioning = !input.repos.is_empty();
            let project = Project {
                id: id.unwrap_or_else(|| new_id("prj")),
                name,
                goal: input.goal,
                workspace_path: input.workspace_path,
                status: if provisioning {
                    ProjectStatus::Provisioning
                } else {
                    ProjectStatus::Ready
                },
                status_detail: None,
                repos: input.repos,
                agent_config: input.agent_config,
                dispatch_preset: input.dispatch_preset,
                delivery: input.delivery,
                project_repo_path: None,
                standing_approval: false,
                merge_cooldown_minutes: 0,
                merge_cooldown_reviewer: None,
                merge_recheck: Default::default(),
                merge_recheck_exempt: quark_systems::default_merge_recheck_exempt(),
                merge_targets: Default::default(),
                archived_at: None,
                hidden: false,
                icon: None,
                icon_color: None,
                parent_id: None,
                started_by: None,
                accountable: None,
                created_at: now.clone(),
                updated_at: now,
            };
            tx.execute(
                "INSERT INTO projects (id, name, goal, workspace_path, created_at, updated_at,
                     status, status_detail, spec, project_repo_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    project.id,
                    project.name,
                    project.goal,
                    project.workspace_path,
                    project.created_at,
                    project.updated_at,
                    project.status.as_str(),
                    project.status_detail,
                    spec_json(&project)?,
                    project.project_repo_path,
                ],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })?;
        quark_telemetry::capture(quark_telemetry::events::project_created(
            project.repos.len(),
        ));
        Ok(project)
    }

    /// Moves a failed Project back to `provisioning` so it can be retried.
    /// Refuses any other status, atomically, so two retries never both run.
    pub fn retry_provisioning(&self, id: &str) -> Result<Project> {
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            if project.status != ProjectStatus::Failed || project.repos.is_empty() {
                return Err(StoreError::Conflict(
                    "only a Project whose provisioning failed can be provisioned again".into(),
                ));
            }
            project.status = ProjectStatus::Provisioning;
            project.status_detail = Some("Retrying".into());
            project.updated_at = now_rfc3339();
            tx.execute(
                "UPDATE projects SET status = ?2, status_detail = ?3, updated_at = ?4 WHERE id = ?1",
                params![
                    project.id,
                    project.status.as_str(),
                    project.status_detail,
                    project.updated_at
                ],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    /// Moves a Project through provisioning. `workspace_path` and
    /// `project_repo_path` are set when given and kept otherwise.
    pub fn set_project_status(
        &self,
        id: &str,
        status: ProjectStatus,
        detail: Option<&str>,
        workspace_path: Option<&str>,
        project_repo_path: Option<&str>,
    ) -> Result<Project> {
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            project.status = status;
            project.status_detail = detail.map(str::to_string);
            if let Some(p) = workspace_path {
                project.workspace_path = Some(p.to_string());
            }
            if let Some(p) = project_repo_path {
                project.project_repo_path = Some(p.to_string());
            }
            project.updated_at = now_rfc3339();
            tx.execute(
                "UPDATE projects SET status = ?2, status_detail = ?3, workspace_path = ?4,
                     project_repo_path = ?5, updated_at = ?6
                 WHERE id = ?1",
                params![
                    project.id,
                    project.status.as_str(),
                    project.status_detail,
                    project.workspace_path,
                    project.project_repo_path,
                    project.updated_at
                ],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    /// Replace the Project's repos. With `provision`, the Project also moves
    /// to `provisioning`, for a Project that gets its first repo after
    /// creation: the caller then provisions it.
    pub fn set_project_repos(
        &self,
        id: &str,
        repos: Vec<RepoSource>,
        provision: bool,
    ) -> Result<Project> {
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            project.repos = repos;
            if provision {
                project.status = ProjectStatus::Provisioning;
                project.status_detail = Some("Setting up the workspace".into());
            }
            project.updated_at = now_rfc3339();
            tx.execute(
                "UPDATE projects SET spec = ?2, status = ?3, status_detail = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![
                    project.id,
                    spec_json(&project)?,
                    project.status.as_str(),
                    project.status_detail,
                    project.updated_at
                ],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    pub fn update_project(&self, id: &str, input: UpdateProject) -> Result<Project> {
        if let Some(name) = &input.name {
            if name.trim().is_empty() {
                return Err(StoreError::Invalid("name must not be empty".into()));
            }
        }
        self.write(|tx, events| {
            let mut project = get_project(tx, id)?;
            if let Some(name) = input.name {
                project.name = name.trim().to_string();
            }
            if input.goal.is_some() {
                project.goal = input.goal;
            }
            if input.workspace_path.is_some() {
                project.workspace_path = input.workspace_path;
            }
            if let Some(on) = input.standing_approval {
                project.standing_approval = on;
            }
            if let Some(minutes) = input.merge_cooldown_minutes {
                if minutes > quark_systems::MAX_MERGE_COOLDOWN_MINUTES {
                    return Err(StoreError::Invalid(format!(
                        "merge_cooldown_minutes must be from 0 to {}",
                        quark_systems::MAX_MERGE_COOLDOWN_MINUTES
                    )));
                }
                project.merge_cooldown_minutes = minutes;
            }
            if let Some(reviewer) = input.merge_cooldown_reviewer {
                let reviewer = reviewer.trim();
                // The `[bot]` suffix GitHub adds to bot logins does not
                // count: the login itself is at most 39 characters.
                if quark_systems::login_base(reviewer).len() > 39 {
                    return Err(StoreError::Invalid(
                        "merge_cooldown_reviewer must be a GitHub login of at most 39 characters"
                            .into(),
                    ));
                }
                project.merge_cooldown_reviewer =
                    (!reviewer.is_empty()).then(|| reviewer.to_string());
            }
            if let Some(mode) = input.merge_recheck {
                project.merge_recheck = mode;
            }
            if let Some(exempt) = input.merge_recheck_exempt {
                project.merge_recheck_exempt = exempt
                    .into_iter()
                    .map(|f| f.trim().to_string())
                    .filter(|f| !f.is_empty())
                    .collect();
            }
            if let Some(on) = input.hidden {
                project.hidden = on;
            }
            if let Some(targets) = input.merge_targets {
                targets.validate().map_err(StoreError::Invalid)?;
                project.merge_targets = targets;
                write_merge_targets(tx, &project.id, &project.merge_targets)?;
            }
            // An empty string clears the choice back to the app's default.
            if let Some(icon) = input.icon {
                project.icon = Some(icon).filter(|s| !s.trim().is_empty());
            }
            if let Some(color) = input.icon_color {
                project.icon_color = Some(color).filter(|s| !s.trim().is_empty());
            }
            project.updated_at = now_rfc3339();
            tx.execute(
                "UPDATE projects SET name = ?2, goal = ?3, workspace_path = ?4, updated_at = ?5,
                     standing_approval = ?6, hidden = ?7, icon = ?8, icon_color = ?9, spec = ?10
                 WHERE id = ?1",
                params![
                    project.id,
                    project.name,
                    project.goal,
                    project.workspace_path,
                    project.updated_at,
                    project.standing_approval,
                    project.hidden,
                    project.icon,
                    project.icon_color,
                    spec_json(&project)?
                ],
            )?;
            append_event(
                tx,
                events,
                Some(&project.id),
                EventType::ProjectUpdated,
                serde_json::to_value(&project)?,
            )?;
            Ok(project)
        })
    }

    // Tasks

    pub fn list_tasks(&self, project_id: &str) -> Result<Vec<Task>> {
        self.read(|c| {
            get_project(c, project_id)?;
            let mut stmt = c.prepare(&format!(
                "{TASK_SELECT} WHERE project_id = ?1 ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([project_id], task_from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Task> {
        self.read(|c| {
            c.query_row(&format!("{TASK_SELECT} WHERE id = ?1"), [id], task_from_row)
                .optional()?
                .ok_or(StoreError::NotFound)
        })
    }

    /// Takes a finished task off the board, keeping its row, activity log
    /// and events, and emits `task.state_changed` carrying `cleared_at`.
    /// Clearing a cleared task again is a no-op that still returns it.
    pub fn clear_task(&self, id: &str) -> Result<Task> {
        self.write(|tx, events| {
            let mut task = tx
                .query_row(&format!("{TASK_SELECT} WHERE id = ?1"), [id], task_from_row)
                .optional()?
                .ok_or(StoreError::NotFound)?;
            if task.cleared_at.is_some() {
                return Ok(task);
            }
            if !task.state.is_finished() {
                return Err(StoreError::Conflict(format!(
                    "the worker is {}; cancel it or let it finish first",
                    task.state.as_str()
                )));
            }
            task.cleared_at = Some(now_rfc3339());
            tx.execute(
                "UPDATE tasks SET cleared_at = ?2 WHERE id = ?1",
                params![task.id, task.cleared_at],
            )?;
            append_event(
                tx,
                events,
                Some(&task.project_id),
                EventType::TaskStateChanged,
                serde_json::json!({ "task": task, "previous_state": task.state }),
            )?;
            Ok(task)
        })
    }

    /// Engine ids of the Project's cleared tasks.
    pub fn cleared_engine_ids(&self, project_id: &str) -> Result<HashSet<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT engine_id FROM tasks WHERE project_id = ?1 AND cleared_at IS NOT NULL",
            )?;
            let rows = stmt.query_map([project_id], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Every task of a Project by its engine's own id: its id here and its
    /// title.
    pub fn tasks_by_engine_id(
        &self,
        project_id: &str,
    ) -> Result<HashMap<String, (String, String)>> {
        self.read(|c| {
            let mut stmt =
                c.prepare("SELECT engine_id, id, title FROM tasks WHERE project_id = ?1")?;
            let rows = stmt.query_map([project_id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Where to reach a task in its engine: the owning Project, the engine's
    /// own task id and the Project's workspace, if one is attached.
    pub fn task_target(&self, id: &str) -> Result<TaskTarget> {
        self.read(|c| {
            c.query_row(
                "SELECT t.project_id, t.engine_id, p.workspace_path
                 FROM tasks t JOIN projects p ON p.id = t.project_id
                 WHERE t.id = ?1",
                [id],
                |r| {
                    Ok(TaskTarget {
                        project_id: r.get(0)?,
                        engine_id: r.get(1)?,
                        workspace_path: r.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Projects one engine snapshot: inserts new tasks and updates changed
    /// ones, emitting `task.created` and `task.state_changed`. Tasks missing
    /// from the snapshot are kept as history.
    pub fn apply_snapshot(&self, project_id: &str, snapshot: &FleetSnapshot) -> Result<()> {
        self.write(|tx, events| {
            // Only snapshots with a held launch need the
            // fallback; computing it reads the owner and makes
            // a person id, so skip it otherwise.
            let has_held: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_agent_generations WHERE project_id = ?1)",
                    [project_id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            let fallback_cols = if has_held {
                let owner: Option<owners::ProjectOwner> = tx
                    .query_row(
                        &format!("{} WHERE project_id = ?1", owners::OWNER_SELECT),
                        [project_id],
                        owners::ProjectOwner::from_row,
                    )
                    .optional()?;
                let local = self.local_person_tx(tx)?;
                let fallback_input = crate::store::attribution::accountable_for(
                    None,
                    owner.as_ref(),
                    local.as_ref(),
                );
                Some(crate::store::attribution::attribution_cols_from_input(
                    tx,
                    &crate::store::attribution::StarterInput::Unknown,
                    &fallback_input,
                    None,
                )?)
            } else {
                None
            };
            let mut existing: HashMap<String, Task> = HashMap::new();
            {
                let mut stmt = tx.prepare(&format!(
                    "SELECT engine_id, {TASK_COLUMNS} FROM tasks WHERE project_id = ?1"
                ))?;
                let rows = stmt.query_map([project_id], |r| {
                    Ok((r.get::<_, String>(0)?, task_from_row_at(r, 1)?))
                })?;
                for row in rows {
                    let (engine_id, task) = row?;
                    existing.insert(engine_id, task);
                }
            }

            // A task whose pull requests all landed is done, whatever the
            // engine still reports for it; this and `apply_forge_pr` are the
            // only places that move a task there.
            let landed = landed_tasks(tx, project_id)?;
            let mut read: HashSet<&str> = HashSet::new();
            for et in &snapshot.tasks {
                read.insert(&et.id);
                let now = now_rfc3339();
                let worktree = et
                    .worktree
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());
                let worktree_at = et.worktree.as_ref().and(et.worktree_at).map(epoch_ms);
                let parked_at = et.parked_at.map(rfc3339_at);
                let no_sign_of_life_since = et.no_sign_of_life_since.map(rfc3339_at);
                match existing.get(&et.id) {
                    None => {
                        let mut task_pending_device: Option<String> = None;
                        let mut task = Task {
                            id: new_id("tsk"),
                            project_id: project_id.to_string(),
                            title: et.title.clone(),
                            kind: et.kind,
                            state: et.state,
                            state_note: et.state_note.clone(),
                            harness: et.harness.clone(),
                            pull_request_url: et.pull_request_url.clone(),
                            account_id: et
                                .harness
                                .as_deref()
                                .and_then(|h| accounts::inherited_account(tx, project_id, h)),
                            failovers: Vec::new(),
                            model: None,
                            branch: None,
                            cleared_at: None,
                            host: None,
                            parked_at,
                            process_only: et.process_only.clone(),
                            no_sign_of_life_since,
                            // A finished task has no worker to warn about.
                            warnings: if et.state.is_finished() {
                                Vec::new()
                            } else {
                                et.warnings.clone()
                            },
                            started_by: None,
                            accountable: None,
                            created_at: now.clone(),
                            updated_at: now,
                        };
                        // A start recorded before this row existed is
                        // held in pending_task_attribution.
                        let pending = Store::take_pending_task_start(tx, project_id, &et.id)?;
                        let mut pending_started_by_columns = (None, None, None, None, None);
                        let mut pending_accountable_columns = (None, None, None, None, None);
                        if let Some(p) = pending {
                            task.started_by = Some(p.started_by);
                            task.accountable = Some(p.accountable);
                            task_pending_device = p.device;
                            pending_started_by_columns = p.started_by_columns;
                            pending_accountable_columns = p.accountable_columns;
                        }
                        tx.execute(
                            "INSERT INTO tasks (id, project_id, engine_id, title, kind, state,
                                 state_note, harness, pull_request_url, created_at, updated_at,
                                 worktree_path, account_id, worktree_at_ms, parked_at, warnings,
                                 started_by_kind, started_by_ref, started_by_issuer,
                                 started_by_subject, started_by_name, started_by_proof,
                                 accountable_source, accountable_issuer, accountable_subject,
                                 accountable_name, accountable_proof, provenance_device_id,
                                 started_by_id, accountable_id, process_only,
                                 no_sign_of_life_since)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                                 ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26,
                                 ?27, ?28, ?29, ?30, ?31, ?32)",
                            params![
                                task.id,
                                task.project_id,
                                et.id,
                                task.title,
                                task.kind.map(TaskKind::as_str),
                                task.state.as_str(),
                                task.state_note,
                                task.harness,
                                task.pull_request_url,
                                task.created_at,
                                task.updated_at,
                                worktree,
                                task.account_id,
                                worktree_at,
                                task.parked_at,
                                serde_json::to_string(&task.warnings).unwrap_or_default(),
                                task.started_by.as_ref().map(|s| s.kind.as_str()),
                                task.started_by.as_ref().and_then(|s| s.r#ref.as_deref()),
                                pending_started_by_columns.0.as_deref(),
                                pending_started_by_columns.1.as_deref(),
                                pending_started_by_columns.2.as_deref(),
                                pending_started_by_columns.3.as_deref(),
                                task.accountable.as_ref().map(|a| a.source.as_str()),
                                pending_accountable_columns.0.as_deref(),
                                pending_accountable_columns.1.as_deref(),
                                pending_accountable_columns.2.as_deref(),
                                pending_accountable_columns.3.as_deref(),
                                task_pending_device,
                                pending_started_by_columns.4.as_deref(),
                                pending_accountable_columns.4.as_deref(),
                                serde_json::to_string(&task.process_only).unwrap_or_default(),
                                task.no_sign_of_life_since,
                            ],
                        )?;
                        record_task_pull_requests(tx, &task.id, et)?;
                        // A launch recorded before this row existed
                        // is held in pending_agent_generations.
                        Store::flush_pending_agent_generations(
                            tx,
                            project_id,
                            &task.id,
                            &et.id,
                            fallback_cols.as_ref(),
                        )?;
                        append_event(
                            tx,
                            events,
                            Some(project_id),
                            EventType::TaskCreated,
                            serde_json::to_value(&task)?,
                        )?;
                    }
                    Some(old) => {
                        record_task_pull_requests(tx, &old.id, et)?;
                        let pull_request_url = kept_pull_request_url(tx, &old.id, et)?;
                        let (state, state_note) = if landed.contains(&old.id) {
                            merged_state(old)
                        } else {
                            (et.state, et.state_note.clone())
                        };
                        // A cleared task the engine picked up again is
                        // shown again.
                        let cleared_at = old.cleared_at.clone().filter(|_| state.is_finished());
                        // What is stored for a finished task: no warning.
                        // The comparison must use the same values the
                        // update writes, or a finished task whose engine
                        // still reports a warning differs on every
                        // snapshot and is rewritten for ever.
                        let warnings = if state.is_finished() {
                            Vec::new()
                        } else {
                            et.warnings.clone()
                        };
                        let nsol_changed = old.no_sign_of_life_since != no_sign_of_life_since;
                        let other_changed = old.title != et.title
                            || old.kind != et.kind
                            || old.state != state
                            || old.state_note != state_note
                            || old.harness != et.harness
                            || old.pull_request_url != pull_request_url
                            || old.cleared_at != cleared_at
                            || old.parked_at != parked_at
                            || old.warnings != warnings
                            || old.process_only != et.process_only;
                        // A no-sign-of-life change alone still emits
                        // the ordinary task event, so the app learns
                        // the field appeared or went; only
                        // `updated_at` stays put.
                        let changed = other_changed || nsol_changed;
                        // The worktree is not part of the API's task, so a
                        // move alone updates the row without an event.
                        tx.execute(
                            "UPDATE tasks SET worktree_path = ?3, worktree_at_ms = ?4
                             WHERE project_id = ?1 AND engine_id = ?2
                               AND (worktree_path IS NOT ?3 OR worktree_at_ms IS NOT ?4)",
                            params![project_id, et.id, worktree, worktree_at],
                        )?;
                        if !changed {
                            continue;
                        }
                        // Another harness's worker: the model the last one
                        // started with or reported is not this one's.
                        let new_harness = old.harness != et.harness;
                        if new_harness {
                            tx.execute(
                                "UPDATE tasks SET model = NULL, model_seen = NULL WHERE id = ?1",
                                params![old.id],
                            )?;
                        }
                        let task = Task {
                            model: if new_harness { None } else { old.model.clone() },
                            title: et.title.clone(),
                            kind: et.kind,
                            state,
                            state_note,
                            harness: et.harness.clone(),
                            pull_request_url: pull_request_url.clone(),
                            cleared_at,
                            parked_at,
                            warnings,
                            process_only: et.process_only.clone(),
                            no_sign_of_life_since,
                            // A no-sign-of-life change alone is not
                            // an update of the task itself.
                            updated_at: if nsol_changed && !other_changed {
                                old.updated_at.clone()
                            } else {
                                now
                            },
                            ..old.clone()
                        };
                        tx.execute(
                            "UPDATE tasks SET title = ?2, kind = ?3, state = ?4, state_note = ?5,
                                 harness = ?6, pull_request_url = ?7, updated_at = ?8,
                                 cleared_at = ?9, parked_at = ?10, warnings = ?11,
                                 process_only = ?12, no_sign_of_life_since = ?13
                             WHERE id = ?1",
                            params![
                                task.id,
                                task.title,
                                task.kind.map(TaskKind::as_str),
                                task.state.as_str(),
                                task.state_note,
                                task.harness,
                                task.pull_request_url,
                                task.updated_at,
                                task.cleared_at,
                                task.parked_at,
                                serde_json::to_string(&task.warnings).unwrap_or_default(),
                                serde_json::to_string(&task.process_only).unwrap_or_default(),
                                task.no_sign_of_life_since,
                            ],
                        )?;
                        append_event(
                            tx,
                            events,
                            Some(project_id),
                            EventType::TaskStateChanged,
                            serde_json::json!({
                                "task": task,
                                "previous_state": old.state,
                            }),
                        )?;
                    }
                }
            }
            // Tasks the snapshot no longer lists (the engine cleaned them up
            // after their merge) or could not read just now.
            for (engine_id, old) in &existing {
                if !read.contains(engine_id.as_str()) && landed.contains(&old.id) {
                    finish_task(tx, events, old)?;
                }
            }
            Ok(())
        })
    }

    /// Records the model a task's worker was started with (`None` for the
    /// harness default), the branch its working copy has out and the worker
    /// host it runs on, emitting `task.state_changed` when any changed. A
    /// new start model forgets the model the last worker's log reported,
    /// which belonged to the worker it replaced.
    pub fn set_task_agent(
        &self,
        project_id: &str,
        engine_id: &str,
        model: Option<&str>,
        branch: Option<&str>,
        host: Option<&str>,
    ) -> Result<()> {
        self.update_task_agent(
            project_id,
            engine_id,
            "UPDATE tasks SET model_seen = CASE WHEN model IS NOT ?3 THEN NULL ELSE model_seen END,
                 model = ?3, branch = ?4, host = ?5
             WHERE project_id = ?1 AND engine_id = ?2
               AND (model IS NOT ?3 OR branch IS NOT ?4 OR host IS NOT ?5)",
            params![project_id, engine_id, model, branch, host],
        )
    }

    /// Records the model a task's session log last reported.
    pub fn set_task_model_seen(
        &self,
        project_id: &str,
        engine_id: &str,
        model: &str,
    ) -> Result<()> {
        self.update_task_agent(
            project_id,
            engine_id,
            "UPDATE tasks SET model_seen = ?3
             WHERE project_id = ?1 AND engine_id = ?2 AND model_seen IS NOT ?3",
            params![project_id, engine_id, model],
        )
    }

    fn update_task_agent(
        &self,
        project_id: &str,
        engine_id: &str,
        sql: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<()> {
        self.write(|tx, events| {
            let read = |tx: &rusqlite::Transaction| {
                tx.query_row(
                    &format!("{TASK_SELECT} WHERE project_id = ?1 AND engine_id = ?2"),
                    params![project_id, engine_id],
                    task_from_row,
                )
                .optional()
            };
            let Some(before) = read(tx)? else {
                return Ok(());
            };
            if tx.execute(sql, args)? == 0 {
                return Ok(());
            }
            let Some(task) = read(tx)? else {
                return Ok(());
            };
            // Not a move of the task's own, so `updated_at` stays.
            if task.model == before.model && task.branch == before.branch {
                return Ok(());
            }
            append_event(
                tx,
                events,
                Some(project_id),
                EventType::TaskStateChanged,
                serde_json::json!({ "task": task, "previous_state": before.state }),
            )?;
            Ok(())
        })
    }

    /// Each of a Project's tasks that ran a worker: engine id, harness,
    /// working copy (while it exists) and when the task took it (where
    /// known), for reading its session log.
    pub fn task_agents(&self, project_id: &str) -> Result<Vec<TaskAgent>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT engine_id, harness, worktree_path, worktree_at_ms FROM tasks
                 WHERE project_id = ?1 AND harness IS NOT NULL ORDER BY engine_id",
            )?;
            let rows = stmt.query_map([project_id], |r| {
                Ok(TaskAgent {
                    engine_id: r.get(0)?,
                    harness: r.get(1)?,
                    worktree: r.get(2)?,
                    worktree_at: r
                        .get::<_, Option<i64>>(3)?
                        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    // Dispatch records

    /// Spawn generations already recorded for each of a Project's tasks.
    pub fn dispatch_generations(&self, project_id: &str) -> Result<HashMap<String, Vec<String>>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT task_id, generation FROM dispatch_records WHERE project_id = ?1",
            )?;
            let rows = stmt.query_map([project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out: HashMap<String, Vec<String>> = HashMap::new();
            for row in rows {
                let (task, generation) = row?;
                out.entry(task).or_default().push(generation);
            }
            Ok(out)
        })
    }

    /// Stores the record of one spawn, assigning its id and time, and emits
    /// `dispatch.recorded`. A record that names no account gets the account
    /// the task runs under, if one is known. A relaunch that moved the worker
    /// to another account after a rate limit notes that failover. A
    /// generation already recorded for the task is left as it was and
    /// returns `None`.
    pub fn record_dispatch(
        &self,
        record: &DispatchRecord,
        generation: &str,
    ) -> Result<Option<DispatchRecord>> {
        self.write(|tx, events| {
            let mut record = DispatchRecord {
                id: new_id("dsp"),
                recorded_at: now_rfc3339(),
                ..record.clone()
            };
            if record.chosen.account.is_none() {
                record.chosen.account = tx
                    .query_row(
                        "SELECT account_id FROM tasks WHERE id = ?1",
                        [&record.task_id],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()?
                    .flatten();
            }
            if record.trigger == DispatchTrigger::Relaunch && record.failover.is_none() {
                if let Some(f) = failover::unrecorded(tx, &record.task_id)? {
                    record.summary = format!(
                        "{} Quark moved the worker from account {} to {} after a rate limit.",
                        record.summary,
                        f.from_account_id,
                        f.to_account_id.as_deref().unwrap_or("another account")
                    );
                    record.failover = Some(f);
                }
            }
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO dispatch_records
                     (id, task_id, project_id, generation, recorded_at, record)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    record.id,
                    record.task_id,
                    record.project_id,
                    generation,
                    record.recorded_at,
                    serde_json::to_string(&record)?
                ],
            )?;
            if inserted == 0 {
                return Ok(None);
            }
            append_event(
                tx,
                events,
                Some(&record.project_id),
                EventType::DispatchRecorded,
                serde_json::to_value(&record)?,
            )?;
            Ok(Some(record))
        })
    }

    /// A task's dispatch records, oldest first: its first spawn, then each
    /// relaunch.
    pub fn list_dispatch(&self, task_id: &str) -> Result<Vec<DispatchRecord>> {
        self.read(|c| {
            let known: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?1)
                     OR EXISTS (SELECT 1 FROM dispatch_records WHERE task_id = ?1)",
                [task_id],
                |r| r.get(0),
            )?;
            if !known {
                return Err(StoreError::NotFound);
            }
            let mut stmt = c.prepare(
                "SELECT record FROM dispatch_records WHERE task_id = ?1
                 ORDER BY recorded_at, id",
            )?;
            let rows = stmt.query_map([task_id], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(serde_json::from_str(&row?)?);
            }
            Ok(out)
        })
    }

    /// The worker host a task runs on, `None` for this machine.
    pub fn task_host(&self, id: &str) -> Result<Option<String>> {
        self.read(|c| {
            c.query_row("SELECT host FROM tasks WHERE id = ?1", [id], |r| r.get(0))
                .optional()?
                .ok_or(StoreError::NotFound)
        })
    }

    /// The task's working tree on its host ([`Store::task_host`]), if the
    /// engine reported one.
    pub fn task_worktree(&self, id: &str) -> Result<Option<String>> {
        self.read(|c| {
            c.query_row("SELECT worktree_path FROM tasks WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Every task of a Project with the offset its status log was read to.
    pub fn tail_targets(&self, project_id: &str) -> Result<Vec<TailTarget>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id, t.engine_id, COALESCE(s.byte_offset, 0)
                 FROM tasks t LEFT JOIN status_cursors s ON s.task_id = t.id
                 WHERE t.project_id = ?1 ORDER BY t.created_at, t.id",
            )?;
            let rows = stmt.query_map([project_id], |r| {
                Ok(TailTarget {
                    task_id: r.get(0)?,
                    engine_id: r.get(1)?,
                    offset: r.get::<_, i64>(2)? as u64,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records new status entries for a task and advances its cursor,
    /// emitting one `task.event` per entry. `from` must be the offset the
    /// entries were read from; a stale call (another refresh already moved the
    /// cursor) is dropped so entries are never recorded twice.
    pub fn apply_status(
        &self,
        task_id: &str,
        from: u64,
        entries: &[StatusEntry],
        next_offset: u64,
    ) -> Result<()> {
        self.write(|tx, events| {
            let (project_id, current): (String, Option<i64>) = tx
                .query_row(
                    "SELECT t.project_id, s.byte_offset
                     FROM tasks t LEFT JOIN status_cursors s ON s.task_id = t.id
                     WHERE t.id = ?1",
                    [task_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            if current.unwrap_or(0) as u64 != from {
                return Ok(());
            }
            for entry in entries {
                let ts = now_rfc3339();
                tx.execute(
                    "INSERT INTO task_events (task_id, project_id, kind, decision_key, note, raw, ts)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        task_id,
                        project_id,
                        entry.kind,
                        entry.decision_key,
                        entry.note,
                        entry.raw,
                        ts
                    ],
                )?;
                let event = TaskEvent {
                    id: tx.last_insert_rowid(),
                    task_id: task_id.to_string(),
                    project_id: project_id.clone(),
                    kind: entry.kind.clone(),
                    decision_key: entry.decision_key.clone(),
                    note: entry.note.clone(),
                    ts,
                };
                append_event(
                    tx,
                    events,
                    Some(&project_id),
                    EventType::TaskEvent,
                    serde_json::to_value(&event)?,
                )?;
            }
            if current.map(|c| c as u64) != Some(next_offset) {
                tx.execute(
                    "INSERT INTO status_cursors (task_id, byte_offset) VALUES (?1, ?2)
                     ON CONFLICT (task_id) DO UPDATE SET byte_offset = excluded.byte_offset",
                    params![task_id, next_offset as i64],
                )?;
            }
            Ok(())
        })
    }

    /// A task's activity log, oldest first, entries with `id > after`.
    pub fn list_task_events(
        &self,
        task_id: &str,
        after: i64,
        limit: u32,
    ) -> Result<Vec<TaskEvent>> {
        self.read(|c| {
            c.query_row("SELECT 1 FROM tasks WHERE id = ?1", [task_id], |_| Ok(()))
                .optional()?
                .ok_or(StoreError::NotFound)?;
            let mut stmt = c.prepare(
                "SELECT id, task_id, project_id, kind, decision_key, note, ts FROM task_events
                 WHERE task_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![task_id, after, limit], |r| {
                Ok(TaskEvent {
                    id: r.get(0)?,
                    task_id: r.get(1)?,
                    project_id: r.get(2)?,
                    kind: r.get(3)?,
                    decision_key: r.get(4)?,
                    note: r.get(5)?,
                    ts: r.get(6)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    // Decisions

    pub fn list_decisions(&self, state: Option<DecisionState>) -> Result<Vec<Decision>> {
        self.list_project_decisions(None, state)
    }

    /// Decisions in one Project (every Project when `None`), oldest first.
    /// With no `state`, worker questions still with the coordinator are
    /// left out: no person sees those.
    pub fn list_project_decisions(
        &self,
        project_id: Option<&str>,
        state: Option<DecisionState>,
    ) -> Result<Vec<Decision>> {
        self.read(|c| {
            let sql = format!(
                "{DECISION_SELECT} WHERE (state = ?1 OR (?1 IS NULL AND state != 'with_coordinator'))
                   AND (?2 IS NULL OR project_id = ?2)
                 ORDER BY opened_at, id"
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(
                params![state.map(decision_state_str), project_id],
                decision_from_row,
            )?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// One decision by id.
    pub fn get_decision(&self, id: &str) -> Result<Decision> {
        self.read(|c| {
            c.query_row(
                &format!("{DECISION_SELECT} WHERE id = ?1"),
                [id],
                decision_from_row,
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Where to answer a decision in its engine: the owning Project, the
    /// engine's id for the question and the Project's workspace, if attached.
    pub fn decision_target(&self, id: &str) -> Result<DecisionTarget> {
        self.read(|c| {
            c.query_row(
                "SELECT d.project_id, d.engine_id, d.state, p.workspace_path
                 FROM decisions d JOIN projects p ON p.id = d.project_id
                 WHERE d.id = ?1",
                [id],
                |r| {
                    Ok(DecisionTarget {
                        project_id: r.get(0)?,
                        engine_id: r.get(1)?,
                        open: r.get::<_, String>(2)? == "open",
                        workspace_path: r.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Records an answer the engine has accepted, emitting
    /// `decision.answered`. Conflicts when the decision already has an answer.
    pub fn answer_decision(&self, id: &str, answer: &str, answered_by: &str) -> Result<Decision> {
        self.answer_decision_with(id, answer, answered_by, &AnswerNote::default())
    }

    /// [`Self::answer_decision`] with the answerer's reason and channel.
    pub fn answer_decision_with(
        &self,
        id: &str,
        answer: &str,
        answered_by: &str,
        note: &AnswerNote,
    ) -> Result<Decision> {
        self.write(|tx, events| {
            let old = tx
                .query_row(
                    &format!("{DECISION_SELECT} WHERE id = ?1"),
                    [id],
                    decision_from_row,
                )
                .optional()?
                .ok_or(StoreError::NotFound)?;
            // A refresh that saw the hold go before this call recorded it
            // marks the decision answered elsewhere, with no answer; this
            // answer is the one that closed it.
            let answered_elsewhere = old.answer.is_none() && old.answered_by.is_none();
            if old.state != DecisionState::Open && !answered_elsewhere {
                return Err(StoreError::Conflict(
                    "the decision is already answered".into(),
                ));
            }
            let decision = Decision {
                state: DecisionState::Answered,
                answer: Some(answer.to_string()),
                answered_by: Some(answered_by.to_string()),
                answered_at: Some(now_rfc3339()),
                answered_via: note.via.clone(),
                answer_why: note.why.clone(),
                ..old
            };
            mark_answered(tx, events, &decision)?;
            Ok(decision)
        })
    }

    /// Projects the engine's open holds into decisions, as read by a refresh
    /// that started at `observed_at` (RFC 3339), before it read the holds.
    ///
    /// - A new hold opens a decision (`decision.opened`).
    /// - An open decision whose hold carries an answer, or whose hold is gone,
    ///   becomes answered (`decision.answered`). A hold that went without an
    ///   answer through Quark was answered elsewhere, so its `answer` and
    ///   `answered_by` stay empty.
    /// - A hold that comes back after its decision was answered is the
    ///   question asked again, and opens a new decision.
    ///
    /// Each change also needs `observed_at` to be later than the decision's
    /// last change, so a refresh that read the engine before an answer (or
    /// before the decision opened) cannot undo it.
    pub fn apply_holds(&self, project_id: &str, holds: &[Hold], observed_at: &str) -> Result<()> {
        self.write(|tx, events| {
            for hold in holds {
                let existing = tx
                    .query_row(
                        &format!(
                            "{DECISION_SELECT} WHERE project_id = ?1 AND engine_id = ?2
                             ORDER BY rowid DESC LIMIT 1"
                        ),
                        params![project_id, hold.id],
                        decision_from_row,
                    )
                    .optional()?;
                let brief = api_task_ids(tx, project_id, hold.brief.clone().normalized())?;
                match existing {
                    Some(old) if old.state == DecisionState::WithCoordinator => {
                        if hold.answer.is_some() {
                            let mut decision = Decision {
                                state: DecisionState::Answered,
                                answer: hold.answer.clone(),
                                answered_by: hold.answered_by.clone(),
                                answered_at: Some(now_rfc3339()),
                                ..old
                            };
                            number_if_unset(tx, &mut decision)?;
                            mark_answered(tx, events, &decision)?;
                        }
                    }
                    Some(old) if old.state == DecisionState::Open => {
                        // Once the coordinator framed it, its brief stands.
                        let framed = old.brief.asked_by.as_deref() == Some(COORDINATOR);
                        if hold.answer.is_none()
                            && !framed
                            && !brief.is_empty()
                            && brief != old.brief
                        {
                            // The asker added or changed its brief.
                            let decision = Decision { brief, ..old };
                            tx.execute(
                                "UPDATE decisions SET brief = ?2 WHERE id = ?1",
                                params![decision.id, serde_json::to_string(&decision.brief)?],
                            )?;
                            append_event(
                                tx,
                                events,
                                Some(project_id),
                                EventType::DecisionOpened,
                                serde_json::to_value(&decision)?,
                            )?;
                        } else if hold.answer.is_some() {
                            let decision = Decision {
                                state: DecisionState::Answered,
                                answer: hold.answer.clone(),
                                answered_by: hold.answered_by.clone(),
                                answered_at: Some(now_rfc3339()),
                                ..old
                            };
                            mark_answered(tx, events, &decision)?;
                        }
                    }
                    Some(old)
                        if hold.answer.is_some()
                            || !later(observed_at, old.answered_at.as_deref()) => {}
                    _ => open_decision(tx, events, project_id, hold)?,
                }
            }

            let open: Vec<(String, Decision)> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT engine_id, {DECISION_COLUMNS}
                     FROM decisions WHERE project_id = ?1
                       AND state IN ('open', 'with_coordinator')"
                ))?;
                let rows = stmt.query_map([project_id], |r| {
                    Ok((r.get(0)?, decision_from_row_at(r, 1)?))
                })?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for (engine_id, old) in open {
                // The daemon's own questions have no hold to go away.
                if failover::is_daemon_decision(&engine_id)
                    || holds.iter().any(|h| h.id == engine_id)
                    || !later(observed_at, Some(&old.opened_at))
                {
                    continue;
                }
                // A question the engine dropped because its task ended
                // says why it closed.
                let why = ended_task_reason(tx, old.task_id.as_deref())?;
                let mut decision = Decision {
                    state: DecisionState::Answered,
                    answered_at: Some(now_rfc3339()),
                    answer_why: why.map(|w| format!("Withdrawn: {w}")),
                    ..old
                };
                number_if_unset(tx, &mut decision)?;
                mark_answered(tx, events, &decision)?;
            }
            Ok(())
        })
    }

    /// The task decision `id` is about and why it no longer takes an
    /// answer, when that task is done, failed or cancelled. The
    /// coordinator's own questions are never about a task's worker, so they
    /// always take one.
    pub fn decision_task_ended(&self, id: &str) -> Result<Option<(String, String)>> {
        self.read(|c| {
            let row: Option<(String, Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT d.engine_id, d.task_id, t.state
                     FROM decisions d LEFT JOIN tasks t ON t.id = d.task_id
                     WHERE d.id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((engine_id, Some(task_id), Some(state))) = row else {
                return Ok(None);
            };
            if coordinator_decision_key(&engine_id).is_some()
                || coordinator_prompt_key(&engine_id).is_some()
            {
                return Ok(None);
            }
            let state = TaskState::parse(&state);
            Ok(state.is_finished().then(|| (task_id, ended_reason(state))))
        })
    }

    /// Closes every decision still waiting on task `task_id` (its worker's
    /// questions, and the daemon's own about it) because the task ended:
    /// each is recorded as withdrawn with `reason`, and nothing is sent to
    /// any worker. Returns the closed decisions.
    pub fn withdraw_task_decisions(&self, task_id: &str, reason: &str) -> Result<Vec<Decision>> {
        self.write(|tx, events| {
            let open: Vec<Decision> = {
                let mut stmt = tx.prepare(&format!(
                    "{DECISION_SELECT} WHERE task_id = ?1
                       AND state IN ('open', 'with_coordinator')
                     ORDER BY rowid"
                ))?;
                let rows = stmt.query_map([task_id], decision_from_row)?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            let mut closed = Vec::with_capacity(open.len());
            for old in open {
                let mut d = Decision {
                    state: DecisionState::Answered,
                    answered_at: Some(now_rfc3339()),
                    answer_why: Some(format!("Withdrawn: {}", reason.trim())),
                    ..old
                };
                number_if_unset(tx, &mut d)?;
                mark_answered(tx, events, &d)?;
                closed.push(d);
            }
            Ok(closed)
        })
    }

    // Transcripts

    /// The API id of the task the engine knows as `engine_id`.
    pub fn task_id_for_engine(&self, project_id: &str, engine_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT id FROM tasks WHERE project_id = ?1 AND engine_id = ?2",
                params![project_id, engine_id],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// The session log a transcript source was last read from, and the offset
    /// to continue at.
    pub fn transcript_cursor(&self, source: &TranscriptSource) -> Result<Option<(String, u64)>> {
        self.read(|c| {
            Ok(c.query_row(
                r#"SELECT path, "offset" FROM transcript_index WHERE source = ?1"#,
                [source.key()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()?)
        })
    }

    /// Whether `source`'s conversation could not be read when last tried.
    pub fn transcript_unreadable(&self, source: &TranscriptSource) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT unreadable FROM transcript_index WHERE source = ?1",
                [source.key()],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
        })
    }

    /// Records whether `source`'s conversation can be read. What was read of
    /// it stays, and so does its cursor.
    pub fn set_transcript_unreadable(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        unreadable: bool,
    ) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                r#"INSERT INTO transcript_index
                       (source, project_id, path, "offset", updated_at, unreadable)
                   VALUES (?1, ?2, '', 0, ?3, ?4)
                   ON CONFLICT (source) DO UPDATE SET unreadable = excluded.unreadable"#,
                params![source.key(), project_id, now_rfc3339(), unreadable],
            )?;
            Ok(())
        })
    }

    /// When `source`'s log was last read further.
    pub fn transcript_read_at(
        &self,
        source: &TranscriptSource,
    ) -> Result<Option<time::OffsetDateTime>> {
        let at: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT updated_at FROM transcript_index WHERE source = ?1",
                [source.key()],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        Ok(at.and_then(|t| {
            time::OffsetDateTime::parse(&t, &time::format_description::well_known::Rfc3339).ok()
        }))
    }

    /// Transcript entries already projected for `source`, oldest first, at
    /// most `limit`: those with event `seq > after`, or with no `after` the
    /// newest `limit` (what a chat shows when it opens).
    pub fn transcript(
        &self,
        source: &TranscriptSource,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<TranscriptItem>> {
        let (event_type, key, id) = match source {
            TranscriptSource::Coordinator { project_id } => (
                EventType::CoordinatorMessage,
                "$.coordinator_id",
                project_id,
            ),
            TranscriptSource::Task { task_id } => {
                (EventType::WorkerTranscript, "$.task_id", task_id)
            }
        };
        self.read(|c| {
            let sql = if after.is_some() {
                "SELECT seq, json_extract(payload, '$.entry'), json_extract(payload, '$.message_id')
                 FROM events
                 WHERE type = ?1 AND json_extract(payload, ?2) = ?3 AND seq > ?4
                 ORDER BY seq LIMIT ?5"
            } else {
                "SELECT seq, json_extract(payload, '$.entry'), json_extract(payload, '$.message_id')
                 FROM events
                 WHERE type = ?1 AND json_extract(payload, ?2) = ?3 AND seq > ?4
                 ORDER BY seq DESC LIMIT ?5"
            };
            let mut stmt = c.prepare(sql)?;
            let mut rows = stmt
                .query_map(
                    params![event_type.as_str(), key, id, after.unwrap_or(0), limit],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if after.is_none() {
                rows.reverse();
            }
            let mut out = Vec::new();
            for (id, entry, message_id) in rows {
                let entry: quark_systems::TranscriptEntry = serde_json::from_str(&entry)?;
                if recorded_compaction_summary(&entry) {
                    continue;
                }
                out.push(TranscriptItem {
                    id,
                    entry,
                    message_id,
                });
            }
            Ok(out)
        })
    }

    /// The newest user entry of a Project's coordinator conversation that
    /// `wanted` accepts, read newest first so only the tail is decoded.
    pub fn last_coordinator_prompt(
        &self,
        project_id: &str,
        wanted: impl Fn(&quark_systems::TranscriptEntry) -> bool,
    ) -> Result<Option<quark_systems::TranscriptEntry>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT json_extract(payload, '$.entry') FROM events
                 WHERE type = ?1 AND json_extract(payload, '$.coordinator_id') = ?2
                   AND json_extract(payload, '$.entry.role') = 'user'
                 ORDER BY seq DESC",
            )?;
            let mut rows =
                stmt.query(params![EventType::CoordinatorMessage.as_str(), project_id])?;
            while let Some(row) = rows.next()? {
                let entry: quark_systems::TranscriptEntry =
                    serde_json::from_str(&row.get::<_, String>(0)?)?;
                if !recorded_compaction_summary(&entry) && wanted(&entry) {
                    return Ok(Some(entry));
                }
            }
            Ok(None)
        })
    }

    /// Those of `entries`, a session log read from its start, that `source`
    /// has not recorded, after taking out what it recorded from `strays`:
    /// entries of logs that were never its conversation. An entry is known
    /// by its role and the time the harness gave it, and the log was read up
    /// to the last known one: what is missing before that was pruned, or left
    /// out by the version that read it. A message the daemon typed in was
    /// recorded at its own time, so it is known by its text near then.
    /// Also whether anything of this log was recorded before.
    pub fn unrecorded_transcript(
        &self,
        source: &TranscriptSource,
        entries: &[TranscriptEntry],
        strays: &[TranscriptEntry],
    ) -> Result<(Vec<TranscriptEntry>, bool)> {
        /// Longest between typing a message in and the harness logging it.
        const TYPED_WITHIN: time::Duration = time::Duration::minutes(10);
        type Key = (u8, time::OffsetDateTime);
        fn key(e: &TranscriptEntry) -> Option<Key> {
            use time::format_description::well_known::Rfc3339;
            let ts = time::OffsetDateTime::parse(e.ts.as_deref()?, &Rfc3339).ok()?;
            Some((e.role as u8, ts))
        }
        let stray: HashSet<Key> = strays.iter().filter_map(key).collect();
        let mut known: HashSet<Key> = HashSet::new();
        let mut typed: Vec<(time::OffsetDateTime, String, String)> = Vec::new();
        let mut gone: Vec<i64> = Vec::new();
        for item in self.transcript(source, Some(0), u32::MAX)? {
            let Some(k) = key(&item.entry) else { continue };
            if let Some(id) = item.message_id {
                typed.push((k.1, item.entry.text.trim().to_string(), id));
            } else if stray.contains(&k) {
                gone.push(item.id);
            } else {
                known.insert(k);
            }
        }
        let read = entries
            .iter()
            .rposition(|e| key(e).is_some_and(|k| known.contains(&k)))
            .map_or(0, |last| last + 1);
        let mut seen: Vec<String> = Vec::new();
        let fresh = entries[read..]
            .iter()
            .filter(|e| {
                let Some(k) = key(e) else { return true };
                if e.role != quark_systems::TranscriptRole::User {
                    return true;
                }
                let text = quark_redact::redact_prose(e.text.trim());
                let at = typed.iter().position(|(ts, said, _)| {
                    (*ts - k.1).abs() <= TYPED_WITHIN && quark_redact::redact_prose(said) == text
                });
                match at {
                    Some(i) => {
                        seen.push(typed.swap_remove(i).2);
                        false
                    }
                    None => true,
                }
            })
            .cloned()
            .collect();
        self.write(|tx, _| {
            for seq in &gone {
                tx.execute("DELETE FROM events WHERE seq = ?1", [seq])?;
            }
            for id in &seen {
                outbox::mark_seen(tx, id)?;
            }
            Ok(())
        })?;
        Ok((fresh, read > 0))
    }

    /// Appends one event per entry read from `path` and moves the source's
    /// cursor to `next_offset`, atomically, so a restart neither repeats nor
    /// skips an entry.
    pub fn apply_transcript(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        path: &str,
        next_offset: u64,
        entries: &[TranscriptEntry],
    ) -> Result<()> {
        self.write(|tx, events| {
            let mut opening = HashSet::new();
            for entry in entries {
                let (event_type, payload) = match source {
                    TranscriptSource::Coordinator { project_id } => {
                        pull_requests::note_coordinator_entry(
                            tx,
                            events,
                            project_id,
                            entry,
                            &mut opening,
                        )?;
                        // A message the daemon typed in is recorded once,
                        // with its id, where it was sent.
                        match outbox::claim_logged_message(tx, project_id, entry)? {
                            outbox::Logged::Duplicate => continue,
                            outbox::Logged::Record(m) => {
                                outbox::record_logged(tx, events, &m, entry)?;
                                continue;
                            }
                            outbox::Logged::Unknown => {}
                        }
                        (
                            EventType::CoordinatorMessage,
                            serde_json::json!({ "coordinator_id": project_id, "entry": entry }),
                        )
                    }
                    TranscriptSource::Task { task_id } => (
                        EventType::WorkerTranscript,
                        serde_json::json!({ "task_id": task_id, "entry": entry }),
                    ),
                };
                append_event(tx, events, Some(project_id), event_type, payload)?;
            }
            tx.execute(
                r#"INSERT INTO transcript_index (source, project_id, path, "offset", updated_at)
                   VALUES (?1, ?2, ?3, ?4, ?5)
                   ON CONFLICT (source) DO UPDATE SET
                       path = excluded.path, "offset" = excluded."offset",
                       updated_at = excluded.updated_at"#,
                params![
                    source.key(),
                    project_id,
                    path,
                    next_offset as i64,
                    now_rfc3339()
                ],
            )?;
            Ok(())
        })
    }

    /// Engine task id to daemon task id for one Project.
    pub fn task_ids_by_engine(&self, project_id: &str) -> Result<HashMap<String, String>> {
        self.read(|c| {
            let mut stmt = c.prepare("SELECT engine_id, id FROM tasks WHERE project_id = ?1")?;
            let rows = stmt.query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    // Terminal output

    /// Appends `worker.output` events in one transaction and returns them.
    pub fn append_terminal_output(&self, chunks: &[TerminalOutput]) -> Result<Vec<Event>> {
        self.write(|tx, events| {
            for chunk in chunks {
                let project_id = chunk.project_id.as_deref();
                let size = chunk.output.data_b64.len() / 4 * 3;
                append_subject_event(
                    tx,
                    events,
                    project_id,
                    EventType::WorkerOutput,
                    serde_json::to_value(&chunk.output)?,
                    Some((&chunk.output.terminal_id, size)),
                )?;
            }
            Ok(events.clone())
        })
    }

    /// Deletes a terminal's oldest output events so that about `keep_bytes`
    /// remain, then everything before the oldest snapshot still kept, so a
    /// replay of the terminal starts from a full screen. Replay after pruning
    /// has `seq` gaps; `seq` stays strictly increasing.
    pub fn prune_terminal_output(&self, terminal_id: &str, keep_bytes: u64) -> Result<usize> {
        self.read(|c| {
            let cutoff: Option<i64> = c.query_row(
                "SELECT MIN(seq) FROM (
                     SELECT seq, SUM(size) OVER (ORDER BY seq DESC) AS kept
                     FROM events WHERE subject = ?1
                 ) WHERE kept <= ?2",
                params![terminal_id, keep_bytes as i64],
                |r| r.get(0),
            )?;
            let Some(cutoff) = cutoff else {
                return Ok(0);
            };
            let snapshot: Option<i64> = c.query_row(
                "SELECT MIN(seq) FROM events
                 WHERE subject = ?1 AND seq >= ?2
                   AND json_extract(payload, '$.kind') = 'snapshot'",
                params![terminal_id, cutoff],
                |r| r.get(0),
            )?;
            Ok(c.execute(
                "DELETE FROM events WHERE subject = ?1 AND seq < ?2",
                params![terminal_id, snapshot.unwrap_or(cutoff)],
            )?)
        })
    }

    /// Whether the terminal's oldest kept event is a snapshot. Looks up
    /// only this terminal, through the `events_subject` index, so it
    /// stays cheap no matter how much other history the log holds.
    pub fn first_terminal_output_is_snapshot(&self, terminal_id: &str) -> Result<bool> {
        self.read(|c| {
            match c.query_row(
                FIRST_TERMINAL_OUTPUT_IS_SNAPSHOT_SQL,
                params![terminal_id],
                |r| r.get::<_, Option<bool>>(0),
            ) {
                Ok(is_snapshot) => Ok(is_snapshot.unwrap_or(false)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
    }

    /// Trims the output of a terminal whose task finished: deletes
    /// everything before the newest snapshot that still leaves at least
    /// `keep_bytes`, so a replay starts from a full screen. A terminal with
    /// no such snapshot is left as it is.
    pub fn trim_finished_terminal(&self, terminal_id: &str, keep_bytes: u64) -> Result<usize> {
        self.read(|c| {
            let start: Option<i64> = c.query_row(
                "SELECT MAX(seq) FROM (
                     SELECT seq, payload, SUM(size) OVER (ORDER BY seq DESC) AS kept
                     FROM events WHERE subject = ?1 AND type = 'worker.output'
                 ) WHERE kept >= ?2 AND json_extract(payload, '$.kind') = 'snapshot'",
                params![terminal_id, keep_bytes as i64],
                |r| r.get(0),
            )?;
            let Some(start) = start else {
                return Ok(0);
            };
            Ok(c.execute(
                "DELETE FROM events WHERE subject = ?1 AND type = 'worker.output' AND seq < ?2",
                params![terminal_id, start],
            )?)
        })
    }

    /// Done or failed tasks, last changed before `before`, whose terminal
    /// still keeps more than `keep_bytes` of output.
    pub fn finished_terminals_over(&self, before: &str, keep_bytes: u64) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id FROM tasks t JOIN events e ON e.subject = t.id
                 WHERE t.state IN ('done', 'failed', 'cancelled') AND t.updated_at < ?1
                   AND e.type = 'worker.output'
                 GROUP BY t.id HAVING SUM(e.size) > ?2",
            )?;
            let rows = stmt.query_map(params![before, keep_bytes as i64], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Done or failed tasks, last changed before `before`, that still keep
    /// any terminal output.
    pub fn finished_terminals_before(&self, before: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id FROM tasks t
                 WHERE t.state IN ('done', 'failed', 'cancelled') AND t.updated_at < ?1
                   AND EXISTS (SELECT 1 FROM events e
                               WHERE e.subject = t.id AND e.type = 'worker.output')",
            )?;
            let rows = stmt.query_map([before], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Worker terminals whose task is gone (cleared from the store, or its
    /// Project deleted) and whose newest output is older than `before`.
    pub fn orphan_worker_terminals(&self, before: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT subject FROM events
                 WHERE type = 'worker.output' AND subject IS NOT NULL
                   AND json_extract(payload, '$.role') = 'worker'
                   AND subject NOT IN (SELECT id FROM tasks)
                 GROUP BY subject HAVING MAX(ts) < ?1",
            )?;
            let rows = stmt.query_map([before], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Deletes all of a terminal's output. Returns how many events went.
    pub fn drop_terminal_output(&self, terminal_id: &str) -> Result<usize> {
        self.read(|c| {
            Ok(c.execute(
                "DELETE FROM events WHERE subject = ?1 AND type = 'worker.output'",
                [terminal_id],
            )?)
        })
    }

    /// Deletes up to `limit` change notices older than `before`: every event
    /// but terminal output and transcripts. They only tell a connected
    /// client what changed; the rows they describe (tasks, decisions, pull
    /// requests...) keep the state. Returns how many went.
    pub fn prune_notices(&self, before: &str, limit: u32) -> Result<usize> {
        self.read(|c| {
            Ok(c.execute(
                "DELETE FROM events WHERE seq IN (
                     SELECT seq FROM events
                     WHERE ts < ?1
                       AND type NOT IN ('worker.output', 'worker.transcript', 'coordinator.message')
                     ORDER BY seq LIMIT ?2
                 )",
                params![before, limit],
            )?)
        })
    }

    /// Bytes and events per event type, largest first, for diagnostics.
    pub fn event_sizes(&self) -> Result<Vec<(String, u64, u64)>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT type, COUNT(*), SUM(LENGTH(payload)) FROM events
                 GROUP BY type ORDER BY 3 DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Gives free pages back to the filesystem when at least `min_free`
    /// bytes and a quarter of the file are free, as after the first prune of a
    /// long-running home. Returns the bytes freed.
    pub fn vacuum_if_mostly_free(&self, min_free: u64) -> Result<u64> {
        self.read(|c| {
            let (free, total): (i64, i64) = c.query_row(
                "SELECT f.freelist_count * s.page_size, n.page_count * s.page_size
                 FROM pragma_freelist_count f, pragma_page_count n, pragma_page_size s",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if (free as u64) < min_free || free * 4 < total {
                return Ok(0);
            }
            c.execute_batch("VACUUM")?;
            Ok(free as u64)
        })
    }

    // Adapter calls

    /// Deletes up to `limit` adapter calls that succeeded before
    /// `ok_before` or failed before `failed_before`. Returns how many went,
    /// so a caller clears a backlog in batches without holding the store.
    pub fn prune_adapter_calls(
        &self,
        ok_before: &str,
        failed_before: &str,
        limit: u32,
    ) -> Result<usize> {
        self.read(|c| {
            Ok(c.execute(
                "DELETE FROM adapter_calls WHERE id IN (
                     SELECT id FROM adapter_calls
                     WHERE (ok = 1 AND ts < ?1) OR (ok = 0 AND ts < ?2)
                     LIMIT ?3
                 )",
                params![ok_before, failed_before, limit],
            )?)
        })
    }

    /// Outcomes of a Project's most recent adapter calls for `operation`
    /// (`snapshot`, `gates`, `dispatch`...), newest first: whether each
    /// succeeded and its failure detail.
    pub fn recent_adapter_calls(
        &self,
        project_id: &str,
        operation: &str,
        limit: u32,
    ) -> Result<Vec<(bool, Option<String>)>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT ok, detail FROM adapter_calls
                 WHERE project_id = ?1 AND operation = ?2 ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![project_id, operation, limit], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn record_adapter_call(
        &self,
        project_id: Option<&str>,
        operation: &str,
        ok: bool,
        duration_ms: u64,
        detail: Option<&str>,
    ) -> Result<()> {
        self.read(|c| {
            c.execute(
                "INSERT INTO adapter_calls (ts, project_id, operation, ok, duration_ms, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    now_rfc3339(),
                    project_id,
                    operation,
                    ok,
                    duration_ms as i64,
                    detail
                ],
            )?;
            Ok(())
        })
    }
}

/// Ids of the Project's tasks whose pull requests all landed (see
/// [`pull_requests::TASK_LANDED`]).
fn landed_tasks(tx: &Transaction, project_id: &str) -> Result<HashSet<String>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT tasks.id FROM tasks WHERE tasks.project_id = ?1 AND {}",
        pull_requests::TASK_LANDED
    ))?;
    let rows = stmt.query_map([project_id], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Keeps every pull request the engine reports for a task, so one it
/// reported before its newest is still tracked. One taken off the task
/// ([`Store::remove_pull_request`]) stays off.
fn record_task_pull_requests(tx: &Transaction, task_id: &str, et: &EngineTask) -> Result<()> {
    let now = now_rfc3339();
    for url in et.pull_request_urls.iter().chain(&et.pull_request_url) {
        tx.execute(
            "INSERT OR IGNORE INTO task_pull_requests (task_id, url, created_at)
             SELECT ?1, ?2, ?3 WHERE NOT EXISTS (SELECT 1 FROM removed_task_pull_requests
                 WHERE task_id = ?1 AND url = ?2)",
            params![task_id, url, now],
        )?;
    }
    Ok(())
}

/// The task's main pull request as the engine reports it. When that one was
/// taken off the task (a snapshot read before the removal), the newest it
/// still has.
fn kept_pull_request_url(
    tx: &Transaction,
    task_id: &str,
    et: &EngineTask,
) -> Result<Option<String>> {
    let Some(url) = &et.pull_request_url else {
        return Ok(None);
    };
    let removed: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM removed_task_pull_requests
             WHERE task_id = ?1 AND url = ?2)",
        params![task_id, url],
        |r| r.get(0),
    )?;
    if !removed {
        return Ok(Some(url.clone()));
    }
    Ok(tx
        .query_row(
            "SELECT url FROM task_pull_requests WHERE task_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The state and note a task has once its pull request merged. A task that
/// is already done keeps its note, so an engine that keeps reporting the
/// finished task changes nothing.
fn merged_state(old: &Task) -> (TaskState, Option<String>) {
    match old.state {
        TaskState::Done => (TaskState::Done, old.state_note.clone()),
        _ => (TaskState::Done, Some(MERGED_NOTE.to_string())),
    }
}

const MERGED_NOTE: &str = "Pull request merged";

/// Moves a task whose pull requests landed to done and emits
/// `task.state_changed`; a task already done is left alone.
fn finish_task(tx: &Transaction, events: &mut Vec<Event>, old: &Task) -> Result<()> {
    if old.state == TaskState::Done {
        return Ok(());
    }
    let (state, state_note) = merged_state(old);
    let task = Task {
        state,
        state_note,
        updated_at: now_rfc3339(),
        ..old.clone()
    };
    tx.execute(
        "UPDATE tasks SET state = ?2, state_note = ?3, updated_at = ?4 WHERE id = ?1",
        params![
            task.id,
            task.state.as_str(),
            task.state_note,
            task.updated_at
        ],
    )?;
    append_event(
        tx,
        events,
        Some(&task.project_id),
        EventType::TaskStateChanged,
        serde_json::json!({ "task": task, "previous_state": old.state }),
    )
}

fn append_event(
    tx: &Transaction,
    events: &mut Vec<Event>,
    project_id: Option<&str>,
    event_type: EventType,
    mut payload: serde_json::Value,
) -> Result<()> {
    // Agents print keys and people paste them: a transcript is kept without.
    // What else is stored loses them in `append_subject_event`.
    if matches!(
        event_type,
        EventType::CoordinatorMessage | EventType::WorkerTranscript
    ) {
        quark_redact::redact_json(&mut payload);
    }
    append_subject_event(tx, events, project_id, event_type, payload, None)
}

/// [`append_event`] tagged with a subject and size for per-subject pruning.
fn append_subject_event(
    tx: &Transaction,
    events: &mut Vec<Event>,
    project_id: Option<&str>,
    event_type: EventType,
    payload: serde_json::Value,
    subject: Option<(&str, usize)>,
) -> Result<()> {
    let ts = now_rfc3339();
    // Stored without secrets; the clients connected now get it as it is, so
    // a queued message can still be edited. Terminal output is raw bytes.
    let mut stored = payload.clone();
    if event_type != EventType::WorkerOutput {
        quark_redact::redact_json(&mut stored);
    }
    // The event log never carries who started something or who is
    // accountable: names, issuers and subjects live in the store's
    // attribution columns and the API, not in stored events. This
    // is the one place every stored event passes through.
    strip_attribution(&mut stored);
    tx.execute(
        "INSERT INTO events (project_id, type, ts, payload, subject, size)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            project_id,
            event_type.as_str(),
            ts,
            stored.to_string(),
            subject.map(|s| s.0),
            subject.map(|s| s.1 as i64)
        ],
    )?;
    events.push(Event {
        seq: tx.last_insert_rowid(),
        project_id: project_id.map(str::to_string),
        event_type,
        ts,
        payload,
    });
    Ok(())
}

/// Removes `started_by` and `accountable` keys at every depth of a
/// stored event payload, so no person snapshot reaches the event log.
fn strip_attribution(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("started_by");
            map.remove("accountable");
            for v in map.values_mut() {
                strip_attribution(v);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                strip_attribution(v);
            }
        }
        _ => {}
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::now_v7().simple())
}

/// Whether `id` has the shape of a Project id: `prj_` then 1 to 64 lowercase
/// letters, digits, `-` or `_`.
pub fn valid_project_id(id: &str) -> bool {
    id.strip_prefix("prj_").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    })
}

const PROJECT_SELECT: &str = "SELECT id, name, goal, workspace_path, created_at, updated_at, \
                              status, status_detail, spec, project_repo_path, \
                              standing_approval, archived_at, hidden, icon, icon_color, \
                              parent_id, started_by_kind, started_by_ref, started_by_issuer, \
                              started_by_subject, started_by_name, started_by_proof, \
                              accountable_source, accountable_issuer, accountable_subject, \
                              accountable_name, accountable_proof, provenance_device_id, \
                              started_by_id, accountable_id FROM projects";

/// The creation inputs kept with a Project row.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ProjectSpec {
    #[serde(default)]
    repos: Vec<RepoSource>,
    agent_config: Option<AgentConfig>,
    dispatch_preset: Option<DispatchPreset>,
    delivery: Option<DeliveryPolicy>,
    #[serde(default, skip_serializing_if = "is_default")]
    merge_targets: MergeTargets,
    #[serde(default, skip_serializing_if = "is_default")]
    merge_cooldown_minutes: u32,
    #[serde(default)]
    merge_cooldown_reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    merge_recheck: quark_systems::MergeRecheck,
    #[serde(
        default = "default_merge_recheck_exempt_spec",
        skip_serializing_if = "is_default_exempt"
    )]
    merge_recheck_exempt: Vec<String>,
}

fn default_merge_recheck_exempt_spec() -> Vec<String> {
    quark_systems::default_merge_recheck_exempt()
}

fn is_default_exempt(v: &[String]) -> bool {
    *v == default_merge_recheck_exempt_spec()
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

fn spec_json(p: &Project) -> Result<String> {
    Ok(serde_json::to_string(&ProjectSpec {
        repos: p.repos.clone(),
        agent_config: p.agent_config.clone(),
        dispatch_preset: p.dispatch_preset,
        delivery: p.delivery,
        merge_targets: p.merge_targets.clone(),
        merge_cooldown_minutes: p.merge_cooldown_minutes,
        merge_cooldown_reviewer: p.merge_cooldown_reviewer.clone(),
        merge_recheck: p.merge_recheck,
        merge_recheck_exempt: p.merge_recheck_exempt.clone(),
    })?)
}

/// Mirrors `targets` into the `merge_targets` table, which the PR center's
/// queries read (see `pull_requests::is_target`): one `*` row per repo
/// whose pull requests may merge into any branch.
fn write_merge_targets(tx: &Transaction, project_id: &str, targets: &MergeTargets) -> Result<()> {
    tx.execute(
        "DELETE FROM merge_targets WHERE project_id = ?1",
        [project_id],
    )?;
    for repo in &targets.any_branch {
        tx.execute(
            "INSERT INTO merge_targets (project_id, repo, branch, allowed, standing_approval)
             VALUES (?1, ?2, '*', 1, NULL)",
            params![project_id, repo],
        )?;
    }
    Ok(())
}

fn get_project(c: &Connection, id: &str) -> Result<Project> {
    c.query_row(
        &format!("{PROJECT_SELECT} WHERE id = ?1"),
        [id],
        project_from_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

fn project_from_row(r: &Row) -> rusqlite::Result<Project> {
    let spec: ProjectSpec = r
        .get::<_, Option<String>>(8)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        goal: r.get(2)?,
        workspace_path: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        status: ProjectStatus::parse(&r.get::<_, String>(6)?),
        status_detail: r.get(7)?,
        repos: spec.repos,
        agent_config: spec.agent_config,
        dispatch_preset: spec.dispatch_preset,
        delivery: spec.delivery,
        merge_targets: spec.merge_targets,
        project_repo_path: r.get(9)?,
        standing_approval: r.get(10)?,
        merge_cooldown_minutes: spec.merge_cooldown_minutes,
        merge_cooldown_reviewer: spec.merge_cooldown_reviewer,
        merge_recheck: spec.merge_recheck,
        merge_recheck_exempt: spec.merge_recheck_exempt,
        archived_at: r.get(11)?,
        hidden: r.get(12)?,
        icon: r.get(13)?,
        icon_color: r.get(14)?,
        parent_id: r.get(15)?,
        started_by: attribution::started_by_from_row_at(r, 16, 28)?,
        accountable: attribution::accountable_from_row_at(r, 22, 29)?,
    })
}

/// The row removal behind [`Store::delete_project`] and
/// [`Store::delete_project_audited`]. When `entry` is given it is
/// written with [`Store::record_audit_in_tx`] in this transaction,
/// so a failed audit write rolls the deletion back with it.
fn delete_project_tx(
    tx: &Transaction,
    events: &mut Vec<Event>,
    id: &str,
    entry: Option<&AuditEntry>,
) -> Result<()> {
    let project = get_project(tx, id)?;
    tx.execute("DELETE FROM dispatch_records WHERE project_id = ?1", [id])?;
    // `pending_agent_generations` and `coordinator_switch_starts`
    // cascade with the Project (and its switches) through their
    // foreign keys in 0099, like the other generation tables.
    tx.execute("DELETE FROM adapter_calls WHERE project_id = ?1", [id])?;
    tx.execute("DELETE FROM projects WHERE id = ?1", [id])?;
    tx.execute(
        "UPDATE projects SET parent_id = NULL WHERE parent_id = ?1",
        [id],
    )?;
    append_event(
        tx,
        events,
        Some(id),
        EventType::ProjectDeleted,
        serde_json::to_value(ProjectDeleted {
            id: project.id,
            name: project.name,
        })?,
    )?;
    if let Some(entry) = entry {
        Store::record_audit_in_tx(tx, entry)?;
    }
    Ok(())
}

const TASK_COLUMNS: &str = "id, project_id, title, kind, state, state_note, harness, \
                            pull_request_url, created_at, updated_at, account_id, failovers, \
                            COALESCE(model_seen, model), branch, cleared_at, host, parked_at, warnings, \
                            started_by_kind, started_by_ref, started_by_issuer, started_by_subject, \
                            started_by_name, started_by_proof, accountable_source, \
                            accountable_issuer, accountable_subject, accountable_name, \
                            accountable_proof, provenance_device_id, started_by_id, accountable_id, \
                            process_only, no_sign_of_life_since";
const TASK_SELECT: &str = "SELECT id, project_id, title, kind, state, state_note, harness, \
                           pull_request_url, created_at, updated_at, account_id, failovers, \
                           COALESCE(model_seen, model), branch, cleared_at, host, parked_at, warnings, \
                           started_by_kind, started_by_ref, started_by_issuer, started_by_subject, \
                           started_by_name, started_by_proof, accountable_source, \
                           accountable_issuer, accountable_subject, accountable_name, \
                           accountable_proof, provenance_device_id, started_by_id, accountable_id, \
                           process_only, no_sign_of_life_since \
                           FROM tasks";

fn task_from_row(r: &Row) -> rusqlite::Result<Task> {
    task_from_row_at(r, 0)
}

fn task_from_row_at(r: &Row, i: usize) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(i)?,
        project_id: r.get(i + 1)?,
        title: r.get(i + 2)?,
        kind: r
            .get::<_, Option<String>>(i + 3)?
            .as_deref()
            .and_then(TaskKind::parse),
        state: TaskState::parse(&r.get::<_, String>(i + 4)?),
        state_note: r.get(i + 5)?,
        harness: r.get(i + 6)?,
        pull_request_url: r.get(i + 7)?,
        created_at: r.get(i + 8)?,
        updated_at: r.get(i + 9)?,
        account_id: r.get(i + 10)?,
        // Written only by this daemon; an unreadable value reads as none.
        failovers: serde_json::from_str(&r.get::<_, String>(i + 11)?).unwrap_or_default(),
        model: r.get(i + 12)?,
        branch: r.get(i + 13)?,
        cleared_at: r.get(i + 14)?,
        host: r.get(i + 15)?,
        parked_at: r.get(i + 16)?,
        warnings: serde_json::from_str::<Vec<quark_systems::TaskWarning>>(
            &r.get::<_, Option<String>>(i + 17)?.unwrap_or_default(),
        )
        .unwrap_or_default(),
        started_by: attribution::started_by_from_row_at(r, i + 18, i + 30)?,
        accountable: attribution::accountable_from_row_at(r, i + 24, i + 31)?,
        process_only: serde_json::from_str::<quark_systems::ProcessOnly>(
            &r.get::<_, Option<String>>(i + 32)?.unwrap_or_default(),
        )
        .unwrap_or_default(),
        no_sign_of_life_since: r.get(i + 33)?,
    })
}

/// The columns [`decision_from_row_at`] reads, in order.
macro_rules! decision_columns {
    () => {
        "id, project_id, task_id, question, state, answer, answered_by, opened_at, \
         answered_at, number, brief, answered_via, answer_why, outcome, acted_at, rule_id, \
         made_rule_id, bead_id"
    };
}

const DECISION_COLUMNS: &str = decision_columns!();
const DECISION_SELECT: &str = concat!("SELECT ", decision_columns!(), " FROM decisions");

fn decision_state_str(s: DecisionState) -> &'static str {
    s.as_str()
}

fn decision_from_row(r: &Row) -> rusqlite::Result<Decision> {
    decision_from_row_at(r, 0)
}

/// A decision whose `DECISION_SELECT` columns start at column `i`.
fn decision_from_row_at(r: &Row, i: usize) -> rusqlite::Result<Decision> {
    Ok(Decision {
        id: r.get(i)?,
        project_id: r.get(i + 1)?,
        task_id: r.get(i + 2)?,
        question: r.get(i + 3)?,
        state: DecisionState::parse(&r.get::<_, String>(i + 4)?),
        answer: r.get(i + 5)?,
        answered_by: r.get(i + 6)?,
        opened_at: r.get(i + 7)?,
        answered_at: r.get(i + 8)?,
        number: r.get(i + 9)?,
        // Written only by this daemon; an unreadable brief reads as empty.
        brief: serde_json::from_str(&r.get::<_, String>(i + 10)?).unwrap_or_default(),
        answered_via: r.get(i + 11)?,
        answer_why: r.get(i + 12)?,
        outcome: r.get(i + 13)?,
        acted_at: r.get(i + 14)?,
        rule_id: r.get(i + 15)?,
        made_rule_id: r.get(i + 16)?,
        bead_id: r.get(i + 17)?,
    })
}

/// Whether RFC 3339 time `a` is strictly later than `b`. An absent `b` is
/// the distant past; an unparsable time is never later, so nothing changes.
pub(crate) fn later(a: &str, b: Option<&str>) -> bool {
    use time::format_description::well_known::Rfc3339;
    let Ok(a) = time::OffsetDateTime::parse(a, &Rfc3339) else {
        return false;
    };
    match b {
        None => true,
        Some(b) => time::OffsetDateTime::parse(b, &Rfc3339).is_ok_and(|b| a > b),
    }
}

/// How Claude Code opens the summary it leaves after compacting a
/// conversation.
const COMPACTION_SUMMARY: &str =
    "This session is being continued from a previous conversation that ran out of context.";

/// Whether `entry` is a compaction summary recorded before the transcript
/// reader left them out: the harness's note to itself, never shown as a
/// message.
fn recorded_compaction_summary(entry: &quark_systems::TranscriptEntry) -> bool {
    entry.role == quark_systems::TranscriptRole::User
        && entry.text.trim_start().starts_with(COMPACTION_SUMMARY)
}

/// Opens a decision for `hold` (answered at once when the hold already
/// carries an answer).
/// Why a decision about `task_id` closes when its task ended and nobody
/// answered it, in words; `None` while the task is still going.
fn ended_task_reason(tx: &Transaction, task_id: Option<&str>) -> Result<Option<String>> {
    let Some(id) = task_id else {
        return Ok(None);
    };
    let state: Option<String> = tx
        .query_row("SELECT state FROM tasks WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    Ok(state
        .map(|s| TaskState::parse(&s))
        .filter(|s| s.is_finished())
        .map(ended_reason))
}

/// How a finished task ended, as the decision log and a refused answer
/// say it.
pub(crate) fn ended_reason(state: TaskState) -> String {
    match state {
        TaskState::Cancelled => "the task was cancelled",
        TaskState::Failed => "the task failed",
        _ => "the task is done",
    }
    .to_string()
}

fn open_decision(
    tx: &Transaction,
    events: &mut Vec<Event>,
    project_id: &str,
    hold: &Hold,
) -> Result<()> {
    let task_id: Option<String> = match &hold.task_id {
        Some(engine_task) => tx
            .query_row(
                "SELECT id FROM tasks WHERE project_id = ?1 AND engine_id = ?2",
                params![project_id, engine_task],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let now = now_rfc3339();
    let answered = hold.answer.is_some();
    let for_coordinator = !answered && is_worker_question(hold);
    let mut decision = Decision {
        id: new_id("dec"),
        project_id: project_id.to_string(),
        task_id,
        question: hold.question.clone(),
        state: if answered {
            DecisionState::Answered
        } else if for_coordinator {
            DecisionState::WithCoordinator
        } else {
            DecisionState::Open
        },
        brief: api_task_ids(tx, project_id, hold.brief.clone().normalized())?,
        answer: hold.answer.clone(),
        answered_by: hold.answered_by.clone(),
        opened_at: now.clone(),
        answered_at: answered.then(|| now.clone()),
        ..Default::default()
    };
    insert_decision(tx, &hold.id, &mut decision)?;
    if for_coordinator {
        // The coordinator was woken by the worker's ask; nobody else hears
        // of it until the coordinator frames it.
        return Ok(());
    }
    append_event(
        tx,
        events,
        Some(project_id),
        EventType::DecisionOpened,
        serde_json::to_value(&decision)?,
    )?;
    if answered {
        append_event(
            tx,
            events,
            Some(project_id),
            EventType::DecisionAnswered,
            serde_json::to_value(&decision)?,
        )?;
    }
    Ok(())
}

/// Who `asked_by` names when the coordinator asked or framed a decision.
pub(crate) const COORDINATOR: &str = "coordinator";

/// Whether `hold` is a worker's own question (the engine's brief names the
/// task as its asker). Those go to the coordinator first: it answers them
/// itself or frames them for a person.
fn is_worker_question(hold: &Hold) -> bool {
    hold.task_id.is_some() && hold.brief.asked_by.is_some() && hold.brief.asked_by == hold.task_id
}

/// Gives `d` the Project's next number when it has none yet: a worker's
/// question gets one only when a person can see it, in the open or in the
/// log.
pub(crate) fn number_if_unset(tx: &Transaction, d: &mut Decision) -> Result<()> {
    if d.number == 0 {
        d.number = next_number(tx, &d.project_id)?;
        tx.execute(
            "UPDATE decisions SET number = ?2 WHERE id = ?1",
            params![d.id, d.number],
        )?;
    }
    Ok(())
}

fn next_number(tx: &Transaction, project_id: &str) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM decisions WHERE project_id = ?1",
        [project_id],
        |r| r.get(0),
    )?)
}

/// `brief` with each engine task id in `asked_by` and `blocks` replaced by
/// the API id of that task in the Project, so clients can link it.
fn api_task_ids(
    tx: &Transaction,
    project_id: &str,
    mut brief: DecisionBrief,
) -> Result<DecisionBrief> {
    let lookup = |engine_id: &str| -> Result<Option<String>> {
        Ok(tx
            .query_row(
                "SELECT id FROM tasks WHERE project_id = ?1 AND engine_id = ?2",
                params![project_id, engine_id],
                |r| r.get(0),
            )
            .optional()?)
    };
    if let Some(who) = &brief.asked_by {
        if let Some(id) = lookup(who)? {
            brief.asked_by = Some(id);
        }
    }
    for b in &mut brief.blocks {
        if let Some(id) = lookup(b)? {
            *b = id;
        }
    }
    Ok(brief)
}

/// Stores `decision`'s answer fields and emits `decision.answered`.
fn mark_answered(tx: &Transaction, events: &mut Vec<Event>, decision: &Decision) -> Result<()> {
    tx.execute(
        "UPDATE decisions SET state = ?2, answer = ?3, answered_by = ?4, answered_at = ?5,
             answered_via = ?6, answer_why = ?7
         WHERE id = ?1",
        params![
            decision.id,
            decision_state_str(decision.state),
            decision.answer,
            decision.answered_by,
            decision.answered_at,
            decision.answered_via,
            decision.answer_why
        ],
    )?;
    append_event(
        tx,
        events,
        Some(&decision.project_id),
        EventType::DecisionAnswered,
        serde_json::to_value(decision)?,
    )?;
    Ok(())
}

/// A copy of `value` with secrets redacted in all its text.
fn without_secrets<T: serde::Serialize + serde::de::DeserializeOwned>(value: &T) -> Result<T> {
    let mut json = serde_json::to_value(value)?;
    quark_redact::redact_json(&mut json);
    Ok(serde_json::from_value(json)?)
}

/// Inserts `d` under the Project's next number, which it sets on `d`; a
/// question still with the coordinator gets its number when it opens.
fn insert_decision(tx: &Transaction, engine_id: &str, d: &mut Decision) -> Result<()> {
    d.question = quark_redact::redact_prose(&d.question).into_owned();
    d.brief = without_secrets(&d.brief)?;
    d.number = match d.state {
        DecisionState::WithCoordinator => 0,
        _ => next_number(tx, &d.project_id)?,
    };
    tx.execute(
        &format!(
            "INSERT INTO decisions (engine_id, {DECISION_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)"
        ),
        params![
            engine_id,
            d.id,
            d.project_id,
            d.task_id,
            d.question,
            decision_state_str(d.state),
            d.answer,
            d.answered_by,
            d.opened_at,
            d.answered_at,
            d.number,
            serde_json::to_string(&d.brief)?,
            d.answered_via,
            d.answer_why,
            d.outcome,
            d.acted_at,
            d.rule_id,
            d.made_rule_id,
            d.bead_id
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineTask;

    fn engine_task(id: &str, state: TaskState) -> EngineTask {
        EngineTask {
            id: id.into(),
            title: format!("task {id}"),
            kind: Some(TaskKind::Ship),
            state,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            worktree: None,
            worktree_at: None,
            agent_session: None,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
            session_ended: false,
            terminal: None,
        }
    }

    #[test]
    fn first_terminal_output_is_snapshot_looks_up_only_that_terminal() {
        let store = Store::open_in_memory().unwrap();
        // More than 100,000 events of another subject come first, in one
        // statement: a scan of the log from the start would never reach
        // this terminal's first event.
        store
            .read(|c| {
                c.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100001) \
                     INSERT INTO events (project_id, type, ts, payload, subject, size) \
                     SELECT NULL, 'worker.output', '2026-01-01T00:00:00Z', \
                            '{\"terminal_id\":\"other\",\"kind\":\"output\"}', 'other', 1 FROM n",
                    [],
                )?;
                c.execute(
                    "INSERT INTO events (project_id, type, ts, payload, subject, size) VALUES \
                     (NULL, 'worker.output', '2026-01-01T00:00:00Z', \
                      '{\"terminal_id\":\"t1\",\"kind\":\"output\"}', 't1', 1)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO events (project_id, type, ts, payload, subject, size) VALUES \
                     (NULL, 'worker.output', '2026-01-01T00:00:00Z', \
                      '{\"terminal_id\":\"t2\",\"kind\":\"snapshot\"}', 't2', 1)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(!store.first_terminal_output_is_snapshot("t1").unwrap());
        assert!(store.first_terminal_output_is_snapshot("t2").unwrap());
        assert!(!store.first_terminal_output_is_snapshot("missing").unwrap());
        // The lookup must use the subject index, not scan the log.
        let plan: Vec<String> = store
            .read(|c| {
                let mut stmt = c.prepare(&format!(
                    "EXPLAIN QUERY PLAN {FIRST_TERMINAL_OUTPUT_IS_SNAPSHOT_SQL}"
                ))?;
                let rows = stmt.query_map(params!["t1"], |r| r.get::<_, String>(3))?;
                rows.collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
                    .map_err(StoreError::from)
            })
            .unwrap();
        assert!(
            plan.iter().any(|d| d.contains("events_subject")),
            "query plan does not use events_subject: {plan:?}"
        );
    }

    #[test]
    fn a_snapshot_carries_how_the_worker_was_started() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let mut et = engine_task("a", TaskState::Running);
        et.process_only = quark_systems::ProcessOnly::fallback("no bubblewrap".into());
        store
            .apply_snapshot(&p.id, &FleetSnapshot { tasks: vec![et] })
            .unwrap();
        let t = store.list_tasks(&p.id).unwrap().remove(0);
        assert_eq!(
            t.process_only.state,
            quark_systems::ProcessOnlyState::Fallback
        );
        assert_eq!(t.process_only.reason.as_deref(), Some("no bubblewrap"));
        // A later snapshot with the setting off replaces it.
        let mut et = engine_task("a", TaskState::Running);
        et.process_only = quark_systems::ProcessOnly::off();
        store
            .apply_snapshot(&p.id, &FleetSnapshot { tasks: vec![et] })
            .unwrap();
        assert_eq!(
            store.list_tasks(&p.id).unwrap()[0].process_only.state,
            quark_systems::ProcessOnlyState::Off
        );
    }

    #[test]
    fn a_snapshot_carries_no_sign_of_life_since_and_drops_it() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let mut et = engine_task("a", TaskState::Running);
        et.no_sign_of_life_since =
            Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_768_800_000));
        store
            .apply_snapshot(&p.id, &FleetSnapshot { tasks: vec![et] })
            .unwrap();
        assert_eq!(
            store.list_tasks(&p.id).unwrap()[0]
                .no_sign_of_life_since
                .as_deref(),
            Some("2026-01-19T05:20:00Z")
        );
        let updated_before = store.list_tasks(&p.id).unwrap()[0].updated_at.clone();
        let events_before = store.events_after(0, 100).unwrap().len();
        // Absent from the next snapshot: the field goes away, with
        // the ordinary task event carrying the new task, and
        // `updated_at` unmoved.
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::Running)],
                },
            )
            .unwrap();
        let after = store.list_tasks(&p.id).unwrap()[0].clone();
        assert_eq!(after.no_sign_of_life_since, None);
        assert_eq!(after.updated_at, updated_before);
        let events = store.events_after(0, 100).unwrap();
        assert_eq!(events.len(), events_before + 1);
        let last = &events[events.len() - 1];
        assert_eq!(last.event_type, EventType::TaskStateChanged);
        assert_eq!(
            last.payload["task"]["no_sign_of_life_since"],
            serde_json::Value::Null
        );
        assert_eq!(
            last.payload["task"]["updated_at"].as_str(),
            Some(updated_before.as_str())
        );
    }

    fn entry(kind: &str, note: &str) -> StatusEntry {
        StatusEntry {
            kind: kind.into(),
            decision_key: Some("default".into()),
            note: note.into(),
            raw: format!("{kind}: {note}"),
        }
    }

    #[test]
    fn a_task_on_a_worker_host_says_which() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::Running)],
                },
            )
            .unwrap();
        assert_eq!(store.list_tasks(&p.id).unwrap()[0].host, None);
        store
            .set_task_agent(&p.id, "a", None, Some("quark/a"), Some("nyc-1"))
            .unwrap();
        let t = &store.list_tasks(&p.id).unwrap()[0];
        assert_eq!(t.host.as_deref(), Some("nyc-1"));
        assert_eq!(serde_json::to_value(t).unwrap()["host"], "nyc-1");
    }

    #[test]
    fn a_failed_task_keeps_no_launch_warning() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let warned = |state: TaskState| FleetSnapshot {
            tasks: vec![EngineTask {
                warnings: vec![quark_systems::TaskWarning {
                    reason: "Trying again: could not prepare the worker's harness (try 5 of 5)"
                        .into(),
                    kind: quark_systems::WarningKind::Retry,
                }],
                ..engine_task("a", state)
            }],
        };
        store
            .apply_snapshot(&p.id, &warned(TaskState::Running))
            .unwrap();
        let t = &store.list_tasks(&p.id).unwrap()[0];
        assert_eq!(t.warnings[0].kind, quark_systems::WarningKind::Retry);
        // The engine reports no warning for a finished task; the stored
        // one goes with it.
        store
            .apply_snapshot(&p.id, &warned(TaskState::Failed))
            .unwrap();
        let t = &store.list_tasks(&p.id).unwrap()[0];
        assert_eq!(t.state, TaskState::Failed);
        assert!(t.warnings.is_empty());
        // The engine still reports the warning, but the stored row has
        // none: applying the same snapshot again changes nothing and
        // announces nothing.
        let before = store.events_after(0, 100).unwrap().len();
        store
            .apply_snapshot(&p.id, &warned(TaskState::Failed))
            .unwrap();
        assert_eq!(store.events_after(0, 100).unwrap().len(), before);
        let t = &store.list_tasks(&p.id).unwrap()[0];
        assert!(t.warnings.is_empty());
    }

    #[test]
    fn a_relaunch_forgets_the_replaced_workers_model() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let snap = |harness: &str| FleetSnapshot {
            tasks: vec![EngineTask {
                harness: Some(harness.into()),
                ..engine_task("a", TaskState::Running)
            }],
        };
        let model = |store: &Store| store.list_tasks(&p.id).unwrap()[0].model.clone();
        store.apply_snapshot(&p.id, &snap("kiro")).unwrap();
        store
            .set_task_agent(&p.id, "a", Some("claude-opus-5.5"), None, None)
            .unwrap();
        store
            .set_task_model_seen(&p.id, "a", "claude-opus-5.5")
            .unwrap();
        assert_eq!(model(&store).as_deref(), Some("claude-opus-5.5"));
        // Same harness, another model: the log's model was the old worker's.
        store
            .set_task_model_seen(&p.id, "a", "claude-opus-5.5-x")
            .unwrap();
        store
            .set_task_agent(&p.id, "a", Some("claude-sonnet-5.5"), None, None)
            .unwrap();
        assert_eq!(model(&store).as_deref(), Some("claude-sonnet-5.5"));
        // Another harness on its own default: no model until its log says.
        store
            .set_task_model_seen(&p.id, "a", "claude-sonnet-5.5")
            .unwrap();
        store.apply_snapshot(&p.id, &snap("antigravity")).unwrap();
        assert_eq!(model(&store), None);
        store.set_task_agent(&p.id, "a", None, None, None).unwrap();
        assert_eq!(model(&store), None);
        store
            .set_task_model_seen(&p.id, "a", "gemini-4-neon-high")
            .unwrap();
        assert_eq!(model(&store).as_deref(), Some("gemini-4-neon-high"));
    }

    #[test]
    fn status_entries_project_once_and_resume() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let mut et = engine_task("a", TaskState::Running);
        et.worktree = Some("/wt/a".into());
        store
            .apply_snapshot(&p.id, &FleetSnapshot { tasks: vec![et] })
            .unwrap();
        let targets = store.tail_targets(&p.id).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].offset, 0);
        let task_id = targets[0].task_id.clone();
        assert_eq!(
            store.task_worktree(&task_id).unwrap().as_deref(),
            Some("/wt/a")
        );

        let entries = [entry("working", "a"), entry("done", "b")];
        store.apply_status(&task_id, 0, &entries, 20).unwrap();
        // A second refresh that read from the old offset is dropped.
        store.apply_status(&task_id, 0, &entries, 20).unwrap();
        assert_eq!(store.tail_targets(&p.id).unwrap()[0].offset, 20);

        let log = store.list_task_events(&task_id, 0, 100).unwrap();
        assert_eq!(
            log.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["working", "done"]
        );
        let page = store.list_task_events(&task_id, log[0].id, 100).unwrap();
        assert_eq!(page.len(), 1);

        let streamed: Vec<_> = store
            .events_after(0, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::TaskEvent)
            .collect();
        assert_eq!(streamed.len(), 2);
        assert_eq!(streamed[1].payload["note"], "b");
        assert_eq!(streamed[1].payload["task_id"], task_id.as_str());
        assert!(matches!(
            store.list_task_events("tsk_missing", 0, 10),
            Err(StoreError::NotFound)
        ));
    }

    fn project(store: &Store) -> Project {
        store
            .create_project(CreateProject {
                name: "demo".into(),
                goal: None,
                workspace_path: Some("/tmp/ws".into()),
                ..Default::default()
            })
            .unwrap()
    }

    /// Inserts one stored event row directly, bypassing the typed writers,
    /// so a test can store a type this build does not know. Returns its seq.
    fn insert_stored_event(store: &Store, ty: &str) -> i64 {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO events (project_id, type, ts, payload) VALUES (NULL, ?1, '2026-01-01T00:00:00Z', '{}')",
            rusqlite::params![ty],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    #[test]
    fn events_after_skips_unknown_types_at_start_between_and_end() {
        let store = Store::open_in_memory().unwrap();
        let unknown1 = insert_stored_event(&store, "agent.generation_recorded");
        let known1 = insert_stored_event(&store, "notice.posted");
        let unknown2 = insert_stored_event(&store, "future.type");
        let known2 = insert_stored_event(&store, "notice.posted");
        let unknown3 = insert_stored_event(&store, "agent.generation_recorded");
        let known3 = insert_stored_event(&store, "notice.posted");

        let events = store.events_after(0, 100).unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [known1, known2, known3],
            "unknown rows {unknown1}, {unknown2}, {unknown3} must be skipped, not fail the read"
        );
        assert!(events
            .iter()
            .all(|e| e.event_type == EventType::NoticePosted));
        // Skipping is by position, not by type: reading after a known
        // event still reaches the later known ones.
        assert_eq!(
            store
                .events_after(known1, 100)
                .unwrap()
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            [known2, known3]
        );
    }

    #[test]
    fn events_after_reads_past_a_full_page_of_unknown_types() {
        let store = Store::open_in_memory().unwrap();
        for _ in 0..3 {
            insert_stored_event(&store, "agent.generation_recorded");
        }
        let known: Vec<i64> = (0..3)
            .map(|_| insert_stored_event(&store, "notice.posted"))
            .collect();

        // A page of only unknown rows must not come back short while
        // known events wait behind it.
        let events = store.events_after(0, 3).unwrap();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), known);
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn events_after_reads_past_many_unknown_rows_between_known_ones() {
        let store = Store::open_in_memory().unwrap();
        let known1 = insert_stored_event(&store, "notice.posted");
        let known2 = insert_stored_event(&store, "notice.posted");
        for _ in 0..10 {
            insert_stored_event(&store, "agent.generation_recorded");
        }
        let known3 = insert_stored_event(&store, "notice.posted");

        assert_eq!(
            store
                .events_after(0, 3)
                .unwrap()
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            [known1, known2, known3]
        );
    }

    #[test]
    fn events_after_keeps_the_limit_when_skipping() {
        let store = Store::open_in_memory().unwrap();
        let known1 = insert_stored_event(&store, "notice.posted");
        insert_stored_event(&store, "future.type");
        let known2 = insert_stored_event(&store, "notice.posted");
        insert_stored_event(&store, "future.type");
        let _known3 = insert_stored_event(&store, "notice.posted");

        assert_eq!(
            store
                .events_after(0, 2)
                .unwrap()
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            [known1, known2]
        );
        assert_eq!(
            store
                .events_after(0, 1)
                .unwrap()
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            [known1]
        );
    }

    #[test]
    fn snapshot_diff_emits_created_then_state_changed() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let mut snap = FleetSnapshot {
            tasks: vec![engine_task("a", TaskState::Running)],
        };
        store.apply_snapshot(&p.id, &snap).unwrap();
        // Re-applying an unchanged snapshot is a no-op.
        store.apply_snapshot(&p.id, &snap).unwrap();
        snap.tasks[0].state = TaskState::InReview;
        store.apply_snapshot(&p.id, &snap).unwrap();

        let events = store.events_after(0, 100).unwrap();
        let types: Vec<_> = events.iter().map(|e| e.event_type).collect();
        assert_eq!(
            types,
            [
                EventType::ProjectUpdated,
                EventType::TaskCreated,
                EventType::TaskStateChanged
            ]
        );
        assert_eq!(events[2].payload["previous_state"], "running");
        assert_eq!(events[2].payload["task"]["state"], "in_review");
        let seqs: Vec<_> = events.iter().map(|e| e.seq).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));

        let tasks = store.list_tasks(&p.id).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].state, TaskState::InReview);
        assert_eq!(store.get_task(&tasks[0].id).unwrap(), tasks[0]);
    }

    fn worker_hold(task: &str, key: &str, question: &str) -> Hold {
        Hold {
            id: format!("{task}:{key}"),
            task_id: Some(task.into()),
            question: question.into(),
            answer: None,
            answered_by: None,
            brief: crate::engine::worker_brief(task),
        }
    }

    fn framed_brief() -> DecisionBrief {
        DecisionBrief {
            context: Some("The VM costs money while idle.".into()),
            options: vec![
                quark_systems::DecisionOption {
                    label: "Suspend it".into(),
                    consequence: Some("stops the bill".into()),
                },
                quark_systems::DecisionOption {
                    label: "Keep it".into(),
                    consequence: None,
                },
            ],
            recommended: Some("Suspend it".into()),
            recommended_why: Some("nothing runs on it".into()),
            asked_by: Some("coordinator".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_workers_question_waits_on_the_coordinator_unseen() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::NeedsDecision)],
                },
            )
            .unwrap();
        let before = decision_events(&store).len();
        let hold = worker_hold("a", "suspend", "suspend? vm idle 3h");
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        assert!(store.list_decisions(None).unwrap().is_empty());
        assert!(store
            .list_decisions(Some(DecisionState::Open))
            .unwrap()
            .is_empty());
        assert_eq!(decision_events(&store).len(), before, "nobody is told");
        let pending = store.pending_for_coordinator(&p.id).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "a:suspend");
        assert_eq!(pending[0].1.state, DecisionState::WithCoordinator);
        assert_eq!(pending[0].1.number, 0);
        // Reading the holds again changes nothing.
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        assert_eq!(store.pending_for_coordinator(&p.id).unwrap().len(), 1);

        // The coordinator frames it: the same decision opens, numbered,
        // with the coordinator's words.
        let d = store
            .ask_from_coordinator(
                &p.id,
                "vm",
                "Suspend the idle build VM?",
                framed_brief(),
                Some("a:suspend"),
            )
            .unwrap();
        assert_eq!(d.id, pending[0].1.id);
        assert_eq!(d.state, DecisionState::Open);
        assert_eq!(d.number, 1);
        assert_eq!(d.question, "Suspend the idle build VM?");
        assert_eq!(d.brief.options.len(), 2);
        assert_eq!(d.brief.asked_by.as_deref(), Some("coordinator"));
        assert!(d.brief.blocks.contains(&d.task_id.clone().unwrap()));
        assert_eq!(store.list_decisions(None).unwrap(), vec![d.clone()]);
        // The engine's bare brief does not undo the framing.
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        assert_eq!(store.get_decision(&d.id).unwrap(), d);
        // Framing again rewrites it in place.
        let again = store
            .ask_from_coordinator(
                &p.id,
                "vm",
                "Suspend the build VM now?",
                framed_brief(),
                Some("a:suspend"),
            )
            .unwrap();
        assert_eq!((again.id.as_str(), again.number), (d.id.as_str(), 1));
        assert_eq!(again.question, "Suspend the build VM now?");

        // A question that blocks no task is asked as before.
        let other = store
            .ask_from_coordinator(&p.id, "other", "Ship?", DecisionBrief::default(), None)
            .unwrap();
        assert!(other.task_id.is_none());
        assert_eq!(other.number, 2);
        // Framing a question nobody asks is refused.
        assert!(matches!(
            store.ask_from_coordinator(&p.id, "x", "q", framed_brief(), Some("a:nope")),
            Err(StoreError::NotFound)
        ));
    }

    #[test]
    fn a_question_that_blocks_a_task_frames_its_pending_one() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::NeedsDecision)],
                },
            )
            .unwrap();
        store
            .apply_holds(
                &p.id,
                &[worker_hold("a", "suspend", "suspend?")],
                &now_rfc3339(),
            )
            .unwrap();
        let brief = DecisionBrief {
            blocks: vec!["a".into()],
            ..framed_brief()
        };
        let d = store
            .ask_from_coordinator(&p.id, "suspend", "Suspend the VM?", brief, None)
            .unwrap();
        assert_eq!(d.state, DecisionState::Open);
        assert_eq!(d.question, "Suspend the VM?");
        assert_eq!(store.list_decisions(None).unwrap().len(), 1, "no copy");
    }

    #[test]
    fn the_coordinators_answer_closes_the_question_in_the_log() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::NeedsDecision)],
                },
            )
            .unwrap();
        store
            .apply_holds(
                &p.id,
                &[
                    worker_hold("a", "fold", "which fold?"),
                    worker_hold("a", "gone", "x?"),
                ],
                &now_rfc3339(),
            )
            .unwrap();
        let d = store
            .coordinator_answered(&p.id, "a:fold", "same_person", "coordinator")
            .unwrap()
            .unwrap();
        assert_eq!(d.state, DecisionState::Answered);
        assert_eq!(d.number, 1);
        assert_eq!(d.answer.as_deref(), Some("same_person"));
        assert_eq!(d.answered_via.as_deref(), Some("coordinator"));
        assert!(store
            .coordinator_answered(&p.id, "a:fold", "again", "coordinator")
            .unwrap()
            .is_none());
        // A question that went away with the coordinator closes too.
        store.apply_holds(&p.id, &[], &now_rfc3339()).unwrap();
        assert!(store.pending_for_coordinator(&p.id).unwrap().is_empty());
        let log = store.list_decisions(None).unwrap();
        assert_eq!(log.iter().map(|d| d.number).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn the_coordinator_withdraws_only_its_own_open_decisions() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::NeedsDecision)],
                },
            )
            .unwrap();
        store
            .apply_holds(&p.id, &[worker_hold("a", "k", "q?")], &now_rfc3339())
            .unwrap();
        store
            .ask_from_coordinator(&p.id, "k", "Q?", framed_brief(), Some("a:k"))
            .unwrap();
        let mine = store
            .ask_from_coordinator(&p.id, "ship", "Ship?", framed_brief(), None)
            .unwrap();
        assert!(matches!(
            store.withdraw_decision(&p.id, 1, "covered"),
            Err(StoreError::Conflict(_))
        ));
        let w = store
            .withdraw_decision(&p.id, mine.number, "covered by D-1")
            .unwrap();
        assert_eq!(w.state, DecisionState::Answered);
        assert_eq!(w.answer_why.as_deref(), Some("Withdrawn: covered by D-1"));
        assert!(matches!(
            store.withdraw_decision(&p.id, mine.number, "again"),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.withdraw_decision(&p.id, 9, "x"),
            Err(StoreError::NotFound)
        ));
    }

    #[test]
    fn holds_open_then_answer() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::NeedsDecision)],
                },
            )
            .unwrap();
        let mut hold = Hold {
            id: "h1".into(),
            task_id: Some("a".into()),
            question: "merge?".into(),
            answer: None,
            answered_by: None,
            brief: crate::engine::worker_brief("a"),
        };
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        // A worker's question waits on the coordinator first.
        let open = store
            .list_decisions(Some(DecisionState::WithCoordinator))
            .unwrap();
        assert_eq!(open.len(), 1);
        assert!(open[0].task_id.is_some());
        // The brief names the task by its API id.
        assert_eq!(open[0].brief.asked_by, open[0].task_id);
        assert_eq!(open[0].brief.blocks, vec![open[0].task_id.clone().unwrap()]);

        hold.answer = Some("yes".into());
        hold.answered_by = Some("user_1".into());
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        store
            .apply_holds(&p.id, std::slice::from_ref(&hold), &now_rfc3339())
            .unwrap();
        assert!(store
            .list_decisions(Some(DecisionState::WithCoordinator))
            .unwrap()
            .is_empty());
        let all = store.list_decisions(None).unwrap();
        assert_eq!(all[0].answered_by.as_deref(), Some("user_1"));
        assert_eq!(all[0].number, 1);

        let answered = store
            .events_after(0, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::DecisionAnswered)
            .count();
        assert_eq!(answered, 1);
    }

    fn decision_events(store: &Store) -> Vec<Event> {
        store
            .events_after(0, 1000)
            .unwrap()
            .into_iter()
            .filter(|e| {
                matches!(
                    e.event_type,
                    EventType::DecisionOpened | EventType::DecisionAnswered
                )
            })
            .collect()
    }

    fn open_hold(id: &str) -> Hold {
        Hold {
            id: id.into(),
            task_id: None,
            question: "which way?".into(),
            answer: None,
            answered_by: None,
            brief: Default::default(),
        }
    }

    #[test]
    fn answer_records_who_answered() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_holds(&p.id, &[open_hold("t1:api")], &now_rfc3339())
            .unwrap();
        let open = store.list_decisions(Some(DecisionState::Open)).unwrap();
        let target = store.decision_target(&open[0].id).unwrap();
        assert_eq!(target.engine_id, "t1:api");
        assert!(target.open);

        let d = store.answer_decision(&open[0].id, "REST", "matt").unwrap();
        assert_eq!(d.state, DecisionState::Answered);
        assert_eq!(d.answered_by.as_deref(), Some("matt"));
        assert!(d.answered_at.is_some());
        assert_eq!(store.get_decision(&d.id).unwrap(), d);
        assert!(!store.decision_target(&d.id).unwrap().open);
        assert!(matches!(
            store.answer_decision(&d.id, "RPC", "ana"),
            Err(StoreError::Conflict(_))
        ));
        let events = decision_events(&store);
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].event_type, EventType::DecisionAnswered);
        assert_eq!(events[1].payload["answered_by"], "matt");

        // The engine no longer lists it; a later refresh changes nothing.
        store.apply_holds(&p.id, &[], &now_rfc3339()).unwrap();
        assert_eq!(decision_events(&store).len(), 2);
        assert_eq!(
            store.get_decision(&d.id).unwrap().answer.as_deref(),
            Some("REST")
        );
    }

    #[test]
    fn hold_gone_without_an_answer_was_answered_elsewhere() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_holds(&p.id, &[open_hold("h1")], &now_rfc3339())
            .unwrap();
        let id = store.list_decisions(None).unwrap()[0].id.clone();

        // A refresh that read the engine before the decision opened does not
        // close it.
        store
            .apply_holds(&p.id, &[], "2000-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(store.get_decision(&id).unwrap().state, DecisionState::Open);

        store.apply_holds(&p.id, &[], &now_rfc3339()).unwrap();
        let d = store.get_decision(&id).unwrap();
        assert_eq!(d.state, DecisionState::Answered);
        assert_eq!(d.answer, None);
        assert_eq!(d.answered_by, None);

        // The answer that raced the refresh still lands on the decision.
        let d = store.answer_decision(&id, "yes", "matt").unwrap();
        assert_eq!(d.answered_by.as_deref(), Some("matt"));
        assert_eq!(decision_events(&store).len(), 3);
    }

    #[test]
    fn question_asked_again_opens_a_new_decision() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_holds(&p.id, &[open_hold("h1")], &now_rfc3339())
            .unwrap();
        let first = store.list_decisions(None).unwrap()[0].id.clone();
        store.answer_decision(&first, "later", "matt").unwrap();

        // A refresh that read the engine before the answer landed still sees
        // the hold; it must not reopen anything.
        store
            .apply_holds(&p.id, &[open_hold("h1")], "2000-01-01T00:00:00Z")
            .unwrap();
        assert_eq!(store.list_decisions(None).unwrap().len(), 1);

        store
            .apply_holds(&p.id, &[open_hold("h1")], &now_rfc3339())
            .unwrap();
        let all = store.list_decisions(None).unwrap();
        assert_eq!(all.len(), 2);
        let open = store.list_decisions(Some(DecisionState::Open)).unwrap();
        assert_eq!(open.len(), 1);
        assert_ne!(open[0].id, first);
        assert_eq!(store.decision_target(&open[0].id).unwrap().engine_id, "h1");
        assert_eq!(
            store.get_decision(&first).unwrap().answer.as_deref(),
            Some("later")
        );
    }

    #[test]
    fn reopen_keeps_data_and_seq() {
        let dir = std::env::temp_dir().join(format!("quarkd-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quark.db");
        let id = {
            let store = Store::open(&path).unwrap();
            project(&store).id
        };
        let store = Store::open(&path).unwrap();
        assert_eq!(store.get_project(&id).unwrap().name, "demo");
        assert_eq!(store.last_seq().unwrap(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_v11_database_migrates_to_dispatch_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        {
            // A database as main's last schema left it, with a task that has
            // an account (v11).
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            for m in &migrations::MIGRATIONS[..11] {
                tx.execute_batch(m.sql).unwrap();
            }
            tx.execute(
                "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('prj_1', 'demo', 't', 't')",
                [],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO tasks (id, project_id, engine_id, title, state, harness, created_at,
                     updated_at, account_id)
                 VALUES ('tsk_1', 'prj_1', 'fix', 'Fix', 'running', 'claude', 't', 't', 'acc_2')",
                [],
            )
            .unwrap();
            tx.pragma_update(None, "user_version", 11).unwrap();
            tx.commit().unwrap();
        }

        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(version, migrations::SCHEMA_VERSION);
        assert_eq!(
            store.get_task("tsk_1").unwrap().account_id.as_deref(),
            Some("acc_2")
        );
        assert!(store.list_dispatch("tsk_1").unwrap().is_empty());

        // The new table works, and a record takes the task's account.
        let spawn = crate::engine::EngineSpawn {
            generation: "s1.1.1".into(),
            harness: "claude".into(),
            model: None,
            effort: None,
            spawned_at: None,
            project: None,
        };
        let record = crate::dispatch::build(
            "tsk_1",
            "prj_1",
            &spawn,
            quark_systems::DispatchTrigger::Spawn,
            crate::dispatch::Resolved::NotRun("test".into()),
        );
        let stored = store.record_dispatch(&record, "s1.1.1").unwrap().unwrap();
        assert_eq!(stored.chosen.account.as_deref(), Some("acc_2"));
        assert!(store.record_dispatch(&record, "s1.1.1").unwrap().is_none());
        assert_eq!(store.list_dispatch("tsk_1").unwrap(), vec![stored]);
    }

    #[test]
    fn transcripts_are_kept_without_secrets() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let source = TranscriptSource::Coordinator {
            project_id: p.id.clone(),
        };
        let entry: TranscriptEntry = serde_json::from_value(serde_json::json!({
            "role": "assistant",
            "text": "the token: String is ghp_abcdefghijklmnopqrstuvwxyz0123",
            "is_error": false,
            "truncated": false,
            "ts": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        store
            .apply_transcript(&p.id, &source, "/log", 1, &[entry])
            .unwrap();
        let kept: String = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT json_extract(payload, '$.entry.text') FROM events WHERE type = ?1",
                    [EventType::CoordinatorMessage.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(kept, "the token: String is [redacted]");
    }

    #[test]
    fn side_chats_questions_and_sent_messages_are_kept_without_secrets() {
        const KEY: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123";
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let ask = format!("Use {KEY}?");
        let brief = DecisionBrief::default();
        let d = store
            .ask_from_coordinator(&p.id, "k", &ask, brief.clone(), None)
            .unwrap();
        assert_eq!(d.question, "Use [redacted]?");
        // Asked again, it is the same question and not a new one.
        let again = store
            .ask_from_coordinator(&p.id, "k", &ask, brief, None)
            .unwrap();
        assert_eq!(again.id, d.id);

        let m = store
            .new_outbox_message(&p.id, &ask, quark_systems::OutboxState::Sending)
            .unwrap();
        // Not delivered yet, so it is still whole, also for an app that
        // reconnects: it may edit the text and send it back.
        let replayed = |store: &Store| {
            let events = store.events_after(0, 1000).unwrap();
            let e = events
                .iter()
                .rfind(|e| e.event_type == EventType::CoordinatorOutbox)
                .unwrap();
            e.payload["text"].as_str().unwrap().to_string()
        };
        assert_eq!(store.outbox_message(&m.id).unwrap().text, ask);
        assert_eq!(replayed(&store), ask);
        let entry: TranscriptEntry = serde_json::from_value(serde_json::json!({
            "role": "user", "text": ask, "is_error": false, "truncated": false, "ts": null
        }))
        .unwrap();
        let source = TranscriptSource::Coordinator {
            project_id: p.id.clone(),
        };
        store
            .apply_transcript(&p.id, &source, "/log", 1, &[entry])
            .unwrap();
        assert_eq!(store.outbox_message(&m.id).unwrap().text, "Use [redacted]?");
        assert_eq!(replayed(&store), "Use [redacted]?");
        let leaked: i64 = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM events WHERE instr(payload, ?1)",
                    [KEY],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(leaked, 0);
    }

    #[test]
    fn recorded_compaction_summaries_are_left_out_of_transcripts() {
        let entry = |role: &str, text: &str| -> quark_systems::TranscriptEntry {
            serde_json::from_value(serde_json::json!({
                "role": role, "text": text, "tool_name": null, "tool_call_id": null,
                "is_error": false, "truncated": false, "ts": null
            }))
            .unwrap()
        };
        let summary = format!("{COMPACTION_SUMMARY} The summary below covers the earlier portion.");
        assert!(recorded_compaction_summary(&entry("user", &summary)));
        assert!(!recorded_compaction_summary(&entry("assistant", &summary)));
        assert!(!recorded_compaction_summary(&entry(
            "user",
            "Merge #12 when green"
        )));
    }

    #[test]
    fn prune_adapter_calls_keeps_recent_and_failures() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .record_adapter_call(Some(&p.id), "status", true, 1, None)
            .unwrap();
        store
            .record_adapter_call(Some(&p.id), "status", false, 1, Some("boom"))
            .unwrap();
        store
            .read(|c| {
                c.execute("UPDATE adapter_calls SET ts = '2026-01-01T00:00:00Z'", [])?;
                Ok(())
            })
            .unwrap();
        store
            .record_adapter_call(Some(&p.id), "status", true, 1, None)
            .unwrap();

        // Old successes go, an old failure inside its window stays.
        let n = store
            .prune_adapter_calls("2026-02-01T00:00:00Z", "2025-12-01T00:00:00Z", 10)
            .unwrap();
        assert_eq!(n, 1);
        let left = store.recent_adapter_calls(&p.id, "status", 10).unwrap();
        assert_eq!(left, [(true, None), (false, Some("boom".into()))]);

        // Batches stop at the limit.
        let n = store
            .prune_adapter_calls("2099-01-01T00:00:00Z", "2099-01-01T00:00:00Z", 1)
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn finished_terminal_trims_to_a_snapshot() {
        use base64::Engine as _;
        use quark_systems::{TerminalChunkKind, TerminalRole};

        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::Done)],
                },
            )
            .unwrap();
        let task_id: String = store
            .read(|c| Ok(c.query_row("SELECT id FROM tasks", [], |r| r.get(0))?))
            .unwrap();
        let chunk = |kind, len: usize| TerminalOutput {
            project_id: Some(p.id.clone()),
            output: quark_systems::TerminalOutput {
                terminal_id: task_id.clone(),
                role: TerminalRole::Worker,
                task_id: Some(task_id.clone()),
                kind,
                data_b64: base64::engine::general_purpose::STANDARD.encode(vec![b'x'; len]),
                cols: None,
                rows: None,
            },
        };
        // snapshot, 100, snapshot, 100, snapshot, 100 bytes of output.
        let mut rows = Vec::new();
        for _ in 0..3 {
            rows.push(chunk(TerminalChunkKind::Snapshot, 10));
            rows.push(chunk(TerminalChunkKind::Output, 100));
        }
        let events = store.append_terminal_output(&rows).unwrap();
        let count = || -> i64 {
            store
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM events WHERE type = 'worker.output'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap()
        };

        // Changed after the cutoff: not listed.
        assert!(store
            .finished_terminals_over("2000-01-01T00:00:00Z", 150)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .finished_terminals_over("2099-01-01T00:00:00Z", 150)
                .unwrap(),
            [task_id.as_str()]
        );
        // Keeping 150 bytes starts at the second snapshot.
        assert_eq!(store.trim_finished_terminal(&task_id, 150).unwrap(), 2);
        assert_eq!(count(), 4);
        let first: i64 = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT MIN(seq) FROM events WHERE type = 'worker.output'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(first, events[2].seq);
        // Asking to keep more than is there removes nothing.
        assert_eq!(store.trim_finished_terminal(&task_id, 10_000).unwrap(), 0);
        assert_eq!(count(), 4);
    }

    #[test]
    fn retention_drops_old_output_orphans_and_notices() {
        use base64::Engine as _;
        use quark_systems::{TerminalChunkKind, TerminalRole};

        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .apply_snapshot(
                &p.id,
                &FleetSnapshot {
                    tasks: vec![engine_task("a", TaskState::Done)],
                },
            )
            .unwrap();
        let task_id: String = store
            .read(|c| Ok(c.query_row("SELECT id FROM tasks", [], |r| r.get(0))?))
            .unwrap();
        let chunk = |terminal: &str, role| TerminalOutput {
            project_id: Some(p.id.clone()),
            output: quark_systems::TerminalOutput {
                terminal_id: terminal.to_string(),
                role,
                task_id: None,
                kind: TerminalChunkKind::Output,
                data_b64: base64::engine::general_purpose::STANDARD.encode(b"xx"),
                cols: None,
                rows: None,
            },
        };
        store
            .append_terminal_output(&[
                chunk(&task_id, TerminalRole::Worker),
                chunk("tsk_gone", TerminalRole::Worker),
                chunk("coordinator-x", TerminalRole::Coordinator),
            ])
            .unwrap();
        let count = |sql: &str| -> i64 {
            store
                .read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
                .unwrap()
        };

        // Nothing is old yet.
        let past = "2000-01-01T00:00:00Z";
        let future = "2099-01-01T00:00:00Z";
        assert!(store.finished_terminals_before(past).unwrap().is_empty());
        assert!(store.orphan_worker_terminals(past).unwrap().is_empty());
        assert_eq!(store.prune_notices(past, 100).unwrap(), 0);

        // A finished task's output, and a worker terminal with no task; a
        // coordinator's terminal is never an orphan.
        assert_eq!(
            store.finished_terminals_before(future).unwrap(),
            [task_id.as_str()]
        );
        assert_eq!(store.orphan_worker_terminals(future).unwrap(), ["tsk_gone"]);
        assert_eq!(store.drop_terminal_output(&task_id).unwrap(), 1);
        assert_eq!(store.drop_terminal_output("tsk_gone").unwrap(), 1);
        assert!(store.finished_terminals_before(future).unwrap().is_empty());

        // Notices go; the coordinator's output and the task row stay.
        let notices = count("SELECT COUNT(*) FROM events WHERE type != 'worker.output'");
        assert!(notices > 0);
        assert_eq!(store.prune_notices(future, 1).unwrap(), 1);
        store.prune_notices(future, 1000).unwrap();
        assert_eq!(
            count("SELECT COUNT(*) FROM events WHERE type != 'worker.output'"),
            0
        );
        assert_eq!(count("SELECT COUNT(*) FROM events"), 1);
        assert_eq!(store.list_tasks(&p.id).unwrap().len(), 1);
        let sizes = store.event_sizes().unwrap();
        assert_eq!(sizes[0].0, "worker.output");
    }

    #[test]
    fn vacuum_runs_only_when_mostly_free() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("quark.db")).unwrap();
        let p = project(&store);
        assert_eq!(store.vacuum_if_mostly_free(0).unwrap(), 0);
        let detail = "x".repeat(4096);
        for _ in 0..200 {
            store
                .record_adapter_call(Some(&p.id), "status", false, 1, Some(&detail))
                .unwrap();
        }
        // Too little free for the floor.
        store
            .prune_adapter_calls("2099-01-01T00:00:00Z", "2099-01-01T00:00:00Z", 1000)
            .unwrap();
        assert_eq!(store.vacuum_if_mostly_free(u64::MAX).unwrap(), 0);
        assert!(store.vacuum_if_mostly_free(0).unwrap() > 0);
        assert_eq!(store.vacuum_if_mostly_free(0).unwrap(), 0);
    }
}
