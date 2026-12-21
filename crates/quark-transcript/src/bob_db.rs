//! IBM Bob's database (`~/.bob/db/bob.db`), read-only: Bob keeps its
//! conversations in rows, not in a log file. Used by the daemon, and by the
//! relay on a worker host.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Whether Bob has a conversation to continue in `dir`: a top-level task
/// started there, which `bob chat --resume latest` picks up. Read from
/// Bob's database at `db` (`~/.bob/db/bob.db`). With `since`, only a task
/// created at or after it counts, so a reused worktree slot does not offer
/// an earlier occupant's task.
pub fn has_task(db: &Path, dir: &Path, since: Option<std::time::SystemTime>) -> bool {
    if db.as_os_str().is_empty() || !db.is_file() {
        return false;
    }
    let mut dirs = vec![dir.to_string_lossy().into_owned()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        let real = real.to_string_lossy().into_owned();
        if real != dirs[0] {
            dirs.push(real);
        }
    }
    let query = |con: &rusqlite::Connection| -> Result<bool, rusqlite::Error> {
        let cols = columns(con)?;
        let has = |c: &str| cols.iter().any(|x| x == c);
        let Some(in_dir) = in_dir(&has) else {
            return Err(rusqlite::Error::InvalidQuery);
        };
        let mut sql = format!("SELECT 1 FROM tasks WHERE {in_dir}");
        if has("task_type") {
            sql.push_str(" AND (task_type IS NULL OR task_type = 'normal')");
        }
        if has("parent_id") {
            sql.push_str(" AND parent_id IS NULL");
        }
        // `created_at` is epoch milliseconds.
        let since_ms = since.filter(|_| has("created_at")).map(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64)
        });
        if since_ms.is_some() {
            sql.push_str(" AND created_at >= ?2");
        }
        sql.push_str(" LIMIT 1");
        let mut stmt = con.prepare(&sql)?;
        for d in &dirs {
            let found = match since_ms {
                Some(ms) => stmt.exists(rusqlite::params![d, ms])?,
                None => stmt.exists([d])?,
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    };
    read_only(db, query).unwrap_or(false)
}

/// What Bob's database says about the conversation `bob chat --resume
/// latest` continues in a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversation {
    pub id: String,
    /// When Bob last wrote the task, epoch milliseconds.
    pub updated_ms: Option<i64>,
    /// The context the last call sent, in tokens (`costs.contextTokens`).
    pub context_tokens: Option<u64>,
    /// The model Bob resolved for it (`env.model.id`, such as
    /// `premium-ide`); Bob picks it, there is no choosing one.
    pub model: Option<String>,
    /// That model's input window, as Bob's server gave it
    /// (`env.model.contextWindow`).
    pub context_window: Option<u64>,
}

