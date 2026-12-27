//! The library index: `artifacts`, `artifact_versions` and
//! `artifact_refusals`.
//!
//! The Project repo's `library/` is the source of truth
//! (`crate::artifacts`); these rows let the API list and search without
//! reading git, and carry what only quarkd knows (pinned, archived).
//! Recording a version emits `artifact.published` for a new artifact and
//! `artifact.updated` otherwise, in the same transaction.

use quark_systems::{
    Artifact, ArtifactChanged, ArtifactVersion, EventType, LibraryKind, TaskEvent, TaskState,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use super::{append_event, Event, Result, Store, StoreError};
use crate::now_rfc3339;

/// Which artifacts a list holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtifactFilter {
    pub kind: Option<LibraryKind>,
    /// `coordinator`, `user`, `task:<id>`, or `worker` for any task.
    pub by: Option<String>,
    pub task_id: Option<String>,
    /// Words in the title, slug or summary.
    pub q: Option<String>,
    /// Archived ones instead of the others.
    pub archived: bool,
}

/// A status line asking for an artifact that has not been published or
/// refused yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingArtifact {
    pub task_event_id: i64,
    pub task_id: String,
    pub engine_id: Option<String>,
    pub worktree: Option<String>,
    /// The worker host the worktree is on; `None` for this machine.
    pub host: Option<String>,
    pub state: TaskState,
    pub note: String,
    pub raw: String,
    /// When the line was read (RFC 3339 UTC).
    pub ts: String,
}

/// The status verb that asks for an artifact.
pub const ARTIFACT_VERB: &str = "artifact";
/// The activity log entry saying why an `artifact` line was not published.
pub const ARTIFACT_REFUSED_KIND: &str = "artifact-refused";

const SELECT: &str =
    "SELECT a.id, a.project_id, a.slug, a.title, a.kind, a.summary, a.created_by, \
                      a.task_id, a.current_version, v.path, v.mime, v.bytes, a.pinned, \
                      a.archived_at, a.created_at, a.updated_at \
                      FROM artifacts a JOIN artifact_versions v \
                      ON v.artifact_id = a.id AND v.n = a.current_version";

const VERSION_SELECT: &str = "SELECT artifact_id, n, path, bytes, sha256, mime, note, created_by, \
                              commit_sha, lfs, created_at FROM artifact_versions";

