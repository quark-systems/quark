//! Quark's tools and turn signals for an OpenCode worker.
//!
//! OpenCode takes neither an MCP server nor a plugin on its command line. It
//! does read one more configuration from a variable, on top of the person's
//! own files (checked with OpenCode 2.6.7: `opencode debug config
//! --standalone` lists them all). So a launch gets a configuration of its
//! own in the environment, and nothing is written to the worktree or the
//! person's config folders. It adds three things:
//!
//! - quarkd's worker MCP server, as `quark`. Its address holds the worker's
//!   token, so the configuration names the variable it is in;
//! - an `allow` rule for each of that server's tools, and no other rule: the
//!   person's rules decide everything else;
//! - the plugin `opencode_worker.ts`, which signals turns.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use quark_core::harness::HarnessManifest;
use serde_json::json;

use crate::prepare::WORKER_TOOLS;

/// The `[hooks] install` value of OpenCode.
const OPENCODE: &str = "opencode-plugin";
const PLUGIN: &str = include_str!("opencode_worker.ts");
/// OpenCode loads a folder, by the `server.ts` in it.
const PLUGIN_FILE: &str = "server.ts";
const CONFIG_FILE: &str = "opencode.json";

/// The configuration itself. OpenCode reads it after the person's and the
/// project's files.
pub const CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";
/// The path of a configuration file. OpenCode reads it between the
/// person's files and the project's, so a project can override it.
pub const FILE_ENV: &str = "OPENCODE_CONFIG";

/// Whether OpenCode is the harness `m` is for.
pub fn is_opencode(m: &HarnessManifest) -> bool {
    m.hooks.as_ref().is_some_and(|h| h.install == OPENCODE)
}

/// Whether each of the two variables carrying an OpenCode configuration
/// is set in the environment a worker's session starts with. Only the
/// whether, never a value: a value can hold API keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigPresence {
    pub content: bool,
    pub file: bool,
}

impl ConfigPresence {
    /// The variable names [`wire`] must treat as taken.
    pub fn inherited(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        if self.content {
            names.insert(CONTENT_ENV.into());
        }
        if self.file {
            names.insert(FILE_ENV.into());
        }
        names
    }
}

/// A `sh` script printing, for a session, whether each configuration
/// variable is set there: `content=1` or `0`, `file=1` or `0`. Run in a
/// session made exactly as a worker's, so what it reports is what the
/// worker inherits — a relay process's environment can differ from a
/// tmux session's. `${VAR+x}` is the presence test, as on this machine:
/// set to empty still counts as set.
pub fn config_probe_script() -> &'static str {
    "printf 'content=%s\\n' \"$([ -n \"${OPENCODE_CONFIG_CONTENT+x}\" ] && echo 1 || echo 0)\"; \
     printf 'file=%s\\n' \"$([ -n \"${OPENCODE_CONFIG+x}\" ] && echo 1 || echo 0)\""
}

/// The [`ConfigPresence`] of `probe`'s output, `None` when it does not
/// say both. No value is ever read from it.
pub fn parse_config_probe(output: &str) -> Option<ConfigPresence> {
    let mut got = ConfigPresence::default();
    let mut seen = [false, false];
    for line in output.lines() {
        // A tmux screen's first line carries repaint escapes before it.
        for (slot, name) in [(0, "content"), (1, "file")] {
            if let Some(v) = line.split(&format!("{name}=")).nth(1) {
                match v.split_whitespace().next().unwrap_or("") {
                    "1" => {
                        if slot == 0 {
                            got.content = true
                        } else {
                            got.file = true
                        }
                        seen[slot] = true;
                    }
                    "0" => seen[slot] = true,
                    _ => return None,
                }
            }
        }
    }
    seen.into_iter().all(|s| s).then_some(got)
}

/// The file Quark's plugin says in, inside the worker's tools folder, why
/// OpenCode has no Quark tools.
pub const PROBLEM_FILE: &str = "problem";

/// Whether OpenCode's database holds a session with exactly an id, as far
/// as it could be told. [`Unknown`](Self::Unknown) means the database
/// could not be read (locked, a different schema, a malformed id), so a
/// caller must not resume on a guess: a resume of a gone id would silently
/// create a new conversation under the old id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Present,
    Absent,
    #[default]
    Unknown,
}

/// Whether a session has a background job still running, as far as its
/// database could be told. [`Unknown`](Self::Unknown) means the `job`
/// table could not be read (no such table, a locked or unreadable
/// database): not proof that nothing runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundJobs {
    Running,
    None,
    #[default]
    Unknown,
}

/// Whether a worker's own `opencode serve --stdio` child is there.
/// `Unknown` means the process table could not be told (no pid, the
/// root process is unreadable, the scan failed): never taken as gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    Present,
    Gone,
    #[default]
    Unknown,
}

/// Whether `id` has a `job` row still `running` created at or after
/// `since_ms` (Unix milliseconds, the table's own clock): a shell command
/// OpenCode moved to the background, or a subagent job. Rows are keyed by
/// the session that started them (`session_id`) or the child session a
/// subagent runs in (`child_session_id`). A row alone proves nothing: a
/// command killed with its worker leaves one behind still saying
/// `running`, so only rows created at or after the current generation's
/// launch (`since_ms`) count, and a leftover from an earlier generation
/// does not. Read-only, like [`session_state`].
pub fn running_jobs(db: &Path, id: &str, since_ms: i64) -> BackgroundJobs {
    if !well_formed_session_id(id) {
        return BackgroundJobs::Unknown;
    }
    // A worker that has run has a database; a missing one means we
    // are looking in the wrong place, not that nothing runs.
    if !db.exists() {
        return BackgroundJobs::Unknown;
    }
    match read_only(db, |con| {
        let mut stmt = con.prepare(
            "SELECT 1 FROM job WHERE status = 'running' AND time_created >= ?1 \
             AND (session_id = ?2 OR child_session_id = ?2) LIMIT 1",
        )?;
        stmt.exists(rusqlite::params![since_ms, id])
    }) {
        Ok(true) => BackgroundJobs::Running,
        Ok(false) => BackgroundJobs::None,
        Err(_) => BackgroundJobs::Unknown,
    }
}

/// Whether a foreground tool of session `id` is still running: a
/// `session_part` whose data is a `tool` part with
/// `state.status == "running"`, created at or after `since_ms`
/// (the current generation's launch, so a part left over from a
/// crashed earlier generation does not count). A `question` part
/// waits for a person, not a command, and does not count. A tool
/// waiting on a permission request does not count either, but
/// that is the caller's call: Quark knows the open permission
/// requests itself, and this function does not guess at the
/// part's shape for them. Read-only; the filtering happens in
/// SQL, so a long session's parts are not loaded.
///
/// Observed in 2.6.7 (see `crates/quark-supervisor/tests/
/// opencode_jobs_e2e.rs`): a foreground `shell` command leaves a
/// `session_part` whose `state.status` is `running` while it
/// runs and `completed` afterwards, and no `job` row at all. A
/// shell waiting on a permission request still reads `running`
/// (with `executed` false), so this function counts it too;
/// the caller excludes it with Quark's own open-permission
/// knowledge, which this function does not guess at.
/// No `time.streamed` gate is applied: the caller's in-turn
/// guard — not the part's stream state — separates a live tool
/// from a leftover.
pub fn foreground_tool_running(db: &Path, id: &str, since_ms: i64) -> BackgroundJobs {
    if !well_formed_session_id(id) || !db.exists() {
        return BackgroundJobs::Unknown;
    }
    match read_only(db, |con| {
        let mut stmt = con.prepare(
            "SELECT 1 FROM session_part WHERE session_id = ?1 AND time_created >= ?2 \
             AND json_extract(data, '$.type') = 'tool' \
             AND json_extract(data, '$.name') IS NOT 'question' \
             AND json_extract(data, '$.state.status') = 'running' \
             LIMIT 1",
        )?;
        stmt.exists(rusqlite::params![id, since_ms])
    }) {
        Ok(true) => BackgroundJobs::Running,
        Ok(false) => BackgroundJobs::None,
        Err(_) => BackgroundJobs::Unknown,
    }
}

