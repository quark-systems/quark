//! What Quark knows about each Beads memory beside its text (`memory_book`):
//! its kind, topic, when it was true, what replaced it and how often it was
//! read. Beads holds the memories in force; an archived one lives only here.
//! `crate::memory_book` keeps the two together.

use std::collections::BTreeMap;

use quark_systems::{MemoryArchiveReason, MemoryKind};
use rusqlite::{params, Row};

use super::{Result, Store, StoreError};
use crate::now_rfc3339;

/// Most tasks kept in `used_in`.
const MAX_USED_IN: usize = 20;

/// One memory, in force or archived.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BookEntry {
    pub key: String,
    pub text: String,
    pub kind: MemoryKind,
    /// A person set the kind.
    pub kind_set: bool,
    pub topic: Option<String>,
    pub valid_from: String,
    pub valid_to: Option<String>,
    /// Why it was archived; `None` while it is in force.
    pub archived: Option<MemoryArchiveReason>,
    pub superseded_by: Option<String>,
    pub verified_at: Option<String>,
    pub reads: u32,
    pub last_read: Option<String>,
    pub used_in: Vec<String>,
    /// Not exported: another machine makes its own.
    #[serde(skip)]
    pub embedding: Option<Vec<f32>>,
    #[serde(skip)]
    pub embedding_model: Option<String>,
}

const SELECT: &str = "SELECT key, text, kind, kind_set, topic, valid_from, valid_to, archived_as, \
                      superseded_by, verified_at, reads, last_read, used_in, embedding, \
                      embedding_model FROM memory_book";

pub fn kind_str(k: MemoryKind) -> &'static str {
    match k {
        MemoryKind::Rule => "rule",
        MemoryKind::Fact => "fact",
        MemoryKind::Gotcha => "gotcha",
        MemoryKind::Snapshot => "snapshot",
    }
}

fn kind_of(s: &str) -> MemoryKind {
    match s {
        "rule" => MemoryKind::Rule,
        "gotcha" => MemoryKind::Gotcha,
        "snapshot" => MemoryKind::Snapshot,
        _ => MemoryKind::Fact,
    }
}

fn reason_str(r: MemoryArchiveReason) -> &'static str {
    match r {
        MemoryArchiveReason::Superseded => "superseded",
        MemoryArchiveReason::Merged => "merged",
        MemoryArchiveReason::Expired => "expired",
        MemoryArchiveReason::MovedToDocs => "moved_to_docs",
        MemoryArchiveReason::Forgotten => "forgotten",
    }
}