/// The newest top-level task in `dir` that has run (its `costs` set), from
/// Bob's database at `db`. `None` when there is none, or no database.
pub fn conversation(db: &Path, dir: &Path) -> Option<Conversation> {
    if db.as_os_str().is_empty() || !db.is_file() {
        return None;
    }
    let mut dirs = vec![dir.to_string_lossy().into_owned()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        let real = real.to_string_lossy().into_owned();
        if real != dirs[0] {
            dirs.push(real);
        }
    }
    type Row = (String, Option<i64>, Option<String>, Option<String>);
    let query = |con: &rusqlite::Connection| -> Result<Option<Row>, rusqlite::Error> {
        let cols = columns(con)?;
        let has = |c: &str| cols.iter().any(|x| x == c);
        let Some(in_dir) = in_dir(&has).filter(|_| has("id") && has("costs")) else {
            return Ok(None);
        };
        let updated = if has("updated_at") {
            "updated_at"
        } else {
            "NULL"
        };
        let env = if has("env") { "env" } else { "NULL" };
        let mut sql = format!(
            "SELECT CAST(id AS TEXT), {updated}, {env}, costs FROM tasks
             WHERE {in_dir} AND costs IS NOT NULL"
        );
        if has("task_type") {
            sql.push_str(" AND (task_type IS NULL OR task_type = 'normal')");
        }
        if has("parent_id") {
            sql.push_str(" AND parent_id IS NULL");
        }
        sql.push_str(&format!(" ORDER BY {updated} DESC, rowid DESC LIMIT 1"));
        let mut stmt = con.prepare(&sql)?;
        let mut best: Option<Row> = None;
        for d in &dirs {
            let row = stmt
                .query_row([d], |r| {
                    let text = |i: usize| -> rusqlite::Result<Option<String>> {
                        Ok(match r.get_ref(i)? {
                            rusqlite::types::ValueRef::Text(t) => {
                                Some(String::from_utf8_lossy(t).into_owned())
                            }
                            _ => None,
                        })
                    };
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        text(2)?,
                        text(3)?,
                    ))
                })
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })?;
            if let Some(row) = row {
                if best.as_ref().is_none_or(|b| row.1 > b.1) {
                    best = Some(row);
                }
            }
        }
        Ok(best)
    };
    let (id, updated_ms, env, costs) = read_only(db, query).ok().flatten()?;
    let json = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let (env, costs) = (json(env), json(costs));
    let model = env.as_ref().map(|e| &e["model"]);
    Some(Conversation {
        id,
        updated_ms,
        context_tokens: costs
            .as_ref()
            .and_then(|c| c.get("contextTokens"))
            .and_then(Value::as_u64)
            .filter(|n| *n > 0),
        model: model
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .map(str::to_string),
        context_window: model
            .and_then(|m| m.get("contextWindow"))
            .and_then(Value::as_u64)
            .filter(|n| *n > 0),
    })
}

/// One row of Bob's `messages` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskMessage {
    /// Where the message stands in the conversation: the time Bob added it
    /// (`data._meta.timestamp`, epoch milliseconds), else the row's
    /// `created_at`. Not the `rowid`: at a turn's end Bob may delete a
    /// task's messages and write them all again (its store's
    /// `deleteMessages` + `upsertMessage`), which gives every row a new
    /// `rowid` and `created_at` but keeps the message's own timestamp. Two
    /// messages can share one millisecond; their [`TaskMessage::id`]s tell
    /// them apart ([`BobCursor`]).
    pub seq: i64,
    /// Bob's id for the message, kept when Bob writes it again.
    pub id: String,
    /// When Bob wrote the row, epoch milliseconds.
    pub created_ms: Option<i64>,
    /// The message, a JSON object.
    pub data: String,
}

/// Where a read of Bob's messages stopped: the last position read and the
/// ids of the messages read at it, so a message sharing that millisecond
/// that Bob writes later is still read, and none is read twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BobCursor {
    pub position: i64,
    pub seen: Vec<String>,
}

impl BobCursor {
    /// The cursor after reading `rows` (as [`task_messages`] returns them)
    /// from this one.
    pub fn after(&self, rows: &[TaskMessage]) -> BobCursor {
        let Some(last) = rows.last().map(|m| m.seq) else {
            return self.clone();
        };
        let mut seen: Vec<String> = if last == self.position {
            self.seen.clone()
        } else {
            Vec::new()
        };
        seen.extend(rows.iter().filter(|m| m.seq == last).map(|m| m.id.clone()));
        BobCursor {
            position: last,
            seen,
        }
    }
}

/// A message's position ([`TaskMessage::seq`]) in SQL over `messages`.
const POSITION: &str = "COALESCE(CAST(json_extract(data, '$._meta.timestamp') AS INTEGER), \
                        CAST(created_at AS INTEGER), 0)";