/// The first running job's kind and title, when the table can be
/// read. The title is the only human text the row carries; callers
/// redact and shorten it before it reaches an event or a message.
pub fn running_job_detail(db: &Path, id: &str, since_ms: i64) -> Option<(String, Option<String>)> {
    if !well_formed_session_id(id) || !db.exists() {
        return None;
    }
    read_only(db, |con| {
        let mut stmt = con.prepare(
            "SELECT kind, title FROM job WHERE status = 'running' AND time_created >= ?1 \
             AND (session_id = ?2 OR child_session_id = ?2) LIMIT 1",
        )?;
        let mut rows = stmt.query(rusqlite::params![since_ms, id])?;
        if let Some(row) = rows.next()? {
            Ok(Some((row.get(0)?, row.get(1)?)))
        } else {
            Ok(None)
        }
    })
    .ok()
    .flatten()
}

/// One process-table row: `(pid, ppid, argv)`.
pub type ProcRow = (u32, u32, Vec<String>);

/// `Present` when some descendant of `root` runs `opencode serve --stdio`;
/// `Gone` when `root` itself is in the table but no descendant does;
/// `Unknown` when `root` is not in the table, or a descendant looks
/// like a `serve --stdio` run under another executable name (a
/// wrapper or a renamed binary), which cannot be told apart from a
/// real server from its arguments alone.
pub fn server_state_from_procs(root: u32, procs: &[ProcRow]) -> ServerState {
    if !procs.iter().any(|(pid, _, _)| *pid == root) {
        return ServerState::Unknown;
    }
    let mut descendants: Vec<&Vec<String>> = Vec::new();
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        for (child, _ppid, argv) in procs.iter().filter(|(_, ppid, _)| *ppid == pid) {
            descendants.push(argv);
            stack.push(*child);
        }
    }
    if descendants.iter().any(|argv| {
        argv.first().is_some_and(|a| a.ends_with("opencode"))
            && argv.get(1).is_some_and(|a| a == "serve")
            && argv.iter().any(|a| a == "--stdio")
    }) {
        return ServerState::Present;
    }
    if descendants.iter().any(|argv| {
        !argv.first().is_some_and(|a| a.ends_with("opencode"))
            && argv.get(1).is_some_and(|a| a == "serve")
            && argv.iter().any(|a| a == "--stdio")
    }) {
        return ServerState::Unknown;
    }
    ServerState::Gone
}

/// Parse `ps -eo pid=,ppid=,command=` output: runs of whitespace
/// separate the columns (macOS pads them), and a line that cannot be
/// read is skipped instead of dropping the whole table. The command
/// text has no argument borders, so when `serve` is the first
/// argument and the text before it looks like an executable path
/// (it contains `/`, or is `opencode`), that whole text is one
/// argument: a path with a space in it, such as
/// `/Users/x/My Apps/opencode serve --stdio`, must not split into
/// `/Users/x/My` and `Apps/opencode`. Anything else is split on
/// whitespace as before.
pub fn parse_ps(text: &str) -> Vec<ProcRow> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else {
            continue;
        };
        // The command text, after the two numeric columns: take it
        // from the line itself, so the text before `serve` can be
        // recognised as one path.
        let mut rest = line;
        for _ in 0..2 {
            rest = match rest.trim_start().split_once(char::is_whitespace) {
                Some((_, after)) => after,
                None => "",
            };
        }
        let cmd = rest.trim();
        let argv = match split_serve(cmd) {
            Some((head, tail)) if head == "opencode" || head.contains('/') => {
                let mut argv = vec![head.to_string(), "serve".to_string()];
                argv.extend(tail.split_whitespace().map(str::to_string));
                argv
            }
            _ => cmd.split_whitespace().map(str::to_string).collect(),
        };
        out.push((pid, ppid, argv));
    }
    out
}

/// Split `cmd` at a whitespace-delimited `serve`: the text before it
/// (trimmed) and the text after it. `None` when `serve` is not a
/// whole word in `cmd`.
fn split_serve(cmd: &str) -> Option<(&str, &str)> {
    let mut from = 0;
    while let Some(rel) = cmd[from..].find("serve") {
        let start = from + rel;
        let before_ok = start == 0 || cmd.as_bytes()[start - 1].is_ascii_whitespace();
        let after = &cmd[start + "serve".len()..];
        let after_ok = after.is_empty() || after.as_bytes()[0].is_ascii_whitespace();
        if before_ok && after_ok {
            return Some((cmd[..start].trim_end(), after.trim_start()));
        }
        from = start + "serve".len();
    }
    None
}