fn kind_of(s: &str) -> LibraryKind {
    LibraryKind::parse(s).unwrap_or(LibraryKind::File)
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn from_row(r: &Row) -> rusqlite::Result<Artifact> {
    let path: String = r.get(9)?;
    Ok(Artifact {
        id: r.get(0)?,
        project_id: r.get(1)?,
        slug: r.get(2)?,
        title: r.get(3)?,
        kind: kind_of(&r.get::<_, String>(4)?),
        summary: r.get(5)?,
        created_by: r.get(6)?,
        task_id: r.get(7)?,
        current_version: r.get(8)?,
        file_name: file_name(&path),
        mime: r.get(10)?,
        bytes: r.get(11)?,
        pinned: r.get::<_, i64>(12)? != 0,
        archived_at: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

fn version_from_row(r: &Row) -> rusqlite::Result<ArtifactVersion> {
    Ok(ArtifactVersion {
        artifact_id: r.get(0)?,
        n: r.get(1)?,
        path: r.get(2)?,
        bytes: r.get(3)?,
        sha256: r.get(4)?,
        mime: r.get(5)?,
        note: r.get(6)?,
        created_by: r.get(7)?,
        commit: r.get(8)?,
        lfs: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
    })
}

/// An artifact by id or slug, within `project_id`.
fn get(c: &Connection, project_id: &str, id_or_slug: &str) -> Result<Artifact> {
    c.query_row(
        &format!("{SELECT} WHERE a.project_id = ?1 AND (a.id = ?2 OR a.slug = ?2)"),
        params![project_id, id_or_slug],
        from_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

fn insert_version(
    tx: &Transaction,
    v: &ArtifactVersion,
    task_event_id: Option<i64>,
) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT OR REPLACE INTO artifact_versions
           (artifact_id, n, path, bytes, sha256, mime, note, created_by, commit_sha, lfs,
            created_at, task_event_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            v.artifact_id,
            v.n,
            v.path,
            v.bytes,
            v.sha256,
            v.mime,
            v.note,
            v.created_by,
            v.commit,
            v.lfs as i64,
            v.created_at,
            task_event_id
        ],
    )
}

/// Inserts `a`, or updates what the repo says about it, keeping `pinned`
/// and `archived_at`.
fn upsert(tx: &Transaction, a: &Artifact) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO artifacts
           (id, project_id, slug, title, kind, summary, created_by, task_id, current_version,
            pinned, archived_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(id) DO UPDATE SET
           slug = excluded.slug, title = excluded.title, kind = excluded.kind,
           summary = excluded.summary, current_version = excluded.current_version,
           updated_at = excluded.updated_at",
        params![
            a.id,
            a.project_id,
            a.slug,
            a.title,
            a.kind.as_str(),
            a.summary,
            a.created_by,
            a.task_id,
            a.current_version,
            a.pinned as i64,
            a.archived_at,
            a.created_at,
            a.updated_at
        ],
    )
}

fn emit(
    tx: &Transaction,
    events: &mut Vec<Event>,
    event: EventType,
    changed: &ArtifactChanged,
) -> Result<()> {
    append_event(
        tx,
        events,
        Some(&changed.artifact.project_id),
        event,
        serde_json::to_value(changed)?,
    )
}

impl Store {
    /// A Project's artifacts, pinned first, then most recently changed.
    pub fn list_artifacts(&self, project_id: &str, f: &ArtifactFilter) -> Result<Vec<Artifact>> {
        self.query_artifacts(Some(project_id), f)
    }

    /// Every Project's artifacts that match `f` (the All projects search).
    pub fn list_all_artifacts(&self, f: &ArtifactFilter) -> Result<Vec<Artifact>> {
        self.query_artifacts(None, f)
    }

    fn query_artifacts(
        &self,
        project_id: Option<&str>,
        f: &ArtifactFilter,
    ) -> Result<Vec<Artifact>> {
        self.read(|c| {
            let mut sql = format!("{SELECT} WHERE (a.archived_at IS NOT NULL) = ?1");
            let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(f.archived)];
            if let Some(p) = project_id {
                args.push(Box::new(p.to_string()));
                sql.push_str(&format!(" AND a.project_id = ?{}", args.len()));
            }
            if let Some(k) = f.kind {
                args.push(Box::new(k.as_str()));
                sql.push_str(&format!(" AND a.kind = ?{}", args.len()));
            }
            match f.by.as_deref() {
                None => {}
                Some("worker") => sql.push_str(" AND a.created_by LIKE 'task:%'"),
                Some(by) => {
                    args.push(Box::new(by.to_string()));
                    sql.push_str(&format!(" AND a.created_by = ?{}", args.len()));
                }
            }
            if let Some(t) = &f.task_id {
                args.push(Box::new(t.clone()));
                sql.push_str(&format!(" AND a.task_id = ?{}", args.len()));
            }
            if let Some(q) = f.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                let like = format!(
                    "%{}%",
                    q.to_lowercase()
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                );
                args.push(Box::new(like));
                let i = args.len();
                sql.push_str(&format!(
                    " AND (lower(a.title) LIKE ?{i} ESCAPE '\\' OR a.slug LIKE ?{i} ESCAPE '\\' \
                     OR lower(coalesce(a.summary, '')) LIKE ?{i} ESCAPE '\\')"
                ));
            }
            sql.push_str(" ORDER BY a.pinned DESC, a.updated_at DESC, a.id DESC");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(args.iter().map(|b| b.as_ref())),
                from_row,
            )?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// An artifact by its id or slug.
    pub fn get_artifact(&self, project_id: &str, id_or_slug: &str) -> Result<Artifact> {
        self.read(|c| get(c, project_id, id_or_slug))
    }

    /// An artifact's versions, newest first.
    pub fn artifact_versions(&self, artifact_id: &str) -> Result<Vec<ArtifactVersion>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{VERSION_SELECT} WHERE artifact_id = ?1 ORDER BY n DESC"
            ))?;
            let rows = stmt.query_map([artifact_id], version_from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// One version of an artifact.
    pub fn artifact_version(&self, artifact_id: &str, n: i64) -> Result<ArtifactVersion> {
        self.read(|c| {
            c.query_row(
                &format!("{VERSION_SELECT} WHERE artifact_id = ?1 AND n = ?2"),
                params![artifact_id, n],
                version_from_row,
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })
    }

    /// Records a version the Project repo now holds: `artifact` as it
    /// stands with it (its `current_version` is the version's `n`). Emits
    /// `artifact.published` for the first version, `artifact.updated`
    /// otherwise. `task_event_id` is the status line it came from, if any.
    pub fn record_artifact_version(
        &self,
        artifact: &Artifact,
        version: &ArtifactVersion,
        task_event_id: Option<i64>,
    ) -> Result<ArtifactChanged> {
        self.write(|tx, events| {
            let existed: bool = tx
                .query_row(
                    "SELECT 1 FROM artifacts WHERE id = ?1",
                    [&artifact.id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            upsert(tx, artifact)?;
            // An amend replaces a version; the status line that made the old
            // one stays handled, so it is not published again.
            let replaced: Option<i64> = tx
                .query_row(
                    "SELECT task_event_id FROM artifact_versions WHERE artifact_id = ?1 AND n = ?2",
                    params![version.artifact_id, version.n],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(old) = replaced.filter(|old| Some(*old) != task_event_id) {
                tx.execute(
                    "INSERT OR REPLACE INTO artifact_refusals (task_event_id, reason) VALUES (?1, ?2)",
                    params![old, format!("amended into version {}", version.n)],
                )?;
            }
            insert_version(tx, version, task_event_id)?;
            let changed = ArtifactChanged {
                artifact: get(tx, &artifact.project_id, &artifact.id)?,
                version: Some(version.clone()),
            };
            let event = if existed {
                EventType::ArtifactUpdated
            } else {
                EventType::ArtifactPublished
            };
            emit(tx, events, event, &changed)?;
            Ok(changed)
        })
    }

    /// Renames, pins, archives or summarizes an artifact; emits
    /// `artifact.updated`. `title` and `summary` changes are the caller's to
    /// commit to `artifact.yaml` first.
    pub fn update_artifact(
        &self,
        project_id: &str,
        id_or_slug: &str,
        title: Option<&str>,
        summary: Option<Option<&str>>,
        pinned: Option<bool>,
        archived: Option<bool>,
    ) -> Result<Artifact> {
        self.write(|tx, events| {
            let a = get(tx, project_id, id_or_slug)?;
            let now = now_rfc3339();
            if let Some(t) = title {
                tx.execute(
                    "UPDATE artifacts SET title = ?2, updated_at = ?3 WHERE id = ?1",
                    params![a.id, t, now],
                )?;
            }
            if let Some(s) = summary {
                tx.execute(
                    "UPDATE artifacts SET summary = ?2, updated_at = ?3 WHERE id = ?1",
                    params![a.id, s, now],
                )?;
            }
            if let Some(p) = pinned {
                tx.execute(
                    "UPDATE artifacts SET pinned = ?2 WHERE id = ?1",
                    params![a.id, p as i64],
                )?;
            }
            match archived {
                Some(true) if a.archived_at.is_none() => {
                    tx.execute(
                        "UPDATE artifacts SET archived_at = ?2 WHERE id = ?1",
                        params![a.id, now],
                    )?;
                }
                Some(false) => {
                    tx.execute(
                        "UPDATE artifacts SET archived_at = NULL WHERE id = ?1",
                        [&a.id],
                    )?;
                }
                _ => {}
            }
            let changed = ArtifactChanged {
                artifact: get(tx, project_id, &a.id)?,
                version: None,
            };
            emit(tx, events, EventType::ArtifactUpdated, &changed)?;
            Ok(changed.artifact)
        })
    }

    /// Replaces the Project's index with what its repo holds, keeping
    /// `pinned` and `archived_at` of the artifacts that remain. Emits
    /// nothing: clients read the list again when they connect.
    pub fn reindex_artifacts(
        &self,
        project_id: &str,
        found: &[(Artifact, Vec<ArtifactVersion>)],
    ) -> Result<()> {
        self.write(|tx, _| {
            let ids: Vec<&str> = found.iter().map(|(a, _)| a.id.as_str()).collect();
            let have: Vec<String> = {
                let mut stmt = tx.prepare("SELECT id FROM artifacts WHERE project_id = ?1")?;
                let rows = stmt.query_map([project_id], |r| r.get(0))?;
                rows.collect::<std::result::Result<_, _>>()?
            };
            for gone in have.iter().filter(|id| !ids.contains(&id.as_str())) {
                tx.execute("DELETE FROM artifacts WHERE id = ?1", [gone])?;
            }
            for (a, versions) in found {
                // A slug moved to a new id: the old row goes.
                tx.execute(
                    "DELETE FROM artifacts WHERE project_id = ?1 AND slug = ?2 AND id <> ?3",
                    params![project_id, a.slug, a.id],
                )?;
                upsert(tx, a)?;
                let keep: Vec<i64> = versions.iter().map(|v| v.n).collect();
                let stale: Vec<i64> = {
                    let mut stmt =
                        tx.prepare("SELECT n FROM artifact_versions WHERE artifact_id = ?1")?;
                    let rows = stmt.query_map([&a.id], |r| r.get(0))?;
                    rows.collect::<std::result::Result<Vec<i64>, _>>()?
                        .into_iter()
                        .filter(|n| !keep.contains(n))
                        .collect()
                };
                for n in stale {
                    tx.execute(
                        "DELETE FROM artifact_versions WHERE artifact_id = ?1 AND n = ?2",
                        params![a.id, n],
                    )?;
                }
                for v in versions {
                    // Keep the status line a version came from.
                    tx.execute(
                        "INSERT INTO artifact_versions
                           (artifact_id, n, path, bytes, sha256, mime, note, created_by,
                            commit_sha, lfs, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                         ON CONFLICT(artifact_id, n) DO UPDATE SET
                           path = excluded.path, bytes = excluded.bytes,
                           sha256 = excluded.sha256, mime = excluded.mime,
                           note = excluded.note, created_by = excluded.created_by,
                           commit_sha = excluded.commit_sha, lfs = excluded.lfs,
                           created_at = excluded.created_at",
                        params![
                            v.artifact_id,
                            v.n,
                            v.path,
                            v.bytes,
                            v.sha256,
                            v.mime,
                            v.note,
                            v.created_by,
                            v.commit,
                            v.lfs as i64,
                            v.created_at
                        ],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// `artifact` status lines not yet published or refused, oldest first.
    pub fn pending_artifacts(&self, project_id: &str) -> Result<Vec<PendingArtifact>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT e.id, t.id, t.engine_id, t.worktree_path, t.host, t.state,
                        e.note, e.raw, e.ts
                 FROM task_events e JOIN tasks t ON t.id = e.task_id
                 WHERE e.project_id = ?1 AND e.kind = ?2
                   AND NOT EXISTS (SELECT 1 FROM artifact_versions v WHERE v.task_event_id = e.id)
                   AND NOT EXISTS (SELECT 1 FROM artifact_refusals r WHERE r.task_event_id = e.id)
                 ORDER BY e.id",
            )?;
            let rows = stmt.query_map(params![project_id, ARTIFACT_VERB], |r| {
                Ok(PendingArtifact {
                    task_event_id: r.get(0)?,
                    task_id: r.get(1)?,
                    engine_id: r.get(2)?,
                    worktree: r.get(3)?,
                    host: r.get(4)?,
                    state: TaskState::parse(&r.get::<_, String>(5)?),
                    note: r.get(6)?,
                    raw: r.get(7)?,
                    ts: r.get(8)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Marks an `artifact` status line as one that cannot be published, and
    /// says so in the task's activity log.
    pub fn refuse_artifact_line(&self, line: &PendingArtifact, reason: &str) -> Result<()> {
        self.write(|tx, events| {
            tx.execute(
                "INSERT OR REPLACE INTO artifact_refusals (task_event_id, reason) VALUES (?1, ?2)",
                params![line.task_event_id, reason],
            )?;
            let project_id: String = tx.query_row(
                "SELECT project_id FROM tasks WHERE id = ?1",
                [&line.task_id],
                |r| r.get(0),
            )?;
            let title = line.note.trim();
            let note = match title.is_empty() {
                true => format!("Not published to the library: {reason}"),
                false => format!("\"{title}\" was not published to the library: {reason}"),
            };
            let ts = now_rfc3339();
            tx.execute(
                "INSERT INTO task_events (task_id, project_id, kind, decision_key, note, raw, ts)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6)",
                params![
                    line.task_id,
                    project_id,
                    ARTIFACT_REFUSED_KIND,
                    note,
                    format!("{ARTIFACT_REFUSED_KIND}: {note}"),
                    ts
                ],
            )?;
            let event = TaskEvent {
                id: tx.last_insert_rowid(),
                task_id: line.task_id.clone(),
                project_id: project_id.clone(),
                kind: ARTIFACT_REFUSED_KIND.into(),
                decision_key: None,
                note,
                ts,
            };
            append_event(
                tx,
                events,
                Some(&project_id),
                EventType::TaskEvent,
                serde_json::to_value(&event)?,
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::CreateProject;

    fn project(store: &Store) -> String {
        store
            .create_project(CreateProject {
                name: "P".into(),
                goal: None,
                workspace_path: Some("/w".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap()
            .id
    }

    fn artifact(p: &str, id: &str, slug: &str, title: &str, n: i64) -> Artifact {
        Artifact {
            id: id.into(),
            project_id: p.into(),
            slug: slug.into(),
            title: title.into(),
            kind: LibraryKind::Doc,
            summary: None,
            created_by: "task:tsk_1".into(),
            task_id: Some("tsk_1".into()),
            current_version: n,
            file_name: "plan.md".into(),
            mime: "text/markdown".into(),
            bytes: 3,
            pinned: false,
            archived_at: None,
            created_at: "2026-12-05T00:00:00Z".into(),
            updated_at: format!("2026-12-05T00:00:0{n}Z"),
        }
    }

    fn version(id: &str, slug: &str, n: i64) -> ArtifactVersion {
        ArtifactVersion {
            artifact_id: id.into(),
            n,
            path: format!("library/{slug}/plan.md"),
            bytes: 3,
            sha256: "ab".into(),
            mime: "text/markdown".into(),
            note: None,
            created_by: "task:tsk_1".into(),
            commit: Some("c0ffee".into()),
            lfs: false,
            created_at: "2026-12-05T00:00:00Z".into(),
        }
    }

    #[test]
    fn versions_publish_then_update() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        let mut rx = store.subscribe();
        let first = store
            .record_artifact_version(
                &artifact(&p, "art_1", "plan", "Plan", 1),
                &version("art_1", "plan", 1),
                None,
            )
            .unwrap();
        assert_eq!(first.artifact.file_name, "plan.md");
        assert_eq!(
            rx.try_recv().unwrap().event_type,
            EventType::ArtifactPublished
        );
        store
            .record_artifact_version(
                &artifact(&p, "art_1", "plan", "Plan v2", 2),
                &version("art_1", "plan", 2),
                Some(7),
            )
            .unwrap();
        assert_eq!(
            rx.try_recv().unwrap().event_type,
            EventType::ArtifactUpdated
        );
        let a = store.get_artifact(&p, "plan").unwrap();
        assert_eq!((a.current_version, a.title.as_str()), (2, "Plan v2"));
        let ns: Vec<i64> = store
            .artifact_versions("art_1")
            .unwrap()
            .iter()
            .map(|v| v.n)
            .collect();
        assert_eq!(ns, [2, 1]);
        assert!(matches!(
            store.artifact_version("art_1", 3),
            Err(StoreError::NotFound)
        ));
    }

    #[test]
    fn lists_filter_and_pin_first() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        for (id, slug, title) in [
            ("art_1", "plan", "Migration plan"),
            ("art_2", "review", "Review of 100%"),
        ] {
            store
                .record_artifact_version(
                    &artifact(&p, id, slug, title, 1),
                    &version(id, slug, 1),
                    None,
                )
                .unwrap();
        }
        let all = store
            .list_artifacts(&p, &ArtifactFilter::default())
            .unwrap();
        assert_eq!(all.len(), 2);
        store
            .update_artifact(&p, "art_1", None, None, Some(true), None)
            .unwrap();
        let all = store
            .list_artifacts(&p, &ArtifactFilter::default())
            .unwrap();
        assert_eq!(all[0].id, "art_1");
        let q = |q: &str| {
            store
                .list_artifacts(
                    &p,
                    &ArtifactFilter {
                        q: Some(q.into()),
                        ..Default::default()
                    },
                )
                .unwrap()
                .len()
        };
        assert_eq!(q("MIGRATION"), 1);
        assert_eq!(q("100%"), 1);
        assert_eq!(q("_"), 0);
        let by = |by: &str| ArtifactFilter {
            by: Some(by.into()),
            ..Default::default()
        };
        assert_eq!(store.list_artifacts(&p, &by("worker")).unwrap().len(), 2);
        assert_eq!(
            store.list_artifacts(&p, &by("coordinator")).unwrap().len(),
            0
        );
        store
            .update_artifact(&p, "review", None, None, None, Some(true))
            .unwrap();
        assert_eq!(
            store
                .list_artifacts(&p, &ArtifactFilter::default())
                .unwrap()
                .len(),
            1
        );
        let archived = ArtifactFilter {
            archived: true,
            ..Default::default()
        };
        assert_eq!(store.list_artifacts(&p, &archived).unwrap()[0].id, "art_2");
    }

    #[test]
    fn reindex_keeps_pins_and_drops_what_the_repo_lost() {
        let store = Store::open_in_memory().unwrap();
        let p = project(&store);
        store
            .record_artifact_version(
                &artifact(&p, "art_1", "plan", "Plan", 1),
                &version("art_1", "plan", 1),
                None,
            )
            .unwrap();
        store
            .record_artifact_version(
                &artifact(&p, "art_2", "gone", "Gone", 1),
                &version("art_2", "gone", 1),
                None,
            )
            .unwrap();
        store
            .update_artifact(&p, "art_1", None, None, Some(true), None)
            .unwrap();
        store
            .reindex_artifacts(
                &p,
                &[(
                    artifact(&p, "art_1", "plan", "Plan", 2),
                    vec![version("art_1", "plan", 1), version("art_1", "plan", 2)],
                )],
            )
            .unwrap();
        let all = store
            .list_artifacts(&p, &ArtifactFilter::default())
            .unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].pinned);
        assert_eq!(all[0].current_version, 2);
    }
}
