//! OpenCode's conversations, which it keeps in one SQLite database for every
//! session (`~/.local/share/opencode/opencode.db`), not in a log file.
//! Checked against OpenCode 2.6.7.
//!
//! Quark reads one session by its id, the one it named on the worker's
//! command line (`--session`): the database also holds the person's own
//! sessions and other workers', often in the same folder.
//!
//! `session_message` has a row per message, ordered by `seq`: `user`,
//! `assistant`, `shell` (a command the person ran with `!`), `compaction`,
//! `idle` (the turn ended), and bookkeeping. What an assistant message says
//! and does is in `session_part`, by `ordinal`: `text`, `reasoning` and
//! `tool`. OpenCode changes these rows in place while it works, and a
//! transcript only grows, so a piece is read once it will not change: text
//! when the model has written its whole reply, a tool call when its input is
//! whole, its result when it ended. A [`Cursor`] says what was already read.
//!
//! The database is only ever read, in one short transaction that waits
//! [`BUSY`] at most. OpenCode does not document its tables, so one that no
//! longer fits is an error for the caller to report.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    entry, str_at, tool_call, tool_entry, turn_end, CompactionInfo, CompactionTrigger,
    TranscriptEntry, TranscriptRole,
};

/// Longest wait for a lock on the database.
const BUSY: Duration = Duration::from_millis(200);

/// Most messages one [`read`] takes.
const MAX_MESSAGES: usize = 200;

/// A [`read`] that has this many entries takes no further message.
const MAX_ENTRIES: usize = 400;

/// OpenCode's database for the environment `var` reads: `OPENCODE_DB`, on
/// its own or inside the data folder, else `opencode.db` there.
pub fn db_path(var: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let var = |name: &str| var(name).filter(|v| !v.as_os_str().is_empty());
    let named = var("OPENCODE_DB");
    if let Some(db) = named.as_ref().filter(|p| p.is_absolute()) {
        return Some(db.clone());
    }
    let data = var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))?;
    let file = named.unwrap_or_else(|| "opencode.db".into());
    Some(data.join("opencode").join(file))
}

/// [`db_path`] for this process.
pub fn db_from_env() -> Option<PathBuf> {
    db_path(|name| std::env::var_os(name).map(PathBuf::from))
}

/// Where a read of a session stopped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// Every message with a lower `seq` was read whole.
    pub position: i64,
    /// What was read of the messages from there on: `<seq>` a message,
    /// `<seq>.<ordinal>` a part, with `r` its result, and `<seq>e` an error.
    pub seen: Vec<String>,
}

/// What [`read`] found after a cursor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Read {
    pub entries: Vec<TranscriptEntry>,
    pub cursor: Cursor,
}

/// The entries of `session` in the database `db` after `cursor`, oldest
/// first. A session OpenCode has not created yet has none. With `ended`,
/// nothing writes to the session any more, so all of it is read.
/// The error says why the database cannot be read, never what it holds.
pub fn read(db: &Path, session: &str, cursor: &Cursor, ended: bool) -> Result<Read, String> {
    if !db.is_file() {
        return Err("there is no OpenCode database".into());
    }
    let rows = crate::sqlite::read_only(db, BUSY, |con| load(con, session, cursor.position))
        .map_err(|e| e.map_or_else(|e| e, |e| e.to_string()))?;
    entries(&rows, cursor, ended)
}

struct Message {
    id: String,
    seq: i64,
    kind: String,
    created_ms: i64,
    data: String,
    parts: Vec<Part>,
}

struct Part {
    ordinal: i64,
    created_ms: i64,
    data: String,
}

struct Rows {
    /// The folder the session was started in.
    cwd: Option<String>,
    messages: Vec<Message>,
}