#[cfg(target_os = "linux")]
fn scan_procs() -> Option<Vec<ProcRow>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `comm` may contain spaces/parens: fields after the last `)`.
        let Some(rest) = stat.rsplit_once(')') else {
            continue;
        };
        let Some(ppid) = rest
            .1
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
        else {
            continue;
        };
        let argv = std::fs::read(entry.path().join("cmdline"))
            .ok()
            .map(|b| {
                b.split(|x| *x == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.push((pid, ppid, argv));
    }
    Some(out)
}

/// All descendant session ids of `root` in `session_v2` (children,
/// grandchildren, ...), breadth-first, depth-bounded. `None` when the
/// database cannot be told. Read-only, like [`session_state`].
pub fn session_descendants(db: &Path, root: &str) -> Option<Vec<String>> {
    if !well_formed_session_id(root) || !db.exists() {
        return None;
    }
    let mut out = Vec::new();
    let mut frontier = vec![root.to_string()];
    for _depth in 0..8 {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for parent in &frontier {
            let kids = read_only(db, |con| {
                let mut stmt = con.prepare(
                    "SELECT id FROM session_v2 WHERE parent_id = ?1 ORDER BY time_created",
                )?;
                let rows = stmt
                    .query_map(rusqlite::params![parent], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .ok()?;
            for kid in kids {
                if !out.iter().any(|seen| seen == &kid) && kid != root {
                    next.push(kid.clone());
                    out.push(kid);
                }
            }
        }
        frontier = next;
    }
    Some(out)
}

#[cfg(target_os = "macos")]
fn scan_procs() -> Option<Vec<ProcRow>> {
    let out = std::process::Command::new("ps")
        .args(["-eo", "pid=,ppid=,command="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_ps(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn scan_procs() -> Option<Vec<ProcRow>> {
    None
}

/// This machine's process table, when it can be read.
pub fn procs() -> Option<Vec<ProcRow>> {
    scan_procs()
}

/// The [`ServerState`] of the worker screen process `root`, by its
/// descendant process table only: never a name pattern, never the
/// environment of any process.
pub fn server_state(root: u32) -> ServerState {
    scan_procs().map_or(ServerState::Unknown, |procs| {
        server_state_from_procs(root, &procs)
    })
}

/// How a session's claim says about another server running it.
/// `Unknown` means the database could not be told: never taken as
/// either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Claimed {
    /// Another server claimed the session after this worker's
    /// server was known gone (or after its last own turn started).
    Live,
    /// The claim is this worker's own, or no run is marked.
    NotLive,
    #[default]
    Unknown,
}

/// How far a claim may sit after this generation's last `busy`
/// signal and still be its own server's claim. Measured with a
/// real OpenCode 2.6.7 in a temporary home over five turns: the
/// busy hook arrived 9-12 ms after `time_busy` every time.
pub const CLAIM_BUSY_TOLERANCE_MS: i64 = 250;

/// Decide from the session's claim and suspended mark, shared by
/// the supervisor and the relay. `Live` only on a claim (with the
/// mark set) newer than `gone_since_ms` — the first moment this
/// server was known gone, in the claim's own clock — which this
/// worker's own server cannot produce. Otherwise a claim later
/// than the lower anchor `last_turn_ms` by more than
/// [`CLAIM_BUSY_TOLERANCE_MS`] is "cannot tell": it may be a
/// takeover in the gap between the last Present and the first
/// Gone check, or this worker's own next turn, whose busy hook
/// arrives after the claim. A claim at or before the anchor is
/// this worker's own, however many turns it had.
pub fn claimed(
    db: &Path,
    id: &str,
    gone_since_ms: Option<i64>,
    last_turn_ms: Option<i64>,
) -> (Claimed, Option<i64>) {
    if session_state(db, id) == SessionState::Absent {
        return (Claimed::NotLive, None);
    }
    let Some((claim, mark)) = claim_and_suspended(db, id) else {
        return (Claimed::Unknown, None);
    };
    if mark != SuspendedMark::Marked {
        return (Claimed::NotLive, Some(claim));
    }
    if gone_since_ms.is_some_and(|gone| claim > gone) {
        return (Claimed::Live, Some(claim));
    }
    if last_turn_ms.is_some_and(|busy| claim > busy + CLAIM_BUSY_TOLERANCE_MS) {
        return (Claimed::Unknown, Some(claim));
    }
    if gone_since_ms.is_none() && last_turn_ms.is_none() {
        // No anchor at all, but the mark is set: the claim may be
        // another server's. Cannot tell, not "not live".
        return (Claimed::Unknown, Some(claim));
    }
    (Claimed::NotLive, Some(claim))
}

/// Whether the session's suspended mark is still set, for a
/// worker already proven live elsewhere: set → still held,
/// cleared → recover. An unreadable database cannot tell.
/// Used when the proof is in the event log, so a restart of
/// quarkd forgets nothing.
pub fn claimed_by_mark(db: &Path, id: &str) -> Claimed {
    match claim_and_suspended(db, id) {
        Some((_, mark)) => {
            if mark == SuspendedMark::Marked {
                Claimed::Live
            } else {
                Claimed::NotLive
            }
        }
        None => {
            if session_state(db, id) == SessionState::Absent {
                Claimed::NotLive
            } else {
                Claimed::Unknown
            }
        }
    }
}

/// The session's last claim (`time_busy`) and suspended mark, read
/// together, or `None` when the session is not there or the database
/// cannot be told.
pub fn claim_and_suspended(db: &Path, id: &str) -> Option<(i64, SuspendedMark)> {
    if !well_formed_session_id(id) {
        return None;
    }
    read_only(db, |con| {
        let mut stmt =
            con.prepare("SELECT time_busy, time_suspended FROM session_v2 WHERE id = ?1")?;
        let mut rows = stmt.query(rusqlite::params![id])?;
        Ok(match rows.next()? {
            Some(row) => Some((
                row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                match row.get::<_, Option<i64>>(1)? {
                    Some(_) => SuspendedMark::Marked,
                    None => SuspendedMark::Unmarked,
                },
            )),
            None => None,
        })
    })
    .ok()
    .flatten()
}

/// How active a session tree (root plus descendants) is: the newest
/// `time_updated`/`time_busy` in the tree, and whether any session in
/// it has an open turn (`time_suspended` set). `None` when the
/// database cannot be told. A stale `running` job row or a mark that
/// never moves is not, by itself, activity: callers compare the
/// returned times with when they last looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeActivity {
    pub newest_ms: Option<i64>,
    pub any_open_turn: bool,
}

pub fn tree_activity(db: &Path, root: &str) -> Option<TreeActivity> {
    if !well_formed_session_id(root) || !db.exists() {
        return None;
    }
    let mut ids = vec![root.to_string()];
    // An unreadable children list is "cannot tell", not "no children".
    ids.extend(session_descendants(db, root)?);
    let mut newest: Option<i64> = None;
    let mut any_open_turn = false;
    for id in &ids {
        let (updated, busy, suspended) = read_only(db, |con| {
            let mut stmt = con.prepare(
                "SELECT time_updated, time_busy, time_suspended FROM session_v2 WHERE id = ?1",
            )?;
            let mut rows = stmt.query(rusqlite::params![id])?;
            match rows.next()? {
                Some(row) => Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                )),
                None => Ok((None, None, None)),
            }
        })
        .ok()?;
        for t in [updated, busy].into_iter().flatten() {
            newest = Some(newest.map_or(t, |n: i64| n.max(t)));
        }
        any_open_turn |= suspended.is_some();
    }
    Some(TreeActivity {
        newest_ms: newest,
        any_open_turn,
    })
}

/// [`TreeActivity`] for each of `roots` from one recursive query
/// limited to those trees. `None` when the database cannot be told.
pub fn tree_activity_many(db: &Path, roots: &[&str]) -> Option<Vec<(String, TreeActivity)>> {
    if !db.exists() || roots.iter().any(|r| !well_formed_session_id(r)) {
        return None;
    }
    if roots.is_empty() {
        return Some(Vec::new());
    }
    let placeholders: Vec<String> = (0..roots.len()).map(|i| format!("?{}", i + 1)).collect();
    let sql = format!(
        "WITH RECURSIVE tree(root_id, id, time_updated, time_busy, time_suspended) AS (\
         SELECT id, id, time_updated, time_busy, time_suspended FROM session_v2 \
         WHERE id IN ({}) \
         UNION \
         SELECT t.root_id, s.id, s.time_updated, s.time_busy, s.time_suspended \
         FROM session_v2 s JOIN tree t ON s.parent_id = t.id) \
         SELECT root_id, time_updated, time_busy, time_suspended FROM tree",
        placeholders.join(", ")
    );
    let values: Vec<rusqlite::types::Value> = roots
        .iter()
        .map(|r| rusqlite::types::Value::Text(r.to_string()))
        .collect();
    let rows = read_only(db, |con| {
        let mut stmt = con.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ));
        }
        Ok(out)
    })
    .ok()?;
    Some(
        roots
            .iter()
            .map(|root| {
                let mut newest: Option<i64> = None;
                let mut any_open_turn = false;
                for (root_id, updated, busy, suspended) in &rows {
                    if root_id != root {
                        continue;
                    }
                    for t in [*updated, *busy].into_iter().flatten() {
                        newest = Some(newest.map_or(t, |n| n.max(t)));
                    }
                    any_open_turn |= suspended.is_some();
                }
                (
                    root.to_string(),
                    TreeActivity {
                        newest_ms: newest,
                        any_open_turn,
                    },
                )
            })
            .collect(),
    )
}

/// The id of a session started in `directory` with an open turn
/// (`time_suspended` set) whose rows moved after `since_ms` (a
/// live session from an earlier task in a worktree about to be
/// handed to another one), or `None` when no such session exists
/// or the database cannot be told. A session that has just ended
/// and Quark's own settle move rows too: neither is live.
pub fn live_session_for_directory(db: &Path, directory: &Path, since_ms: i64) -> Option<String> {
    if !db.exists() {
        return None;
    }
    read_only(db, |con| {
        let mut stmt = con.prepare(
            "SELECT id FROM session_v2 WHERE directory = ?1 AND time_suspended IS NOT NULL \
             AND MAX(COALESCE(time_updated, 0), COALESCE(time_busy, 0)) > ?2 \
             ORDER BY time_updated DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(rusqlite::params![
            directory.to_string_lossy().as_ref(),
            since_ms
        ])?;
        match rows.next()? {
            Some(row) => Ok(row.get::<_, String>(0)?),
            None => Ok(String::new()),
        }
    })
    .ok()
    .filter(|id| !id.is_empty())
}