/// The messages of Bob's top-level tasks in `dir` after `cursor`, oldest
/// first, at most `limit`. With `since`, only tasks created at or after it
/// count, so a reused worktree slot does not show an earlier occupant's
/// conversation. Read from Bob's database at `db`; an absent database, or
/// one without a `messages` table, reads as none.
pub fn task_messages(
    db: &Path,
    dir: &Path,
    since: Option<std::time::SystemTime>,
    cursor: &BobCursor,
    limit: usize,
) -> Result<Vec<TaskMessage>, String> {
    let sql = |tasks: &str| {
        format!(
            "SELECT {POSITION} AS pos, id, created_at, data FROM messages \
             WHERE task_id IN ({tasks}) AND {POSITION} >= ?3 ORDER BY pos, rowid LIMIT ?4"
        )
    };
    // Room for the messages already read at the cursor's position.
    let room = (limit + cursor.seen.len()) as i64;
    let mut out = messages_query(db, dir, since, &sql, cursor.position, room)?;
    out.retain(|m| m.seq > cursor.position || !cursor.seen.contains(&m.id));
    out.truncate(limit);
    Ok(out)
}

/// Where a read that counted rows up to `rowid` stopped, as a
/// [`BobCursor`]: the newest position among Bob's top-level tasks in `dir`
/// at or before that row, with the messages there read. `None` when there
/// is none.
pub fn cursor_at_row(
    db: &Path,
    dir: &Path,
    since: Option<std::time::SystemTime>,
    rowid: i64,
) -> Result<Option<BobCursor>, String> {
    let sql = |tasks: &str| {
        format!(
            "SELECT {POSITION} AS pos, id, created_at, data FROM messages \
             WHERE task_id IN ({tasks}) AND rowid <= ?3 ORDER BY pos DESC LIMIT ?4"
        )
    };
    let Some(position) = messages_query(db, dir, since, &sql, rowid, 1)?
        .iter()
        .map(|m| m.seq)
        .max()
    else {
        return Ok(None);
    };
    // Every message at that position up to the row was read.
    let sql = |tasks: &str| {
        format!(
            "SELECT {POSITION} AS pos, id, created_at, data FROM messages \
             WHERE task_id IN ({tasks}) AND rowid <= ?3 AND {POSITION} = {position} LIMIT ?4"
        )
    };
    let seen = messages_query(db, dir, since, &sql, rowid, i64::MAX)?
        .into_iter()
        .map(|m| m.id)
        .collect();
    Ok(Some(BobCursor { position, seen }))
}

/// Runs `sql` (given the subquery of `dir`'s top-level task ids, binding
/// `?1` dir, `?2` since, `?3` `bound`, `?4` `limit`) for each spelling of
/// `dir`, merged by position: up to `limit` rows per spelling.
fn messages_query(
    db: &Path,
    dir: &Path,
    since: Option<std::time::SystemTime>,
    sql: &dyn Fn(&str) -> String,
    bound: i64,
    limit: i64,
) -> Result<Vec<TaskMessage>, String> {
    if db.as_os_str().is_empty() || !db.is_file() {
        return Ok(Vec::new());
    }
    let mut dirs = vec![dir.to_string_lossy().into_owned()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        let real = real.to_string_lossy().into_owned();
        if real != dirs[0] {
            dirs.push(real);
        }
    }
    let since_ms = since.map(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    });
    let query = |con: &rusqlite::Connection| -> Result<Vec<TaskMessage>, rusqlite::Error> {
        let has_messages = con
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages'")?
            .exists([])?;
        let cols = columns(con)?;
        let has = |c: &str| cols.iter().any(|x| x == c);
        let Some(in_dir) = in_dir(&has).filter(|_| has_messages && has("id")) else {
            return Ok(Vec::new());
        };
        let mut tasks = format!("SELECT id FROM tasks WHERE {in_dir}");
        if has("task_type") {
            tasks.push_str(" AND (task_type IS NULL OR task_type = 'normal')");
        }
        if has("parent_id") {
            tasks.push_str(" AND parent_id IS NULL");
        }
        if has("created_at") {
            tasks.push_str(" AND (?2 IS NULL OR created_at >= ?2)");
        } else {
            tasks.push_str(" AND (?2 IS NULL OR 1)");
        }
        let mut stmt = con.prepare(&sql(&tasks))?;
        let mut out: Vec<(TaskMessage, String)> = Vec::new();
        for d in &dirs {
            let rows = stmt.query_map(rusqlite::params![d, since_ms, bound, limit], |r| {
                let created_ms = match r.get_ref(2)? {
                    rusqlite::types::ValueRef::Integer(i) => Some(i),
                    rusqlite::types::ValueRef::Real(f) => Some(f as i64),
                    _ => None,
                };
                let data = match r.get_ref(3)? {
                    rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                    _ => String::new(),
                };
                Ok(TaskMessage {
                    seq: r.get(0)?,
                    id: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    created_ms,
                    data,
                })
            })?;
            for row in rows {
                let row = row?;
                let key = row.id.clone();
                if !out.iter().any(|(_, k)| *k == key) {
                    out.push((row, key));
                }
            }
        }
        let mut out: Vec<TaskMessage> = out.into_iter().map(|(m, _)| m).collect();
        out.sort_by_key(|m| m.seq);
        Ok(out)
    };
    read_only(db, query).map_err(|e| match e {
        Ok(e) => format!("bob database not readable read-only: {e}"),
        Err(e) => e,
    })
}