fn load(con: &Connection, session: &str, from: i64) -> Result<Rows, rusqlite::Error> {
    // One transaction, so messages and their parts are of the same moment.
    let tx = con.unchecked_transaction()?;
    let cwd = tx
        .prepare("SELECT directory FROM session_v2 WHERE id = ?1")?
        .query_map([session], |r| r.get(0))?
        .next()
        .transpose()?;
    let mut messages = tx
        .prepare(
            "SELECT id, seq, type, time_created, data FROM session_message
             WHERE session_id = ?1 AND seq >= ?2 ORDER BY seq LIMIT ?3",
        )?
        .query_map(rusqlite::params![session, from, MAX_MESSAGES as i64], |r| {
            Ok(Message {
                id: r.get(0)?,
                seq: r.get(1)?,
                kind: r.get(2)?,
                created_ms: r.get(3)?,
                data: r.get(4)?,
                parts: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut parts = tx.prepare(
        "SELECT ordinal, time_created, data FROM session_part
         WHERE message_id = ?1 AND session_id = ?2 ORDER BY ordinal",
    )?;
    for m in messages.iter_mut().filter(|m| m.kind == "assistant") {
        m.parts = parts
            .query_map([m.id.as_str(), session], |r| {
                Ok(Part {
                    ordinal: r.get(0)?,
                    created_ms: r.get(1)?,
                    data: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
    }
    Ok(Rows { cwd, messages })
}

fn entries(rows: &Rows, cursor: &Cursor, ended: bool) -> Result<Read, String> {
    let mut out = Reading {
        seen: cursor.seen.clone(),
        entries: Vec::new(),
        cwd: rows.cwd.as_deref(),
    };
    // OpenCode starts no reply, and ends no turn, before the message in
    // front of it is over. One left open by a crash is over too.
    let last_step = rows
        .messages
        .iter()
        .rposition(|m| matches!(m.kind.as_str(), "assistant" | "idle"));
    let mut next = cursor.position;
    let mut open = None;
    for (i, m) in rows.messages.iter().enumerate() {
        if out.entries.len() >= MAX_ENTRIES {
            break;
        }
        let over = ended || last_step.is_some_and(|l| i < l);
        if !out.message(m, over)? && open.is_none() {
            open = Some(m.seq);
        }
        next = m.seq + 1;
    }
    let position = open.unwrap_or(next);
    let mut seen = out.seen;
    seen.retain(|k| seq_of(k).is_some_and(|s| s >= position));
    Ok(Read {
        entries: out.entries,
        cursor: Cursor { position, seen },
    })
}

/// The message a [`Cursor::seen`] key is about.
fn seq_of(key: &str) -> Option<i64> {
    key.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

struct Reading<'a> {
    seen: Vec<String>,
    entries: Vec<TranscriptEntry>,
    cwd: Option<&'a str>,
}

impl Reading<'_> {
    /// Adds `entries` unless `key` was read before.
    fn add(&mut self, key: String, entries: impl IntoIterator<Item = TranscriptEntry>) {
        if !self.seen.contains(&key) {
            self.seen.push(key);
            self.entries.extend(entries);
        }
    }

    /// Reads what will not change any more of `m`, and says whether that is
    /// all of it. `over`: OpenCode has moved on from the message.
    fn message(&mut self, m: &Message, over: bool) -> Result<bool, String> {
        let v = object(&m.data)?;
        let at = rfc3339(Some(m.created_ms));
        let ts = at.as_deref();
        let key = m.seq.to_string();
        match m.kind.as_str() {
            "user" => {
                let text = str_at(&v, "text").ok_or(CHANGED)?;
                self.add(key, entry(TranscriptRole::User, text, ts));
            }
            "assistant" => return self.assistant(m, &v, over),
            "shell" => {
                let input = serde_json::json!({ "command": str_at(&v, "command") });
                let id = Some(m.id.as_str());
                let call = tool_call(Some(&input), Some("shell"), id, ts, self.cwd);
                self.add(key, [call]);
                if str_at(&v, "status") == Some("running") {
                    return Ok(over);
                }
                let text = v.pointer("/output/output").and_then(Value::as_str);
                let result = tool_entry(
                    TranscriptRole::ToolResult,
                    text.unwrap_or_default(),
                    Some("shell"),
                    id,
                    v.get("exit").is_some_and(|e| e.as_f64() != Some(0.0)),
                    rfc3339(ms(&v, "completed")).as_deref().or(ts),
                );
                self.add(format!("{}r", m.seq), [result]);
            }
            "compaction" => match str_at(&v, "status") {
                Some("running") => return Ok(over),
                Some("completed") => {
                    let info = CompactionInfo {
                        harness: "OpenCode".into(),
                        trigger: match str_at(&v, "reason") {
                            Some("auto") => Some(CompactionTrigger::Auto),
                            Some("manual") => Some(CompactionTrigger::Manual),
                            _ => None,
                        },
                        ..CompactionInfo::default()
                    };
                    let summary =
                        crate::compaction_summary(str_at(&v, "summary").unwrap_or_default(), ts);
                    let card = crate::compaction(info, ts);
                    self.add(key, std::iter::once(card).chain(summary));
                }
                _ => {}
            },
            "idle" => self.add(key, [turn_end(ts)]),
            // The system prompt, skills, switches of agent or model.
            _ => {}
        }
        Ok(true)
    }

    fn assistant(&mut self, m: &Message, v: &Value, over: bool) -> Result<bool, String> {
        let done = over || ms(v, "completed").is_some();
        // The model wrote its last word; tools may still run. Until then a
        // text can be empty or half there, even with the next part begun.
        let written = done || ms(v, "streamed").is_some();
        let mut all = done;
        for p in &m.parts {
            let part = object(&p.data)?;
            let at = rfc3339(Some(p.created_ms));
            let ts = at.as_deref();
            let key = format!("{}.{}", m.seq, p.ordinal);
            match str_at(&part, "type") {
                Some(kind @ ("text" | "reasoning")) => {
                    let text = str_at(&part, "text").ok_or(CHANGED)?;
                    let role = match kind {
                        "text" => TranscriptRole::Assistant,
                        _ => TranscriptRole::Thinking,
                    };
                    // What follows waits too, to stay in order.
                    if !written {
                        return Ok(false);
                    }
                    self.add(key, entry(role, text, ts));
                }
                Some("tool") => all &= self.tool(&part, key, ts, done)?,
                _ => {}
            }
        }
        // Stopping it is the person's doing, not an error to show.
        let error = v
            .get("error")
            .filter(|e| done && str_at(e, "type") != Some("aborted"))
            .and_then(|e| str_at(e, "message"));
        if let Some(text) = error {
            let at = rfc3339(ms(v, "completed").or(Some(m.created_ms)));
            let e = entry(TranscriptRole::Assistant, text, at.as_deref());
            self.add(
                format!("{}e", m.seq),
                e.map(|e| TranscriptEntry {
                    is_error: true,
                    ..e
                }),
            );
        }
        Ok(all)
    }

    /// Reads a tool call, and its result once it has one. Whether nothing
    /// more of it can come: `done` says its message is over.
    fn tool(
        &mut self,
        part: &Value,
        key: String,
        ts: Option<&str>,
        done: bool,
    ) -> Result<bool, String> {
        let state = part.get("state").ok_or(CHANGED)?;
        let status = str_at(state, "status").ok_or(CHANGED)?;
        let (name, id) = (str_at(part, "name"), str_at(part, "id"));
        // Its input is still being written.
        if status == "streaming" {
            return Ok(done);
        }
        let result = format!("{key}r");
        let call = tool_call(state.get("input"), name, id, ts, self.cwd);
        self.add(key, [call]);
        if status == "running" {
            return Ok(done);
        }
        let mut text = crate::text_of(state.get("content").unwrap_or(&Value::Null));
        if let Some(error) = state.get("error").and_then(|e| str_at(e, "message")) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(error);
        }
        let exit = state.pointer("/metadata/exit").and_then(Value::as_i64);
        let ended = rfc3339(ms(part, "completed"));
        let entry = tool_entry(
            TranscriptRole::ToolResult,
            &text,
            name,
            id,
            status == "error" || exit.is_some_and(|c| c != 0),
            ended.as_deref().or(ts),
        );
        self.add(result, [entry]);
        Ok(true)
    }
}

const CHANGED: &str = "its messages are not in the form Quark knows";

fn object(data: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(data)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| CHANGED.to_string())
}

/// `time.<name>`, epoch milliseconds.
fn ms(v: &Value, name: &str) -> Option<i64> {
    let t = v.get("time")?.get(name)?;
    t.as_i64().or_else(|| t.as_f64().map(|f| f as i64))
}

fn rfc3339(ms: Option<i64>) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms?) * 1_000_000)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

#[cfg(test)]
mod tests {
    use quark_systems::ToolKind;
    use serde_json::json;

    use super::*;

    /// The tables as OpenCode 2.6.7 creates them, less what Quark leaves
    /// alone.
    const SCHEMA: &str = "PRAGMA journal_mode = WAL;
        CREATE TABLE session_v2 (id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
          directory text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL);
        CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL,
          type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL,
          time_updated integer NOT NULL, data text NOT NULL);
        CREATE UNIQUE INDEX session_message_session_seq_idx ON session_message (session_id, seq);
        CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL,
          ordinal integer NOT NULL, type text NOT NULL, call_id text,
          time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL,
          CONSTRAINT session_part_pk PRIMARY KEY(message_id, ordinal));";

    const T0: i64 = 1_798_260_464_000;

    struct OpenCode {
        dir: tempfile::TempDir,
        con: Connection,
    }

    impl OpenCode {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let con = Connection::open(dir.path().join("opencode.db")).unwrap();
            con.execute_batch(SCHEMA).unwrap();
            Self { dir, con }
        }

        fn db(&self) -> PathBuf {
            self.dir.path().join("opencode.db")
        }

        fn session(&self, id: &str, folder: &str) {
            self.con
                .execute(
                    "INSERT INTO session_v2 VALUES (?1, 'p', NULL, ?2, ?3, ?3)",
                    rusqlite::params![id, folder, T0],
                )
                .unwrap();
        }

        /// Writes a message, or changes it in place as OpenCode does.
        fn message(&self, session: &str, seq: i64, kind: &str, data: Value) {
            self.con
                .execute(
                    "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)
                     ON CONFLICT (id) DO UPDATE SET data = excluded.data",
                    rusqlite::params![
                        format!("msg_{session}_{seq}"),
                        session,
                        kind,
                        seq,
                        T0 + seq * 1000,
                        data.to_string()
                    ],
                )
                .unwrap();
        }

        fn part(&self, session: &str, seq: i64, ordinal: i64, data: Value) {
            self.con
                .execute(
                    "INSERT INTO session_part VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5, ?6)
                     ON CONFLICT (message_id, ordinal) DO UPDATE SET data = excluded.data",
                    rusqlite::params![
                        format!("msg_{session}_{seq}"),
                        session,
                        ordinal,
                        data["type"].as_str().unwrap(),
                        T0 + seq * 1000 + ordinal,
                        data.to_string()
                    ],
                )
                .unwrap();
        }

        fn read(&self, session: &str, cursor: &mut Cursor) -> Vec<String> {
            let r = read(&self.db(), session, cursor, false).unwrap();
            *cursor = r.cursor;
            lines(&r.entries)
        }
    }

    fn lines(entries: &[TranscriptEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| {
                let role = serde_json::to_value(e.role).unwrap();
                let role = role.as_str().unwrap();
                match (&e.tool, e.turn_end) {
                    (_, true) => "turn end".to_string(),
                    (Some(t), _) => format!("{role}: {}", t.title),
                    _ => format!("{role}: {}", e.text),
                }
            })
            .collect()
    }

    fn shell(status: &str, command: &str, more: Value) -> Value {
        let mut state = json!({"status": status, "input": {"command": command}, "metadata": {}});
        for (k, v) in more.as_object().unwrap() {
            state[k] = v.clone();
        }
        json!({"type": "tool", "id": format!("call {command}"), "name": "shell", "state": state,
            "time": {"created": T0, "completed": T0 + 5000}})
    }

    fn printed(text: &str, exit: i64) -> Value {
        json!({"content": [{"type": "text", "text": text}], "metadata": {"exit": exit}})
    }

    #[test]
    fn a_turn_is_read_as_it_settles_and_only_once() {
        let o = OpenCode::new();
        let (s, mut c) = ("ses_1", Cursor::default());
        // OpenCode has not created the session yet.
        assert!(o.read(s, &mut c).is_empty());
        o.session(s, "/w/t1");
        o.message(s, 4, "user", json!({"text": "Fix the test"}));
        assert_eq!(o.read(s, &mut c), ["user: Fix the test"]);

        // The reply streams: a part is empty, then changes in place.
        o.message(s, 5, "assistant", json!({"time": {"created": T0}}));
        // The next can begin before the one in front of it is there.
        o.part(s, 5, 0, json!({"type": "reasoning", "text": ""}));
        o.part(s, 5, 1, json!({"type": "text", "text": ""}));
        assert!(o.read(s, &mut c).is_empty());
        o.part(s, 5, 0, json!({"type": "reasoning", "text": "Hm."}));
        o.part(s, 5, 1, json!({"type": "text", "text": "Two "}));
        assert!(o.read(s, &mut c).is_empty());
        o.part(s, 5, 1, json!({"type": "text", "text": "Two at once."}));
        o.part(
            s,
            5,
            2,
            json!({"type": "tool", "id": "a", "name": "shell",
                "state": {"status": "streaming", "input": "{\"comm"}}),
        );
        assert!(o.read(s, &mut c).is_empty());
        let written = json!({"created": T0, "streamed": T0});
        o.message(s, 5, "assistant", json!({ "time": written }));
        assert_eq!(
            o.read(s, &mut c),
            ["thinking: Hm.", "assistant: Two at once."]
        );
        o.part(s, 5, 2, shell("running", "make slow", json!({})));
        o.part(s, 5, 3, shell("running", "make fast", json!({})));
        assert_eq!(
            o.read(s, &mut c),
            ["tool_call: Run make slow", "tool_call: Run make fast"]
        );
        // The second one ends first.
        o.part(s, 5, 3, shell("completed", "make fast", printed("ok", 0)));
        assert_eq!(o.read(s, &mut c), ["tool_result: ok"]);
        assert!(o.read(s, &mut c).is_empty());
        o.part(s, 5, 2, shell("completed", "make slow", printed("no", 2)));
        let done = json!({"created": T0, "streamed": T0, "completed": T0 + 6000});
        o.message(s, 5, "assistant", json!({"time": done}));
        o.message(s, 9, "assistant", json!({"time": done}));
        o.part(s, 9, 0, json!({"type": "text", "text": "All done."}));
        o.message(s, 12, "idle", json!({"outcome": "succeeded"}));
        assert_eq!(
            o.read(s, &mut c),
            ["tool_result: no", "assistant: All done.", "turn end"]
        );
        assert_eq!(
            c,
            Cursor {
                position: 13,
                seen: vec![]
            }
        );
        assert!(o.read(s, &mut c).is_empty());

        // From the start it reads the same, in the conversation's order.
        let r = read(&o.db(), s, &Cursor::default(), false).unwrap();
        assert_eq!(r.entries.len(), 9);
        let failed: Vec<_> = r.entries.iter().filter(|e| e.is_error).collect();
        assert_eq!(lines(&[failed[0].clone()]), ["tool_result: no"]);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].tool_call_id.as_deref(), Some("call make slow"));
        assert_eq!(failed[0].ts.as_deref(), Some("2026-12-26T04:47:49Z"));
    }

    #[test]
    fn only_the_named_session_is_read() {
        let o = OpenCode::new();
        // The person's own, and two workers', in one folder.
        for s in ["ses_mine", "ses_1", "ses_2"] {
            o.session(s, "/w/t1");
            o.message(s, 1, "user", json!({"text": format!("for {s}")}));
            o.message(s, 2, "assistant", json!({"time": {"completed": T0}}));
            o.part(s, 2, 0, json!({"type": "text", "text": format!("by {s}")}));
        }
        for s in ["ses_1", "ses_2"] {
            let want = [format!("user: for {s}"), format!("assistant: by {s}")];
            assert_eq!(o.read(s, &mut Cursor::default()), want);
        }
        assert!(o.read("ses_quarkg", &mut Cursor::default()).is_empty());
    }

    #[test]
    fn a_step_left_open_by_a_crash_holds_nothing_back() {
        let o = OpenCode::new();
        let (s, mut c) = ("ses_1", Cursor::default());
        o.session(s, "/w/t1");
        o.message(s, 1, "assistant", json!({"time": {"created": T0}}));
        o.part(s, 1, 0, shell("running", "make", json!({})));
        o.part(s, 1, 1, json!({"type": "text", "text": "Half a"}));
        assert_eq!(o.read(s, &mut c), ["tool_call: Run make"]);
        // Nothing will write to it again.
        let rest = read(&o.db(), s, &c, true).unwrap();
        assert_eq!(lines(&rest.entries), ["assistant: Half a"]);
        assert_eq!(rest.cursor.position, 2);
        // Or OpenCode went on to the next one.
        o.message(s, 2, "assistant", json!({"time": {"created": T0}}));
        assert_eq!(o.read(s, &mut c), ["assistant: Half a"]);
        assert_eq!(c.position, 2);
    }

    #[test]
    fn a_long_session_is_read_over_several_calls() {
        let o = OpenCode::new();
        let (s, mut c) = ("ses_1", Cursor::default());
        o.session(s, "/w/t1");
        let n = MAX_MESSAGES as i64 + 50;
        for seq in 0..n {
            o.message(s, seq, "user", json!({"text": seq.to_string()}));
        }
        let mut got = o.read(s, &mut c);
        assert_eq!(got.len(), MAX_MESSAGES);
        got.extend(o.read(s, &mut c));
        let want: Vec<_> = (0..n).map(|i| format!("user: {i}")).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn errors_compactions_and_the_persons_commands_are_shown() {
        let o = OpenCode::new();
        let (s, mut c) = ("ses_1", Cursor::default());
        o.session(s, "/w/t1");
        let failed = |kind: &str, message: &str| json!({"time": {"completed": T0}, "finish": "error", "error": {"type": kind, "message": message}});
        o.message(s, 1, "assistant", failed("provider.auth", "No key"));
        o.message(s, 2, "assistant", failed("aborted", "Step interrupted"));
        o.message(
            s,
            3,
            "compaction",
            json!({"status": "running", "reason": "auto", "summary": ""}),
        );
        assert_eq!(o.read(s, &mut c), ["assistant: No key"]);
        o.message(
            s,
            3,
            "compaction",
            json!({"status": "completed", "reason": "auto", "summary": "## Goal"}),
        );
        o.message(s, 4, "system", json!({"text": "You are OpenCode"}));
        o.message(s, 5, "shell", json!({"command": "ls", "status": "running"}));
        assert_eq!(
            o.read(s, &mut c),
            [
                "compaction: OpenCode compacted the conversation on its own",
                "compaction_summary: ## Goal",
                "tool_call: List"
            ]
        );
        o.message(
            s,
            5,
            "shell",
            json!({"command": "ls", "status": "exited", "exit": 0, "output": {"output": "src\n"}}),
        );
        assert_eq!(o.read(s, &mut c), ["tool_result: src"]);
        assert_eq!(c.position, 6);
    }

    #[test]
    fn opencodes_tools_read_like_other_harnesses() {
        let o = OpenCode::new();
        let s = "ses_1";
        o.session(s, "/w/t1");
        o.message(s, 1, "assistant", json!({"time": {"completed": T0}}));
        let tool = |name: &str, input: Value| json!({"type": "tool", "id": name, "name": name, "state": {"status": "error", "input": input, "error": {"message": "denied"}}});
        let edit = json!({"path": "/w/t1/src/a.rs", "oldString": "a", "newString": "b"});
        o.part(s, 1, 0, tool("edit", edit));
        o.part(
            s,
            1,
            1,
            tool(
                "subagent",
                json!({"agent": "explore", "description": "Find callers", "prompt": "…"}),
            ),
        );
        let r = read(&o.db(), s, &Cursor::default(), false).unwrap().entries;
        let edit = r[0].tool.as_ref().unwrap();
        assert_eq!(
            (edit.kind, edit.title.as_str()),
            (ToolKind::Edit, "Edit src/a.rs")
        );
        assert_eq!((edit.additions, edit.deletions), (Some(1), Some(1)));
        assert_eq!((r[1].text.as_str(), r[1].is_error), ("denied", true));
        assert_eq!(r[2].tool.as_ref().unwrap().title, "Agent: Find callers");
    }

    #[test]
    fn a_database_that_cannot_be_read_says_why_and_is_left_alone() {
        let missing = tempfile::tempdir().unwrap();
        let db = missing.path().join("opencode.db");
        let start = Cursor::default();
        assert!(read(&db, "s", &start, false).is_err());
        assert!(!db.exists(), "reading must not create it");

        // Tables renamed, or messages in another form.
        let o = OpenCode::new();
        o.session("ses_1", "/w");
        o.message("ses_1", 1, "user", json!({"body": "secret words"}));
        let e = read(&o.db(), "ses_1", &start, false).unwrap_err();
        assert!(!e.contains("secret"), "{e}");
        o.con
            .execute_batch("ALTER TABLE session_part RENAME TO session_piece")
            .unwrap();
        let e = read(&o.db(), "ses_1", &start, false).unwrap_err();
        assert!(e.contains("session_part"), "{e}");

        // Not a database at all.
        std::fs::write(&db, "not a database, but long enough to look at").unwrap();
        assert!(read(&db, "s", &start, false).is_err());
    }

    #[test]
    fn a_locked_database_is_given_up_on_soon() {
        let o = OpenCode::new();
        o.session("ses_1", "/w");
        o.con
            .execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE")
            .unwrap();
        let before = std::time::Instant::now();
        let e = read(&o.db(), "ses_1", &Cursor::default(), false).unwrap_err();
        assert!(e.contains("locked"), "{e}");
        assert!(before.elapsed() < Duration::from_secs(2));
        o.con.execute_batch("COMMIT").unwrap();
        assert!(read(&o.db(), "ses_1", &Cursor::default(), false).is_ok());
    }

    #[test]
    fn reading_neither_waits_for_a_writer_nor_changes_the_files() {
        let o = OpenCode::new();
        let s = "ses_1";
        o.session(s, "/w");
        o.message(s, 1, "user", json!({"text": "saved"}));
        let wal = o.dir.path().join("opencode.db-wal");
        let files = || (std::fs::read(o.db()).unwrap(), std::fs::read(&wal).unwrap());
        let before = files();
        assert_eq!(o.read(s, &mut Cursor::default()), ["user: saved"]);
        assert_eq!(files(), before, "no checkpoint, no write");

        o.con.execute_batch("BEGIN IMMEDIATE").unwrap();
        o.message(s, 2, "user", json!({"text": "not yet"}));
        assert_eq!(o.read(s, &mut Cursor::default()), ["user: saved"]);
        o.con.execute_batch("COMMIT").unwrap();

        // OpenCode exited: it folds the log into the database.
        let (db, dir) = (o.db(), o.dir);
        drop(o.con);
        assert!(!wal.exists());
        let r = read(&db, s, &Cursor::default(), false).unwrap();
        assert_eq!(lines(&r.entries), ["user: saved", "user: not yet"]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_database_is_where_opencode_puts_it() {
        let at = |vars: &[(&str, &str)]| {
            db_path(|name| {
                let v = vars.iter().find(|(k, _)| *k == name);
                v.map(|(_, v)| PathBuf::from(v))
            })
        };
        let home = ("HOME", "/home/a");
        let want = |p: &str| Some(PathBuf::from(p));
        assert_eq!(
            at(&[home]),
            want("/home/a/.local/share/opencode/opencode.db")
        );
        assert_eq!(
            at(&[home, ("XDG_DATA_HOME", "/d")]),
            want("/d/opencode/opencode.db")
        );
        assert_eq!(
            at(&[home, ("XDG_DATA_HOME", "/d"), ("OPENCODE_DB", "x.db")]),
            want("/d/opencode/x.db")
        );
        assert_eq!(at(&[home, ("OPENCODE_DB", "/x/y.db")]), want("/x/y.db"));
        assert_eq!(at(&[]), None);
    }
}