/// Whether `id` is the shape of an OpenCode session id Quark gives a
/// worker: `ses_` then letters, digits, `-` or `_`. Anything else (a path,
/// a query, whitespace, another harness's id) is not looked up.
pub fn well_formed_session_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("ses_") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 128
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether OpenCode's database at `db` holds a session with exactly `id`
/// (OpenCode 2.6.7: the `session_v2` table, keyed by id). Read-only, never
/// writing beside the database: `mode=ro`, or `immutable=1` when the WAL
/// file is gone (every committed page is then in the main file). A
/// `busy_timeout` of two seconds bounds a locked database. A missing
/// database is [`SessionState::Absent`]; a database that cannot be read is
/// [`SessionState::Unknown`], never a guess either way. The check is by
/// id alone: Quark chose the id, so no other worker's or the user's
/// session can carry it.
pub fn session_state(db: &Path, id: &str) -> SessionState {
    if !well_formed_session_id(id) {
        return SessionState::Unknown;
    }
    if !db.exists() {
        return SessionState::Absent;
    }
    match read_only(db, |con| {
        let mut stmt = con.prepare("SELECT 1 FROM session_v2 WHERE id = ?1 LIMIT 1")?;
        stmt.exists(rusqlite::params![id])
    }) {
        Ok(true) => SessionState::Present,
        Ok(false) => SessionState::Absent,
        Err(_) => SessionState::Unknown,
    }
}

/// [`session_state`], as a yes/no for a caller that only ever starts
/// fresh on anything but a proven [`SessionState::Present`].
pub fn session_exists(db: &Path, id: &str) -> bool {
    session_state(db, id) == SessionState::Present
}

/// Whether a session carries OpenCode's suspended mark
/// (`session_v2.time_suspended`, set while a session runs and only
/// cleared by a run that ends). A settle is only needed, and only
/// counts, when the mark is there and then gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SuspendedMark {
    Marked,
    Unmarked,
    #[default]
    Unknown,
}

/// The suspended mark of `id` in the database at `db`, read-only and
/// time-bounded as [`session_state`]. A session that is not there has
/// no mark.
pub fn suspended_mark(db: &Path, id: &str) -> SuspendedMark {
    if !well_formed_session_id(id) {
        return SuspendedMark::Unknown;
    }
    match read_only(db, |con| {
        let mut stmt = con.prepare("SELECT time_suspended FROM session_v2 WHERE id = ?1")?;
        let mut rows = stmt.query(rusqlite::params![id])?;
        Ok(match rows.next()? {
            Some(row) => row.get::<_, Option<i64>>(0)?,
            None => return Ok(None),
        })
    }) {
        Ok(Some(_)) => SuspendedMark::Marked,
        Ok(None) => SuspendedMark::Unmarked,
        Err(_) => SuspendedMark::Unknown,
    }
}

/// The folder `id` was started in, or `None` when it is not there or
/// the database cannot be read.
pub fn session_directory(db: &Path, id: &str) -> Option<PathBuf> {
    read_only(db, |con| {
        let mut stmt = con.prepare("SELECT directory FROM session_v2 WHERE id = ?1")?;
        Ok(stmt
            .query_row(rusqlite::params![id], |row| row.get::<_, String>(0))
            .ok()
            .map(PathBuf::from))
    })
    .ok()
    .flatten()
}

/// The provider id `id` runs on (`session_v2.model`, JSON with a
/// `providerID`), or `None` when it is not there or unreadable.
pub fn session_provider(db: &Path, id: &str) -> Option<String> {
    let model = read_only(db, |con| {
        let mut stmt = con.prepare("SELECT model FROM session_v2 WHERE id = ?1")?;
        Ok(stmt
            .query_row(rusqlite::params![id], |row| row.get::<_, Option<String>>(0))
            .ok()
            .flatten())
    })
    .ok()
    .flatten()?;
    serde_json::from_str::<serde_json::Value>(&model)
        .ok()
        .and_then(|v| {
            v.get("providerID")
                .and_then(|p| p.as_str().map(str::to_string))
        })
}

/// The last claim time of `id` (`session_v2.time_busy`, moved when a
/// server claims the session, including when another server resumes
/// it), or `None` when it is not there or unreadable.
pub fn session_claim_ms(db: &Path, id: &str) -> Option<i64> {
    read_only(db, |con| {
        let mut stmt = con.prepare("SELECT time_busy FROM session_v2 WHERE id = ?1")?;
        Ok(stmt
            .query_row(rusqlite::params![id], |row| row.get::<_, Option<i64>>(0))
            .ok()
            .flatten())
    })
    .ok()
    .flatten()
}

/// A session's model: provider, id, and variant when it has one
/// (such as `genesis/glimmer#xhigh`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionModel {
    pub provider: String,
    pub id: String,
    pub variant: Option<String>,
}

/// The model of `id`, or `None` when it is not there or unreadable.
pub fn session_model(db: &Path, id: &str) -> Option<SessionModel> {
    let model = read_only(db, |con| {
        let mut stmt = con.prepare("SELECT model FROM session_v2 WHERE id = ?1")?;
        Ok(stmt
            .query_row(rusqlite::params![id], |row| row.get::<_, Option<String>>(0))
            .ok()
            .flatten())
    })
    .ok()
    .flatten()?;
    let value = serde_json::from_str::<serde_json::Value>(&model).ok()?;
    Some(SessionModel {
        provider: value.get("providerID")?.as_str()?.to_string(),
        id: value.get("id")?.as_str()?.to_string(),
        variant: value
            .get("variant")
            .and_then(|v| v.as_str().map(str::to_string)),
    })
}

/// What a session's rows look like at one moment, for telling a live
/// session (its rows change) from a stopped one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionActivity {
    pub time_updated: i64,
    pub time_busy: Option<i64>,
    pub messages: i64,
}

pub fn session_activity(db: &Path, id: &str) -> Option<SessionActivity> {
    use rusqlite::OptionalExtension;
    read_only(db, |con| {
        let mut stmt = con.prepare(
            "SELECT time_updated, time_busy,
                    (SELECT COUNT(*) FROM session_message WHERE session_id = session_v2.id)
             FROM session_v2 WHERE id = ?1",
        )?;
        stmt.query_row(rusqlite::params![id], |row| {
            Ok(SessionActivity {
                time_updated: row.get(0)?,
                time_busy: row.get(1)?,
                messages: row.get(2)?,
            })
        })
        .optional()
    })
    .ok()
    .flatten()
}

/// Open `db` read-only (with the WAL/immutable fallback of
/// [`session_state`]) and run `f`, bounded by a two-second busy
/// timeout. Never writes beside the database.
fn read_only<T>(
    db: &Path,
    f: impl Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    if !db_is_readable_file(db) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let open = |immutable: bool| -> Result<rusqlite::Connection, rusqlite::Error> {
        let uri = format!(
            "file:{}?{}",
            percent_encode(db),
            if immutable { "immutable=1" } else { "mode=ro" }
        );
        let con = rusqlite::Connection::open_with_flags(
            uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )?;
        con.busy_timeout(std::time::Duration::from_secs(2))?;
        Ok(con)
    };
    match open(false).and_then(|con| f(&con)) {
        Ok(v) => Ok(v),
        Err(e) => {
            let wal = db.with_file_name(format!(
                "{}-wal",
                db.file_name().unwrap_or_default().to_string_lossy()
            ));
            if !wal.exists() && is_wal(db) {
                open(true).and_then(|con| f(&con))
            } else {
                Err(e)
            }
        }
    }
}

fn db_is_readable_file(db: &Path) -> bool {
    db.exists() && db.is_file()
}

fn percent_encode(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs.to_string_lossy()
        .bytes()
        .map(|b| match b {
            b'?' | b'#' | b'%' | 0x80.. => format!("%{b:02X}"),
            _ => (b as char).to_string(),
        })
        .collect()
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

/// What a launch adds: variables, and files to write before it starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wiring {
    pub env: BTreeMap<String, String>,
    pub files: Vec<(PathBuf, String)>,
}