/// The condition for a task run in the directory `?1`. Bob 2.x leaves
/// `directory` empty and names the workspace in `project_id` as
/// `file:<path>`; older versions fill `directory`.
pub fn in_dir(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    match (has("directory"), has("project_id")) {
        (true, true) => Some("(directory = ?1 OR project_id = 'file:' || ?1)"),
        (true, false) => Some("directory = ?1"),
        (false, true) => Some("project_id = 'file:' || ?1"),
        (false, false) => None,
    }
}

/// The `tasks` table's columns.
pub fn columns(con: &rusqlite::Connection) -> Result<Vec<String>, rusqlite::Error> {
    con.prepare("PRAGMA table_info(tasks)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect()
}

/// `query` run on `db` opened read-only, never writing beside it. The error
/// is the query's (`Ok`), or why the database changed under the read.
pub fn read_only<T>(
    db: &Path,
    query: impl Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, Result<rusqlite::Error, String>> {
    use rusqlite::{Connection, OpenFlags};
    let run = |immutable: bool| -> Result<T, rusqlite::Error> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let uri = format!(
            "file:{}?{}",
            percent_path(db),
            if immutable { "immutable=1" } else { "mode=ro" }
        );
        let con = Connection::open_with_flags(uri, flags)?;
        con.busy_timeout(Duration::from_secs(2))?;
        query(&con)
    };
    let wal = db.with_file_name(format!(
        "{}-wal",
        db.file_name().unwrap_or_default().to_string_lossy()
    ));
    match run(false) {
        Ok(v) => Ok(v),
        // A WAL database without its -wal file cannot open mode=ro without
        // creating -shm; every committed page is then in the main file, so
        // an immutable read is exact.
        Err(e) if !wal.exists() && is_wal(db) && !matches!(e, rusqlite::Error::InvalidQuery) => {
            let v = run(true).map_err(Ok)?;
            if wal.exists() {
                run(false).map_err(|e| Err(format!("bob database changed during the read: {e}")))
            } else {
                Ok(v)
            }
        }
        Err(e) => Err(Ok(e)),
    }
}

fn is_wal(db: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 20];
    std::fs::File::open(db)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header[..16] == b"SQLite format 3\0"
        && header[18] == 2
        && header[19] == 2
}

fn percent_path(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs.to_string_lossy()
        .bytes()
        .map(|b| match b {
            b'?' | b'#' | b'%' => format!("%{b:02X}"),
            b => (b as char).to_string(),
        })
        .collect()
}
