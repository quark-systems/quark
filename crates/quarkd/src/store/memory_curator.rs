//! The curator's settings, charter and proposals (`memory_curator`,
//! `memory_curation`). `crate::memory_curator` decides what to propose.

use std::collections::BTreeMap;

use quark_systems::{CurationAction, CurationItem, CurationState, MemoryCharter, MemoryCurator};
use rusqlite::{params, OptionalExtension, Row, Transaction};

use super::{new_id, Result, Store, StoreError};
use crate::now_rfc3339;

/// Most decided items a status shows.
const MAX_DECIDED: usize = 50;

/// A change to propose.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCuration {
    pub action: CurationAction,
    pub keys: Vec<String>,
    pub keep: Option<String>,
    pub text: Option<String>,
    pub why: String,
}

fn action_str(a: CurationAction) -> &'static str {
    match a {
        CurationAction::Supersede => "supersede",
        CurationAction::Merge => "merge",
        CurationAction::Expire => "expire",
        CurationAction::Verify => "verify",
        CurationAction::Graduate => "graduate",
        CurationAction::Charter => "charter",
    }
}

fn action_of(s: &str) -> CurationAction {
    match s {
        "supersede" => CurationAction::Supersede,
        "merge" => CurationAction::Merge,
        "expire" => CurationAction::Expire,
        "graduate" => CurationAction::Graduate,
        "charter" => CurationAction::Charter,
        _ => CurationAction::Verify,
    }
}

fn state_str(s: CurationState) -> &'static str {
    match s {
        CurationState::Proposed => "proposed",
        CurationState::Accepted => "accepted",
        CurationState::Declined => "declined",
        CurationState::Lapsed => "lapsed",
    }
}

const SELECT: &str = "SELECT id, action, keys, keep, text, why, state, created_at, decided_at, \
                      decided_by, edited_by, revise_error FROM memory_curation";

fn item_from_row(r: &Row) -> rusqlite::Result<CurationItem> {
    Ok(CurationItem {
        id: r.get(0)?,
        action: action_of(&r.get::<_, String>(1)?),
        keys: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        keep: r.get(3)?,
        text: r.get(4)?,
        why: r.get(5)?,
        state: match r.get::<_, String>(6)?.as_str() {
            "proposed" => CurationState::Proposed,
            "accepted" => CurationState::Accepted,
            "declined" => CurationState::Declined,
            _ => CurationState::Lapsed,
        },
        created_at: r.get(7)?,
        decided_at: r.get(8)?,
        decided_by: r.get(9)?,
        edited_by: r.get(10)?,
        revising: false,
        revise_error: r.get(11)?,
    })
}

/// The Project's row, made when it has none.
fn row(tx: &Transaction, project_id: &str) -> Result<()> {
    tx.query_row("SELECT 1 FROM projects WHERE id = ?1", [project_id], |_| {
        Ok(())
    })
    .optional()?
    .ok_or(StoreError::NotFound)?;
    tx.execute(
        "INSERT OR IGNORE INTO memory_curator (project_id) VALUES (?1)",
        [project_id],
    )?;
    Ok(())
}