/// The wiring for a worker of `m` whose tools folder is `dir`, or `None`
/// when `m` is not OpenCode. `env` is the launch's environment and
/// `inherited` names the variables it is added to: a variable the person
/// uses is theirs, so the other one carries Quark's configuration. With both
/// in use the worker starts without it, and the error says so.
pub fn wire(
    m: &HarnessManifest,
    dir: &Path,
    env: &BTreeMap<String, String>,
    inherited: &BTreeSet<String>,
    on_host: bool,
) -> Option<Result<Wiring, String>> {
    m.hooks.as_ref().filter(|h| h.install == OPENCODE)?;
    let taken = |name: &str| {
        inherited.contains(name)
            || env.contains_key(name)
            || env.contains_key(&format!("QUARK_SECRET_{name}"))
    };
    let mut files = vec![(dir.join(PLUGIN_FILE), PLUGIN.to_string())];
    let (name, value) = if !taken(CONTENT_ENV) {
        (
            CONTENT_ENV,
            config(dir, CONTENT_ENV, cfg!(feature = "allow-question-test")),
        )
    } else if !taken(FILE_ENV) {
        let file = dir.join(CONFIG_FILE);
        files.push((
            file.clone(),
            config(dir, FILE_ENV, cfg!(feature = "allow-question-test")),
        ));
        (FILE_ENV, file.to_string_lossy().into_owned())
    } else {
        // The variables live where the worker starts: on a worker host,
        // restarting Quark on its own machine changes nothing there.
        let fix = if on_host {
            "Unset one of them in the worker host's session environment, then start the worker again."
        } else {
            "Unset one of them in the environment Quark runs in, restart Quark, then start the worker again."
        };
        return Some(Err(format!(
            "Both {CONTENT_ENV} and {FILE_ENV} are set, so this worker has no Quark tools or \
             turn signals. Quark may not notice when it is busy or done. {fix}"
        )));
    };
    Some(Ok(Wiring {
        env: BTreeMap::from([(name.to_string(), value)]),
        files,
    }))
}