fn reason_of(s: &str) -> MemoryArchiveReason {
    match s {
        "superseded" => MemoryArchiveReason::Superseded,
        "merged" => MemoryArchiveReason::Merged,
        "expired" => MemoryArchiveReason::Expired,
        "moved_to_docs" => MemoryArchiveReason::MovedToDocs,
        _ => MemoryArchiveReason::Forgotten,
    }
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

fn entry_from_row(r: &Row) -> rusqlite::Result<BookEntry> {
    Ok(BookEntry {
        key: r.get(0)?,
        text: r.get(1)?,
        kind: kind_of(&r.get::<_, String>(2)?),
        kind_set: r.get(3)?,
        topic: r.get(4)?,
        valid_from: r.get(5)?,
        valid_to: r.get(6)?,
        archived: r.get::<_, Option<String>>(7)?.map(|s| reason_of(&s)),
        superseded_by: r.get(8)?,
        verified_at: r.get(9)?,
        reads: r.get(10)?,
        last_read: r.get(11)?,
        used_in: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
        embedding: r.get::<_, Option<Vec<u8>>>(13)?.map(|b| from_blob(&b)),
        embedding_model: r.get(14)?,
    })
}

impl Store {
    /// Every memory the Project has or had, by key.
    pub fn memory_book(&self, project_id: &str) -> Result<Vec<BookEntry>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!("{SELECT} WHERE project_id = ?1 ORDER BY key"))?;
            let rows = stmt.query_map([project_id], entry_from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Makes the book agree with `live`, the memories Beads has now. A new
    /// one is entered as `describe` says (its kind, and since when it is
    /// true); one whose text changed is true as of now; one Beads no longer
    /// has is archived as forgotten, and one it has again is in force.
    pub fn sync_memory_book(
        &self,
        project_id: &str,
        live: &BTreeMap<String, String>,
        describe: impl Fn(&str, &str) -> (MemoryKind, Option<String>),
    ) -> Result<()> {
        let old: BTreeMap<String, BookEntry> = self
            .memory_book(project_id)?
            .into_iter()
            .map(|e| (e.key.clone(), e))
            .collect();
        let gone: Vec<&String> = old
            .values()
            .filter(|e| e.archived.is_none() && !live.contains_key(&e.key))
            .map(|e| &e.key)
            .collect();
        let new: Vec<(&String, &String)> = live
            .iter()
            .filter(|(k, v)| {
                old.get(*k)
                    .is_none_or(|e| e.archived.is_some() || e.text != **v)
            })
            .collect();
        if gone.is_empty() && new.is_empty() {
            return Ok(());
        }
        self.write(|tx, _| {
            let now = now_rfc3339();
            for key in gone {
                tx.execute(
                    "UPDATE memory_book SET archived_as = 'forgotten', valid_to = ?3
                     WHERE project_id = ?1 AND key = ?2",
                    params![project_id, key, now],
                )?;
            }
            for (key, text) in new {
                let (kind, since) = describe(key, text);
                // An unchanged text that is back keeps its age and its reads.
                tx.execute(
                    "INSERT INTO memory_book (project_id, key, text, kind, valid_from)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (project_id, key) DO UPDATE SET
                         text = excluded.text,
                         kind = CASE WHEN kind_set THEN kind ELSE excluded.kind END,
                         valid_from = CASE WHEN text = excluded.text THEN valid_from ELSE ?6 END,
                         embedding = CASE WHEN text = excluded.text THEN embedding END,
                         valid_to = NULL, archived_as = NULL, superseded_by = NULL",
                    params![
                        project_id,
                        key,
                        text,
                        kind_str(kind),
                        since.as_ref().unwrap_or(&now),
                        now
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Archives the memory `key`. Conflicts when it already is.
    pub fn archive_memory(
        &self,
        project_id: &str,
        key: &str,
        reason: MemoryArchiveReason,
        superseded_by: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _| {
            let n = tx.execute(
                "UPDATE memory_book SET archived_as = ?3, superseded_by = ?4, valid_to = ?5
                 WHERE project_id = ?1 AND key = ?2 AND archived_as IS NULL",
                params![
                    project_id,
                    key,
                    reason_str(reason),
                    superseded_by,
                    now_rfc3339()
                ],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound);
            }
            Ok(())
        })
    }

    /// Puts an archived memory back in force.
    pub fn unarchive_memory(&self, project_id: &str, key: &str) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE memory_book SET archived_as = NULL, superseded_by = NULL, valid_to = NULL
                 WHERE project_id = ?1 AND key = ?2",
                params![project_id, key],
            )?;
            Ok(())
        })
    }

    /// Enters a memory as another Quark's export of the Project had it,
    /// unless this one already knows it.
    pub fn import_memory_book_entry(&self, project_id: &str, e: &BookEntry) -> Result<bool> {
        self.write(|tx, _| {
            let n = tx.execute(
                "INSERT OR IGNORE INTO memory_book (project_id, key, text, kind, kind_set, topic,
                     valid_from, valid_to, archived_as, superseded_by, verified_at, reads,
                     last_read, used_in)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    project_id,
                    e.key,
                    e.text,
                    kind_str(e.kind),
                    e.kind_set,
                    e.topic,
                    e.valid_from,
                    e.valid_to,
                    e.archived.map(reason_str),
                    e.superseded_by,
                    e.verified_at,
                    e.reads,
                    e.last_read,
                    serde_json::to_string(&e.used_in)?,
                ],
            )?;
            Ok(n > 0)
        })
    }

    /// Counts one read of each of `keys`, for `task`.
    pub fn record_memory_reads(
        &self,
        project_id: &str,
        keys: &[String],
        task: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _| {
            let now = now_rfc3339();
            for key in keys {
                let used: Option<String> = {
                    let mut stmt = tx.prepare_cached(
                        "SELECT used_in FROM memory_book WHERE project_id = ?1 AND key = ?2",
                    )?;
                    let mut rows = stmt.query(params![project_id, key])?;
                    match rows.next()? {
                        Some(r) => Some(r.get(0)?),
                        None => None,
                    }
                };
                let Some(used) = used else { continue };
                let mut used: Vec<String> = serde_json::from_str(&used).unwrap_or_default();
                if let Some(t) = task {
                    used.retain(|u| u != t);
                    used.push(t.to_string());
                    let extra = used.len().saturating_sub(MAX_USED_IN);
                    used.drain(..extra);
                }
                tx.execute(
                    "UPDATE memory_book SET reads = reads + 1, last_read = ?3, used_in = ?4
                     WHERE project_id = ?1 AND key = ?2",
                    params![project_id, key, now, serde_json::to_string(&used)?],
                )?;
            }
            Ok(())
        })
    }

    /// Sets what a person says a memory is; `None` leaves a field, an empty
    /// topic clears it.
    pub fn set_memory_details(
        &self,
        project_id: &str,
        key: &str,
        kind: Option<MemoryKind>,
        topic: Option<&str>,
    ) -> Result<()> {
        self.write(|tx, _| {
            let n = tx.execute(
                "UPDATE memory_book SET
                     kind = COALESCE(?3, kind),
                     kind_set = kind_set OR ?3 IS NOT NULL,
                     topic = CASE WHEN ?4 IS NULL THEN topic ELSE NULLIF(?4, '') END
                 WHERE project_id = ?1 AND key = ?2",
                params![project_id, key, kind.map(kind_str), topic],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound);
            }
            Ok(())
        })
    }

    /// Notes that the memories `keys` were checked and are still true.
    pub fn verify_memories(&self, project_id: &str, keys: &[String]) -> Result<()> {
        self.write(|tx, _| {
            for key in keys {
                tx.execute(
                    "UPDATE memory_book SET verified_at = ?3 WHERE project_id = ?1 AND key = ?2",
                    params![project_id, key, now_rfc3339()],
                )?;
            }
            Ok(())
        })
    }

    /// Sets the topic of each memory that has none.
    pub fn fill_memory_topics(
        &self,
        project_id: &str,
        topics: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.write(|tx, _| {
            for (key, topic) in topics {
                tx.execute(
                    "UPDATE memory_book SET topic = ?3
                     WHERE project_id = ?1 AND key = ?2 AND topic IS NULL",
                    params![project_id, key, topic],
                )?;
            }
            Ok(())
        })
    }

    /// Keeps the embeddings `model` made, unless the text changed since.
    pub fn set_memory_embeddings(
        &self,
        project_id: &str,
        model: &str,
        made: &[(String, String, Vec<f32>)],
    ) -> Result<()> {
        self.write(|tx, _| {
            for (key, text, v) in made {
                tx.execute(
                    "UPDATE memory_book SET embedding = ?4, embedding_model = ?5
                     WHERE project_id = ?1 AND key = ?2 AND text = ?3",
                    params![project_id, key, text, to_blob(v), model],
                )?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::CreateProject;

    fn setup() -> (Store, String) {
        let store = Store::open_in_memory().unwrap();
        let p = store
            .create_project(CreateProject {
                name: "P".into(),
                goal: None,
                workspace_path: Some("/w".into()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        (store, p.id)
    }

    fn live(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn sync(store: &Store, p: &str, pairs: &[(&str, &str)]) -> BTreeMap<String, BookEntry> {
        store
            .sync_memory_book(p, &live(pairs), |_, _| {
                (MemoryKind::Fact, Some("2026-01-01T00:00:00Z".into()))
            })
            .unwrap();
        store
            .memory_book(p)
            .unwrap()
            .into_iter()
            .map(|e| (e.key.clone(), e))
            .collect()
    }

    #[test]
    fn the_book_follows_beads_and_never_loses_a_text() {
        let (store, p) = setup();
        let b = sync(&store, &p, &[("a", "one"), ("b", "two")]);
        assert_eq!(b["a"].valid_from, "2026-01-01T00:00:00Z");
        store
            .set_memory_embeddings(&p, "m", &[("a".into(), "one".into(), vec![0.5, -1.0])])
            .unwrap();
        store
            .record_memory_reads(&p, &["a".into(), "none".into()], Some("t1"))
            .unwrap();
        store
            .record_memory_reads(&p, &["a".into()], Some("t1"))
            .unwrap();

        // `b` is gone from Beads and `a` says something else.
        let b = sync(&store, &p, &[("a", "one, corrected")]);
        assert_eq!(b["b"].archived, Some(MemoryArchiveReason::Forgotten));
        assert_eq!(b["b"].text, "two");
        assert!(b["b"].valid_to.is_some());
        assert_eq!(b["a"].reads, 2);
        assert_eq!(b["a"].used_in, ["t1"]);
        assert!(b["a"].embedding.is_none(), "it was of the old text");
        assert!(b["a"].valid_from.as_str() > "2026-01-01T00:00:00Z");

        // Back as it was: in force again, as old as before.
        let b = sync(&store, &p, &[("a", "one, corrected"), ("b", "two")]);
        assert_eq!(b["b"].archived, None);
        assert_eq!(b["b"].valid_from, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn an_archived_memory_keeps_why_when_beads_drops_it() {
        let (store, p) = setup();
        sync(&store, &p, &[("a", "one"), ("b", "two")]);
        store
            .archive_memory(&p, "a", MemoryArchiveReason::Superseded, Some("b"))
            .unwrap();
        let b = sync(&store, &p, &[("b", "two")]);
        assert_eq!(b["a"].archived, Some(MemoryArchiveReason::Superseded));
        assert_eq!(b["a"].superseded_by.as_deref(), Some("b"));
        assert!(matches!(
            store.archive_memory(&p, "a", MemoryArchiveReason::Expired, None),
            Err(StoreError::NotFound)
        ));
    }

    #[test]
    fn a_kind_a_person_set_stays() {
        let (store, p) = setup();
        sync(&store, &p, &[("a", "one")]);
        store
            .set_memory_details(&p, "a", Some(MemoryKind::Rule), Some("builds"))
            .unwrap();
        let b = sync(&store, &p, &[("a", "two")]);
        assert_eq!(b["a"].kind, MemoryKind::Rule);
        assert_eq!(b["a"].topic.as_deref(), Some("builds"));
        store.set_memory_details(&p, "a", None, Some("")).unwrap();
        assert_eq!(store.memory_book(&p).unwrap()[0].topic, None);
    }
}