impl Store {
    /// The curator's settings, charter and proposals; `running` is left
    /// false. On and asking first, for a Project it never looked at.
    pub fn memory_curator(&self, project_id: &str) -> Result<MemoryCurator> {
        self.read(|c| {
            c.query_row("SELECT 1 FROM projects WHERE id = ?1", [project_id], |_| {
                Ok(())
            })
            .optional()?
            .ok_or(StoreError::NotFound)?;
            let mut out = c
                .query_row(
                    "SELECT enabled, auto_archive, last_run, last_note, charter, charter_at,
                         charter_by
                     FROM memory_curator WHERE project_id = ?1",
                    [project_id],
                    |r| {
                        let text: Option<String> = r.get(4)?;
                        let (at, by): (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
                        Ok(MemoryCurator {
                            enabled: r.get(0)?,
                            auto_archive: r.get(1)?,
                            running: false,
                            last_run: r.get(2)?,
                            last_note: r.get(3)?,
                            charter: text.map(|text| MemoryCharter {
                                text,
                                updated_at: at.unwrap_or_default(),
                                updated_by: by.unwrap_or_default(),
                            }),
                            items: Vec::new(),
                        })
                    },
                )
                .optional()?
                .unwrap_or(MemoryCurator {
                    enabled: true,
                    auto_archive: false,
                    running: false,
                    last_run: None,
                    last_note: None,
                    charter: None,
                    items: Vec::new(),
                });
            let mut stmt = c.prepare(&format!(
                "{SELECT} WHERE project_id = ?1 AND state = 'proposed' ORDER BY id"
            ))?;
            let open = stmt.query_map([project_id], item_from_row)?;
            out.items = open.collect::<std::result::Result<_, _>>()?;
            let mut stmt = c.prepare(&format!(
                "{SELECT} WHERE project_id = ?1 AND state IN ('accepted', 'declined')
                 ORDER BY decided_at DESC, id DESC LIMIT {MAX_DECIDED}"
            ))?;
            let done = stmt.query_map([project_id], item_from_row)?;
            for item in done {
                out.items.push(item?);
            }
            Ok(out)
        })
    }

    /// The changes the user ever declined, so they are not proposed again.
    pub fn declined_curation(&self, project_id: &str) -> Result<Vec<CurationItem>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT} WHERE project_id = ?1 AND state = 'declined'"
            ))?;
            let rows = stmt.query_map([project_id], item_from_row)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// What the last run looked at.
    pub fn curator_last_seen(&self, project_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT last_seen FROM memory_curator WHERE project_id = ?1",
                [project_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
        })
    }

    pub fn set_memory_curator(
        &self,
        project_id: &str,
        enabled: Option<bool>,
        auto_archive: Option<bool>,
    ) -> Result<()> {
        self.write(|tx, _| {
            row(tx, project_id)?;
            tx.execute(
                "UPDATE memory_curator SET enabled = COALESCE(?2, enabled),
                     auto_archive = COALESCE(?3, auto_archive)
                 WHERE project_id = ?1",
                params![project_id, enabled, auto_archive],
            )?;
            Ok(())
        })
    }

    /// Writes the charter; an empty one removes it.
    pub fn set_memory_charter(&self, project_id: &str, text: &str, by: &str) -> Result<()> {
        let text = Some(text.trim()).filter(|t| !t.is_empty());
        self.write(|tx, _| {
            row(tx, project_id)?;
            tx.execute(
                "UPDATE memory_curator SET charter = ?2, charter_at = ?3, charter_by = ?4
                 WHERE project_id = ?1",
                params![project_id, text, now_rfc3339(), by],
            )?;
            Ok(())
        })
    }

    /// Records a run: its proposals take the place of the ones still
    /// waiting, except a charter the user has worked on: that one stays, and
    /// the run's own is left out, unless the charter in force changed since.
    /// `texts` is what the memories said when it read them, by key,
    /// with the charter under an empty one. Returns the proposals with their
    /// ids.
    pub fn record_curation(
        &self,
        project_id: &str,
        items: &[NewCuration],
        texts: &BTreeMap<String, String>,
        note: &str,
        seen: &str,
    ) -> Result<Vec<CurationItem>> {
        self.write(|tx, _| {
            row(tx, project_id)?;
            let now = now_rfc3339();
            let edited: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT id, read_texts FROM memory_curation
                     WHERE project_id = ?1 AND state = 'proposed' AND action = 'charter'
                         AND edited_by IS NOT NULL",
                    [project_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let kept = edited.and_then(|(id, read)| {
                let read: BTreeMap<String, String> = serde_json::from_str(&read?).ok()?;
                (read.get("") == texts.get("")).then_some(id)
            });
            tx.execute(
                "UPDATE memory_curation SET state = 'lapsed', decided_at = ?2
                 WHERE project_id = ?1 AND state = 'proposed' AND id IS NOT ?3",
                params![project_id, now, kept],
            )?;
            let mut out = Vec::new();
            for i in items {
                if kept.is_some() && i.action == CurationAction::Charter {
                    continue;
                }
                let item = CurationItem {
                    id: new_id("mcu"),
                    action: i.action,
                    keys: i.keys.clone(),
                    keep: i.keep.clone(),
                    text: i.text.clone(),
                    why: i.why.clone(),
                    state: CurationState::Proposed,
                    created_at: now.clone(),
                    decided_at: None,
                    decided_by: None,
                    edited_by: None,
                    revising: false,
                    revise_error: None,
                };
                let charter = (item.action == CurationAction::Charter).then(String::new);
                let read: BTreeMap<&String, &String> = item
                    .keys
                    .iter()
                    .chain(&item.keep)
                    .chain(&charter)
                    .filter_map(|k| texts.get_key_value(k))
                    .collect();
                tx.execute(
                    "INSERT INTO memory_curation (id, project_id, action, keys, keep, text, why,
                         created_at, read_texts)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        item.id,
                        project_id,
                        action_str(item.action),
                        serde_json::to_string(&item.keys)?,
                        item.keep,
                        item.text,
                        item.why,
                        now,
                        serde_json::to_string(&read)?
                    ],
                )?;
                out.push(item);
            }
            tx.execute(
                "UPDATE memory_curator SET last_run = ?2, last_note = ?3, last_seen = ?4
                 WHERE project_id = ?1",
                params![project_id, now, note, seen],
            )?;
            Ok(out)
        })
    }

    /// What the proposal's memories said when the curator read them, by key.
    pub fn curation_texts(&self, project_id: &str, id: &str) -> Result<BTreeMap<String, String>> {
        let texts: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT read_texts FROM memory_curation WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
        })?;
        Ok(match texts {
            Some(t) => serde_json::from_str(&t)?,
            None => BTreeMap::new(),
        })
    }

    /// A proposal that waits for the user; conflicts when it no longer does.
    pub fn open_curation(&self, project_id: &str, id: &str) -> Result<CurationItem> {
        let item = self.read(|c| {
            c.query_row(
                &format!("{SELECT} WHERE project_id = ?1 AND id = ?2"),
                params![project_id, id],
                item_from_row,
            )
            .optional()?
            .ok_or(StoreError::NotFound)
        })?;
        if item.state != CurationState::Proposed {
            return Err(StoreError::Conflict(format!(
                "the curator's proposal is already {}",
                state_str(item.state)
            )));
        }
        Ok(item)
    }

    /// Changes a waiting proposal's text, unless `text` is none, and records
    /// who did and what went wrong. Whether it still waited.
    pub fn edit_curation(
        &self,
        project_id: &str,
        id: &str,
        text: Option<&str>,
        by: &str,
        error: Option<&str>,
    ) -> Result<bool> {
        self.write(|tx, _| {
            let n = tx.execute(
                "UPDATE memory_curation
                 SET text = COALESCE(?3, text), edited_by = ?4, revise_error = ?5
                 WHERE project_id = ?1 AND id = ?2 AND state = 'proposed'",
                params![project_id, id, text, by, error],
            )?;
            Ok(n > 0)
        })
    }

    pub fn decide_curation(
        &self,
        project_id: &str,
        id: &str,
        state: CurationState,
        by: &str,
    ) -> Result<()> {
        self.write(|tx, _| {
            tx.execute(
                "UPDATE memory_curation SET state = ?3, decided_at = ?4, decided_by = ?5
                 WHERE project_id = ?1 AND id = ?2 AND state = 'proposed'",
                params![project_id, id, state_str(state), now_rfc3339(), by],
            )?;
            Ok(())
        })
    }
}