/// Quark's configuration, carried by `variable`. `allow_question`
/// leaves the question tool allowed; only `wire()` decides it, from
/// the `allow-question-test` feature (a dev-dependency of the
/// supervisor's tests, never on in a production build), so the unit
/// tests can check both values whatever features are on.
fn config(dir: &Path, variable: &str, allow_question: bool) -> String {
    let allow: Vec<_> = WORKER_TOOLS
        .iter()
        .map(|t| json!({"action": format!("quark_{t}"), "resource": "*", "effect": "allow"}))
        .collect();
    // The two built-in subagents (`explore`, `general`) run in child
    // sessions with the worker's token, so deny every Quark tool but the
    // read-only `recall` for them. Quark's configuration loads after the
    // person's and the project's, and agent rules append last, so this
    // deny wins over a rule there. Other subagents (custom, or a
    // subagent of a subagent) are kept out by the plugin, which knows
    // each session's parent.
    let deny: Vec<_> = WORKER_TOOLS
        .iter()
        .filter(|t| **t != "recall")
        .map(|t| json!({"action": format!("quark_{t}"), "resource": "*", "effect": "deny"}))
        .collect();
    let question_deny = json!({"action": "question", "resource": "*", "effect": "deny"});
    let agents = serde_json::Map::from_iter(
        ["explore", "general"]
            .into_iter()
            .map(|id| {
                (
                    id.to_string(),
                    json!({"permissions": deny.iter().cloned().chain(if allow_question { Vec::new() } else { vec![question_deny.clone()] }).collect::<Vec<_>>() }),
                )
            })
            .chain(if allow_question {
                Vec::new()
            } else {
                // The primary agents allow `question` themselves, and an
                // agent's rules load last, so the global deny below does
                // not reach them: deny it there too.
                ["build", "plan"]
                    .into_iter()
                    .map(|id| (id.to_string(), json!({"permissions": [question_deny.clone()]})))
                    .collect::<Vec<_>>()
            }),
    );
    // The `question` tool (OpenCode's menu) is denied for every worker
    // agent: a worker asks through Quark's `ask` instead. This config
    // loads after the person's and the project's, so its rule wins for
    // workers only; nothing is written to the person's files.
    let mut permissions = allow;
    if !allow_question {
        permissions.push(json!({"action": "question", "resource": "*", "effect": "deny"}));
    }
    json!({
        // No web search for a worker: first use would open a provider
        // form nobody can answer at the worker's screen, and the answer
        // would be stored for the person's whole OpenCode installation.
        "websearch": false,
        "mcp": {"servers": {"quark": {
            "type": "remote",
            "url": "{env:QUARK_MCP_URL}",
            "headers": {"Authorization": "{env:QUARK_WORKER_AUTHORIZATION}"},
            "oauth": false,
            // Tools of their own for the model, not functions for a script.
            "codemode": false,
        }}},
        "permissions": permissions,
        "agents": agents,
        "plugins": [{"package": dir, "options": {"variable": variable}}],
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;
    use serde_json::Value;

    const DIR: &str = "/state/p/t1/g1/tools";

    fn wired(env: &[(&str, &str)], inherited: &[&str]) -> Result<Wiring, String> {
        wired_on_host(env, inherited, false)
    }

    fn wired_on_host(
        env: &[(&str, &str)],
        inherited: &[&str],
        on_host: bool,
    ) -> Result<Wiring, String> {
        let reg = ManifestRegistry::builtin();
        let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        let inherited = inherited.iter().map(|k| k.to_string()).collect();
        let m = reg.get("opencode").unwrap();
        wire(m, Path::new(DIR), &env.collect(), &inherited, on_host).expect("OpenCode is wired")
    }

    fn check_config(text: &str, allow_question: bool) {
        let c: Value = serde_json::from_str(text).unwrap();
        // Only these keys: nothing here sets a model, a provider or an agent
        // (the `agents` entry only denies Quark's tools for the two built-in
        // subagents).
        let keys: Vec<&String> = c.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["agents", "mcp", "permissions", "plugins", "websearch"]
        );
        assert_eq!(c["websearch"], false);
        let agents = c["agents"].as_object().unwrap();
        // Allowed only when asked for: the primary agents carry no
        // deny then, and neither do the built-in subagents.
        if allow_question {
            assert_eq!(agents.keys().collect::<Vec<_>>(), ["explore", "general"]);
        } else {
            assert_eq!(
                agents.keys().collect::<Vec<_>>(),
                ["build", "explore", "general", "plan"]
            );
            for id in ["build", "plan"] {
                let rules = agents[id]["permissions"].as_array().unwrap();
                assert_eq!(rules.len(), 1);
                assert_eq!(rules[0]["action"], "question");
                assert_eq!(rules[0]["effect"], "deny");
            }
        }
        for id in ["explore", "general"] {
            let rules = agents[id]["permissions"].as_array().unwrap();
            // Every Quark tool but `recall`, plus the question deny
            // unless the test feature leaves the tool allowed.
            assert_eq!(
                rules.len(),
                WORKER_TOOLS.len() - 1 + (!allow_question) as usize
            );
            for rule in rules {
                assert_eq!(rule["effect"], "deny");
                assert_ne!(rule["action"], "quark_recall");
            }
            assert!(rules.iter().any(|r| r["action"] == "quark_done"));
            assert_eq!(
                rules.iter().any(|r| r["action"] == "question"),
                !allow_question
            );
        }
        let servers = c["mcp"]["servers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers["quark"]["url"], "{env:QUARK_MCP_URL}");
        assert_eq!(servers["quark"]["codemode"], false);
        assert_eq!(c["plugins"][0]["package"], DIR);
        // Each rule allows one of Quark's tools by its whole name, so a
        // person's server called `quark_x` gains nothing.
        let rules = c["permissions"].as_array().unwrap();
        if allow_question {
            assert_eq!(rules.len(), WORKER_TOOLS.len());
        } else {
            assert_eq!(rules.len(), WORKER_TOOLS.len() + 1);
            assert_eq!(rules.last().unwrap()["action"], "question");
            assert_eq!(rules.last().unwrap()["effect"], "deny");
        }
        for (rule, tool) in rules.iter().zip(WORKER_TOOLS) {
            assert_eq!(rule["action"], format!("quark_{tool}"));
            assert_eq!(rule["effect"], "allow");
        }
    }

    #[test]
    fn the_question_tool_is_denied_unless_allowed() {
        // Both values, whatever features this build has on: production
        // denies `question` globally and for every worker agent, and
        // only an explicit allow leaves it open.
        for allow in [false, true] {
            check_config(&config(Path::new(DIR), CONTENT_ENV, allow), allow);
        }
    }

    #[test]
    fn a_launch_gets_a_configuration_of_its_own() {
        let w = wired(&[("QUARK_MCP_URL", "http://q/mcp/t1/secret")], &[]).unwrap();
        assert_eq!(w.env.keys().collect::<Vec<_>>(), [CONTENT_ENV]);
        check_config(&w.env[CONTENT_ENV], cfg!(feature = "allow-question-test"));
        assert_eq!(w.files.len(), 1);
        assert_eq!(w.files[0].0, Path::new(DIR).join("server.ts"));
        assert!(w.files[0].1.contains("QUARK_HOOK_URL"));
        // The worker's token is in no file and no configuration.
        assert!(!format!("{w:?}").contains("secret"));
    }

    #[test]
    fn a_variable_the_person_uses_is_left_alone() {
        let theirs = [(CONTENT_ENV, r#"{"model":"a/b"}"#)];
        let secret = [("QUARK_SECRET_OPENCODE_CONFIG_CONTENT", "keychain:x")];
        for w in [
            wired(&[], &[CONTENT_ENV]),
            wired(&theirs, &[]),
            wired(&secret, &[]),
        ] {
            let w = w.unwrap();
            assert_eq!(w.env.keys().collect::<Vec<_>>(), [FILE_ENV]);
            let file = w
                .files
                .iter()
                .find(|(p, _)| w.env[FILE_ENV] == *p.to_string_lossy());
            check_config(
                &file.expect("the file is written").1,
                cfg!(feature = "allow-question-test"),
            );
        }
        // Using only the file variable does not get in the way.
        let w = wired(&[(FILE_ENV, "/home/u/oc.json")], &[]).unwrap();
        assert_eq!(w.env.keys().collect::<Vec<_>>(), [CONTENT_ENV]);

        let err = wired(&theirs, &[FILE_ENV]).unwrap_err();
        assert!(
            err.contains("Both OPENCODE_CONFIG_CONTENT and OPENCODE_CONFIG are set"),
            "{err}"
        );
        assert!(err.contains("may not notice"), "{err}");
        assert!(!err.contains("a/b"), "{err}");
    }

    fn make_db(dir: &Path, wal: bool) -> PathBuf {
        let db = dir.join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        if wal {
            con.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        }
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL); \
             INSERT INTO session_v2 VALUES ('ses_known', '/w/t1');",
        )
        .unwrap();
        drop(con);
        db
    }

    #[test]
    fn session_exists_reads_the_database_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path(), true);
        assert!(session_exists(&db, "ses_known"));
        assert!(!session_exists(&db, "ses_other"));
        assert!(!session_exists(&db, "ses_known ")); // exact id only
                                                     // Reading did not change the file's contents or leave a lock behind.
        assert!(session_exists(&db, "ses_known"));
        // A missing database and an unrelated file are "not there".
        assert!(!session_exists(&dir.path().join("absent.db"), "ses_known"));
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        assert!(!session_exists(&plain, "ses_known"));
        // Without the WAL file, an immutable read still finds the row.
        let _ = std::fs::remove_file(dir.path().join("opencode.db-wal"));
        assert!(session_exists(&db, "ses_known"));
        // A non-ASCII home (e.g. `josé`) must open too: its bytes are
        // percent-encoded, not turned into mojibake.
        let accented = dir.path().join("josé");
        std::fs::create_dir_all(&accented).unwrap();
        let accented_db = make_db(&accented, false);
        assert!(session_exists(&accented_db, "ses_known"));
    }

    #[test]
    fn session_state_tells_present_absent_and_unknown_apart() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path(), false);
        assert_eq!(session_state(&db, "ses_known"), SessionState::Present);
        assert_eq!(session_state(&db, "ses_other"), SessionState::Absent);
        // A missing database holds no session.
        assert_eq!(
            session_state(&dir.path().join("absent.db"), "ses_known"),
            SessionState::Absent
        );
        // A file that is not a database cannot be told, not "absent".
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        assert_eq!(session_state(&plain, "ses_known"), SessionState::Unknown);
        // A malformed id is not looked up at all.
        for id in [
            "", "ses", "ses_", "other_1", "ses_1/2", "ses_1?x", "ses_1 ", "ses_ü",
        ] {
            assert_eq!(session_state(&db, id), SessionState::Unknown, "{id:?}");
        }
        assert!(well_formed_session_id("ses_1"));
        assert!(well_formed_session_id(
            "ses_0123456789abcdef0123456789abcdef"
        ));
    }

    #[test]
    fn server_state_needs_a_serve_stdio_descendant() {
        let root: ProcRow = (
            1,
            0,
            vec!["opencode".into(), "mini".into(), "--standalone".into()],
        );
        let serve: ProcRow = (
            2,
            1,
            vec![
                "/x/opencode".into(),
                "serve".into(),
                "--stdio".into(),
                "--port".into(),
                "0".into(),
            ],
        );
        let other: ProcRow = (3, 1, vec!["sh".into()]);
        let unrelated: ProcRow = (4, 99, serve.2.clone());
        assert_eq!(
            server_state_from_procs(1, &[root.clone(), serve.clone()]),
            ServerState::Present
        );
        assert_eq!(
            server_state_from_procs(1, &[root.clone(), other]),
            ServerState::Gone
        );
        assert_eq!(
            server_state_from_procs(1, &[root, unrelated]),
            ServerState::Gone
        );
        // A missing root cannot be told, never "gone".
        assert_eq!(server_state_from_procs(1, &[]), ServerState::Unknown);
        assert_eq!(server_state_from_procs(1, &[serve]), ServerState::Unknown);
    }

    #[test]
    fn ps_output_parses_padded_columns_and_skips_bad_lines() {
        // macOS pads pid/ppid columns with spaces.
        let rows = parse_ps(
            "  100     1 opencode mini --standalone\n\
             101   100 /home/u/.opencode/bin/opencode serve --stdio --port 0\n\
             garbage line\n\
             103 102 sh -c echo hi\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, 100);
        assert_eq!(rows[0].1, 1);
        assert_eq!(rows[1].0, 101);
        assert_eq!(rows[1].1, 100);
        assert_eq!(
            rows[1].2,
            [
                "/home/u/.opencode/bin/opencode",
                "serve",
                "--stdio",
                "--port",
                "0"
            ]
        );
        assert_eq!(server_state_from_procs(100, &rows), ServerState::Present);
    }

    #[test]
    fn ps_output_with_a_space_in_the_server_path() {
        // macOS has no argument borders: the executable path with a
        // space in it must stay one argument, or a healthy server
        // looks gone.
        let rows = parse_ps(
            "  100     1 opencode mini --standalone\n\
             101   100 /Users/x/My Apps/opencode serve --stdio\n",
        );
        assert_eq!(rows[1].2, ["/Users/x/My Apps/opencode", "serve", "--stdio"]);
        assert_eq!(server_state_from_procs(100, &rows), ServerState::Present);
    }

    #[test]
    fn ps_output_wrapper_and_unrelated_processes() {
        // A `serve --stdio` run under another executable name cannot
        // be told apart from a real server: cannot tell, never gone.
        let rows = parse_ps(
            "  100     1 opencode mini --standalone\n\
             101   100 /usr/local/bin/wrapper serve --stdio\n",
        );
        assert_eq!(server_state_from_procs(100, &rows), ServerState::Unknown);
        // The same, from exact (Linux) argv.
        let root: ProcRow = (1, 0, vec!["opencode".into(), "mini".into()]);
        let wrapper: ProcRow = (
            2,
            1,
            vec!["/usr/bin/renamed".into(), "serve".into(), "--stdio".into()],
        );
        assert_eq!(
            server_state_from_procs(1, &[root.clone(), wrapper]),
            ServerState::Unknown
        );
        // Words inside another process's arguments are no match.
        let rows = parse_ps(
            "  100     1 opencode mini --standalone\n\
             101   100 sh -c opencode serve --stdio\n\
             102   100 echo opencode serve --stdio\n",
        );
        assert_eq!(server_state_from_procs(100, &rows), ServerState::Gone);
        let unrelated: ProcRow = (
            2,
            1,
            vec!["sh".into(), "-c".into(), "opencode serve --stdio".into()],
        );
        assert_eq!(
            server_state_from_procs(1, &[root, unrelated]),
            ServerState::Gone
        );
        // No descendant at all: gone.
        let rows = parse_ps("  100     1 opencode mini --standalone\n");
        assert_eq!(server_state_from_procs(100, &rows), ServerState::Gone);
    }

    #[test]
    fn claimed_needs_a_claim_newer_than_the_first_gone() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let set = |claim: i64, suspended: Option<i64>| {
            let con = rusqlite::Connection::open(&db).unwrap();
            con.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, time_busy INTEGER, time_suspended INTEGER);",
            )
            .unwrap();
            con.execute(
                "INSERT OR REPLACE INTO session_v2 VALUES ('ses_1', ?1, ?2)",
                rusqlite::params![claim, suspended],
            )
            .unwrap();
            drop(con);
        };
        // Death in the middle of a second turn: the claim moved
        // with the worker's own turn, but predates the first Gone.
        set(5_000, Some(5_000));
        assert_eq!(
            claimed(&db, "ses_1", Some(6_000), Some(5_000)),
            (Claimed::NotLive, Some(5_000))
        );
        // Another server claimed after the server was known gone.
        set(7_000, Some(7_000));
        assert_eq!(
            claimed(&db, "ses_1", Some(6_000), Some(5_000)),
            (Claimed::Live, Some(7_000))
        );
        // A claim at or before the first Gone but past the last
        // busy is "cannot tell": it may be a takeover in the gap.
        set(4_500, Some(4_500));
        assert_eq!(
            claimed(&db, "ses_1", Some(5_000), Some(1_000)),
            (Claimed::Unknown, Some(4_500))
        );
        // At the last busy it is this worker's own turn, whatever
        // the first-Gone anchor says.
        set(1_000, Some(1_000));
        assert_eq!(
            claimed(&db, "ses_1", Some(5_000), Some(1_000)),
            (Claimed::NotLive, Some(1_000))
        );
        set(5_500, Some(5_500));
        assert_eq!(
            claimed(&db, "ses_1", Some(5_000), Some(9_999)),
            (Claimed::Live, Some(5_500))
        );
        // No first-Gone time: a claim after the last busy is only
        // "cannot tell"; a claim at the last busy is this worker's.
        set(7_000, Some(7_000));
        assert_eq!(
            claimed(&db, "ses_1", None, Some(5_000)),
            (Claimed::Unknown, Some(7_000))
        );
        set(5_000, Some(5_000));
        assert_eq!(
            claimed(&db, "ses_1", None, Some(5_000)),
            (Claimed::NotLive, Some(5_000))
        );
        // A clear mark ends the run, whatever the claim says.
        set(7_000, None);
        assert_eq!(
            claimed(&db, "ses_1", Some(6_000), None),
            (Claimed::NotLive, Some(7_000))
        );
        // Absent is not live; an unreadable database cannot tell.
        assert_eq!(
            claimed(&db, "ses_other", Some(6_000), None),
            (Claimed::NotLive, None)
        );
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        assert_eq!(
            claimed(&plain, "ses_1", Some(6_000), None),
            (Claimed::Unknown, None)
        );
    }

    #[test]
    fn a_locked_database_is_unknown_not_absent() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path(), false);
        let holder = rusqlite::Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        // The read waits out its busy timeout, then cannot tell.
        assert_eq!(session_state(&db, "ses_known"), SessionState::Unknown);
        drop(holder);
        assert_eq!(session_state(&db, "ses_known"), SessionState::Present);
    }

    #[test]
    fn a_probe_reports_only_whether_each_variable_is_set() {
        assert_eq!(
            parse_config_probe("content=1\nfile=0\n"),
            Some(ConfigPresence {
                content: true,
                file: false
            })
        );
        assert_eq!(
            parse_config_probe("content=0\nfile=1\n"),
            Some(ConfigPresence {
                content: false,
                file: true
            })
        );
        assert_eq!(
            parse_config_probe("content=0\nfile=0\n"),
            Some(ConfigPresence::default())
        );
        // A value, not a yes/no, or a half answer, tells nothing.
        assert_eq!(
            parse_config_probe("content={\"key\":\"x\"}\nfile=0\n"),
            None
        );
        assert_eq!(parse_config_probe("content=1\n"), None);
        assert_eq!(parse_config_probe(""), None);
        // The script tests presence, never the value.
        let script = config_probe_script();
        assert!(script.contains("${OPENCODE_CONFIG_CONTENT+x}"));
        assert!(script.contains("${OPENCODE_CONFIG+x}"));
        assert!(!script.contains("echo \"$OPENCODE"));
        // Presence names the variables `wire` leaves alone.
        assert_eq!(
            ConfigPresence {
                content: true,
                file: false
            }
            .inherited(),
            BTreeSet::from([CONTENT_ENV.into()])
        );
        assert_eq!(
            ConfigPresence {
                content: true,
                file: true
            }
            .inherited(),
            BTreeSet::from([CONTENT_ENV.into(), FILE_ENV.into()])
        );
        // The probe's answers wire the same as the same names inherited.
        assert_eq!(
            wired(&[], &[CONTENT_ENV])
                .unwrap()
                .env
                .keys()
                .collect::<Vec<_>>(),
            [FILE_ENV]
        );
        assert!(wired(&[], &[CONTENT_ENV, FILE_ENV]).is_err());
    }

    #[test]
    fn descendants_and_tree_activity_walk_parent_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
             parent_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
             time_busy INTEGER, model TEXT, time_suspended INTEGER); \
             INSERT INTO session_v2 VALUES ('ses_root', '/w', NULL, 1, 10, 10, NULL, NULL); \
             INSERT INTO session_v2 VALUES ('ses_child', '/w', 'ses_root', 2, 20, 20, NULL, 20); \
             INSERT INTO session_v2 VALUES ('ses_grand', '/w', 'ses_child', 3, 30, NULL, NULL, NULL); \
             INSERT INTO session_v2 VALUES ('ses_other', '/w', NULL, 4, 99, 99, NULL, 99);",
        )
        .unwrap();
        drop(con);
        assert_eq!(
            session_descendants(&db, "ses_root").unwrap(),
            vec!["ses_child", "ses_grand"]
        );
        assert_eq!(
            tree_activity(&db, "ses_root").unwrap(),
            TreeActivity {
                newest_ms: Some(30),
                any_open_turn: true
            }
        );
        assert_eq!(
            tree_activity(&db, "ses_grand").unwrap(),
            TreeActivity {
                newest_ms: Some(30),
                any_open_turn: false
            }
        );
        assert_eq!(tree_activity(&db, "ses_absent").unwrap().newest_ms, None);
        assert_eq!(session_descendants(&db, "not-an-id"), None);
    }

    #[test]
    fn tree_activity_many_reads_each_tree_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
             parent_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
             time_busy INTEGER, model TEXT, time_suspended INTEGER); \
             INSERT INTO session_v2 VALUES ('ses_root', '/w', NULL, 1, 10, 10, NULL, NULL); \
             INSERT INTO session_v2 VALUES ('ses_child', '/w', 'ses_root', 2, 20, 20, NULL, 20); \
             INSERT INTO session_v2 VALUES ('ses_other', '/w', NULL, 3, 5, 5, NULL, NULL);",
        )
        .unwrap();
        drop(con);
        let got = tree_activity_many(&db, &["ses_root", "ses_other"]).unwrap();
        assert_eq!(
            got,
            vec![
                (
                    "ses_root".to_string(),
                    TreeActivity {
                        newest_ms: Some(20),
                        any_open_turn: true
                    }
                ),
                (
                    "ses_other".to_string(),
                    TreeActivity {
                        newest_ms: Some(5),
                        any_open_turn: false
                    }
                ),
            ]
        );
        assert_eq!(tree_activity_many(&db, &["bad id"]), None);
    }

    #[test]
    fn live_session_for_directory_only_counts_recent_movement() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
             time_busy INTEGER, model TEXT, time_suspended INTEGER); \
             INSERT INTO session_v2 VALUES ('ses_old', '/w/wt', 1, 10, 10, NULL, NULL); \
             INSERT INTO session_v2 VALUES ('ses_new', '/w/wt', 1, 90, 95, NULL, 95); \
             INSERT INTO session_v2 VALUES ('ses_else', '/w/other', 1, 99, 99, NULL, NULL);",
        )
        .unwrap();
        drop(con);
        assert_eq!(
            live_session_for_directory(&db, Path::new("/w/wt"), 50).as_deref(),
            Some("ses_new")
        );
        assert_eq!(
            live_session_for_directory(&db, Path::new("/w/wt"), 96),
            None
        );
        assert_eq!(
            live_session_for_directory(&db, Path::new("/w/nope"), 0),
            None
        );
    }

    #[test]
    fn suspended_mark_and_activity_read_the_session_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
             time_busy INTEGER, model TEXT, time_suspended INTEGER); \
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, seq INTEGER NOT NULL); \
             INSERT INTO session_v2 VALUES ('ses_marked', '/w', 1, 10, 10, '{\"providerID\":\"fake\",\"id\":\"test\"}', 10); \
             INSERT INTO session_v2 VALUES ('ses_clean', '/w', 1, 20, NULL, NULL, NULL); \
             INSERT INTO session_message VALUES ('m1', 'ses_marked', 1);",
        )
        .unwrap();
        drop(con);
        assert_eq!(suspended_mark(&db, "ses_marked"), SuspendedMark::Marked);
        assert_eq!(suspended_mark(&db, "ses_clean"), SuspendedMark::Unmarked);
        assert_eq!(suspended_mark(&db, "ses_absent"), SuspendedMark::Unmarked);
        assert_eq!(suspended_mark(&db, "bad"), SuspendedMark::Unknown);
        assert_eq!(
            session_directory(&db, "ses_marked"),
            Some(PathBuf::from("/w"))
        );
        assert_eq!(session_provider(&db, "ses_marked").as_deref(), Some("fake"));
        assert_eq!(session_provider(&db, "ses_clean"), None);
        assert_eq!(
            session_activity(&db, "ses_marked"),
            Some(SessionActivity {
                time_updated: 10,
                time_busy: Some(10),
                messages: 1,
            })
        );
        assert_eq!(session_activity(&db, "ses_absent"), None);
    }

    #[test]
    fn running_jobs_counts_only_current_generation_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, \
             child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, \
             error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER); \
             INSERT INTO job VALUES ('n1','j1','ses_live',NULL,'shell','t','running',NULL,NULL,NULL,1000,1000); \
             INSERT INTO job VALUES ('n2','j2','ses_live',NULL,'shell','old','running',NULL,NULL,NULL,10,10); \
             INSERT INTO job VALUES ('n3','j3','ses_other','ses_live','shell','t','running',NULL,NULL,NULL,2000,2000); \
             INSERT INTO job VALUES ('n4','j4','ses_live',NULL,'shell','done','done',NULL,NULL,NULL,3000,3000);",
        )
        .unwrap();
        drop(con);
        // From the current generation (started at 1000): both live rows count.
        assert_eq!(running_jobs(&db, "ses_live", 1000), BackgroundJobs::Running);
        // A generation started after them sees nothing.
        assert_eq!(running_jobs(&db, "ses_live", 3001), BackgroundJobs::None);
        // A missing database cannot tell (a worker that ran has
        // one); an unreadable one cannot tell either.
        assert_eq!(
            running_jobs(&dir.path().join("absent.db"), "ses_live", 0),
            BackgroundJobs::Unknown
        );
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        assert_eq!(running_jobs(&plain, "ses_live", 0), BackgroundJobs::Unknown);
        // A database without the table cannot tell either.
        let no_table = dir.path().join("empty.db");
        rusqlite::Connection::open(&no_table)
            .unwrap()
            .close()
            .unwrap();
        assert_eq!(
            running_jobs(&no_table, "ses_live", 0),
            BackgroundJobs::Unknown
        );
    }

    #[test]
    fn foreground_tool_running_reads_running_tool_parts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, \
             ordinal INTEGER NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL); \
             INSERT INTO session_part VALUES ('m1','ses_live',0,1000, \
              '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"running\"}}'); \
             INSERT INTO session_part VALUES ('m2','ses_live',1,2000, \
              '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"completed\"}}'); \
             INSERT INTO session_part VALUES ('m3','ses_live',2,3000, \
              '{\"type\":\"tool\",\"name\":\"question\",\"state\":{\"status\":\"running\"}}'); \
             INSERT INTO session_part VALUES ('m4','ses_old',3,4000, \
              '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"running\"}}'); \
             INSERT INTO session_part VALUES ('m5','ses_live',4,10, \
              '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"running\"}}');",
        )
        .unwrap();
        drop(con);
        // The running shell part from this generation counts; the
        // completed, question, other-session and pre-generation
        // parts do not.
        assert_eq!(
            foreground_tool_running(&db, "ses_live", 1000),
            BackgroundJobs::Running
        );
        // A generation started after the running part sees nothing.
        assert_eq!(
            foreground_tool_running(&db, "ses_live", 1001),
            BackgroundJobs::None
        );
        // A pending-status part waits for a person, not a command.
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "INSERT INTO session_part VALUES ('m6','ses_pending',0,1000, \
              '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"pending\"}}');",
        )
        .unwrap();
        drop(con);
        assert_eq!(
            foreground_tool_running(&db, "ses_pending", 1000),
            BackgroundJobs::None
        );
        assert_eq!(
            foreground_tool_running(&dir.path().join("absent.db"), "ses_live", 0),
            BackgroundJobs::Unknown
        );
    }

    #[test]
    fn both_variables_set_points_at_where_the_worker_starts() {
        let local = wired(&[], &[CONTENT_ENV, FILE_ENV]).unwrap_err();
        assert!(local.contains("restart Quark"), "{local}");
        let hosted = wired_on_host(&[], &[CONTENT_ENV, FILE_ENV], true).unwrap_err();
        assert!(
            hosted.contains("worker host's session environment"),
            "{hosted}"
        );
        assert!(!hosted.contains("restart Quark"), "{hosted}");
    }

    #[test]
    fn only_opencode_is_wired() {
        let reg = ManifestRegistry::builtin();
        for m in crate::builtin().iter().filter(|m| m.id != "opencode") {
            let m = reg.get(&m.id).unwrap();
            let got = wire(m, Path::new(DIR), &BTreeMap::new(), &BTreeSet::new(), false);
            assert!(got.is_none(), "{}", m.id);
        }
    }
}
