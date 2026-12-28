//! The transcript tap: projects harness session logs into
//! `coordinator.message` and `worker.transcript` events.
//!
//! A worker's log is found from its worktree and its harness; a coordinator's
//! from its Project's workspace root, trying every supported harness. An
//! agent running under an added account (ADR-11) writes its log under that
//! account's config directory, so those are searched too. A worker's
//! worktree may be a reused pool slot, so a log written before its task
//! took the slot is never read as its own. Only
//! byte offsets are stored (`transcript_index`), so deleting the database
//! re-reads every log from the start.
//!
//! IBM Bob keeps no log file: a Bob worker's conversation is the rows of
//! Bob's database (`~/.bob/db/bob.db`, table `messages`) for the tasks it ran
//! in its worktree, and its stored offset is the last row read.
//!
//! OpenCode keeps one database for every session it ever ran, the person's
//! own too. A worker's is the one Quark named when it launched the worker
//! ([`quark_transcript::opencode`]); a relaunched worker has a new one, read
//! after the rest of the one before it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use quark_dispatch::local::bob::{BobCursor, TaskMessage};
use quark_systems::{TranscriptEntry, TranscriptRole};
use quark_transcript::opencode;
use quark_transcript::{
    codex_one_offs, is_codex_one_off, locate_since, read_from, ApiError, RateLimit, SessionFormat,
    SessionRoots,
};

use crate::store::{Store, TranscriptSource};

/// How long a located log is trusted before looking again, so a relaunched
/// agent's new log is picked up without rescanning harness directories on
/// every tick.
const RELOCATE_AFTER: Duration = Duration::from_secs(10);

/// Most Bob message rows one [`TranscriptTap::poll_bob`] reads; a backlog is
/// projected over several ticks.
const BOB_BATCH: usize = 500;

type Located = Option<(PathBuf, SessionFormat)>;

/// How Quark reads what a harness's agents say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// A session log.
    Log(SessionFormat),
    /// IBM Bob's database.
    Bob,
    /// OpenCode's database.
    OpenCode,
}

impl Reader {
    /// The reader for `harness`, by manifest id or engine name. `None` when
    /// Quark has none, so the harness's workers have no transcript.
    pub fn for_harness(harness: &str) -> Option<Self> {
        match crate::engine::engine_harness(harness) {
            "bob" => Some(Reader::Bob),
            "opencode" => Some(Reader::OpenCode),
            name => SessionFormat::for_harness(name).map(Reader::Log),
        }
    }
}

/// What one [`TranscriptTap::poll`] read.
#[derive(Debug, Default)]
pub struct Polled {
    /// The log gained lines.
    pub moved: bool,
    /// The rate limit the new lines leave the agent stopped at.
    pub rate_limit: Option<RateLimit>,
    /// The passing API error the new lines leave the agent stopped at.
    pub api_error: Option<ApiError>,
    /// The refused sign-in the new lines leave the agent stopped at.
    pub auth_error: Option<ApiError>,
    /// The new lines include something the agent itself wrote.
    pub agent_wrote: bool,
}

pub struct TranscriptTap {
    store: Arc<Store>,
    roots: SessionRoots,
    /// Bob's database, `~/.bob/db/bob.db`.
    bob_db: PathBuf,
    /// OpenCode's database, when its folder is known.
    opencode_db: Option<PathBuf>,
    located: Mutex<HashMap<TranscriptSource, (Instant, Located)>>,
    /// Worker hosts' logs that went back with their host, read again up to
    /// where they had been read, and when that was.
    reread: Mutex<HashMap<TranscriptSource, (u64, time::OffsetDateTime)>>,
    /// Held while a log is read and its entries appended, so two polls of
    /// the same source never append the same lines twice.
    polling: Mutex<()>,
}

impl TranscriptTap {
    pub fn new(store: Arc<Store>, roots: SessionRoots) -> Self {
        Self {
            store,
            roots,
            bob_db: default_bob_db(),
            opencode_db: opencode::db_from_env(),
            located: Mutex::new(HashMap::new()),
            reread: Mutex::default(),
            polling: Mutex::new(()),
        }
    }

    /// Reads Bob's conversations from `db` instead of `~/.bob/db/bob.db`.
    pub fn with_bob_db(mut self, db: PathBuf) -> Self {
        self.bob_db = db;
        self
    }

    /// Reads OpenCode's conversations from `db` instead of its own place.
    pub fn with_opencode_db(mut self, db: Option<PathBuf>) -> Self {
        self.opencode_db = db;
        self
    }

    pub fn opencode_db(&self) -> Option<&Path> {
        self.opencode_db.as_deref()
    }

    pub fn roots(&self) -> &SessionRoots {
        &self.roots
    }

    pub fn bob_db(&self) -> &Path {
        &self.bob_db
    }

    /// Like [`Self::poll`], for a Bob worker in `cwd`: appends the messages
    /// Bob wrote for its tasks there since the last call. `since` is when
    /// the worker's task took `cwd`. Blocking: call from a blocking task.
    pub fn poll_bob(
        &self,
        project_id: &str,
        source: TranscriptSource,
        cwd: &Path,
        since: Option<SystemTime>,
    ) -> anyhow::Result<Polled> {
        let db = self.bob_db.to_string_lossy().into_owned();
        let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
        let cursor = match self.store.transcript_cursor(&source)? {
            Some((path, position)) => match parse_bob_cursor(&self.bob_db, &path, position) {
                Some(c) => c,
                // A cursor from before positions counted rows.
                None if path == db => quark_dispatch::local::bob::cursor_at_row(
                    &self.bob_db,
                    cwd,
                    since,
                    position as i64,
                )
                .map_err(|e| anyhow::anyhow!("reading {db}: {e}"))?
                .unwrap_or_default(),
                None => BobCursor::default(),
            },
            None => BobCursor::default(),
        };
        let rows =
            quark_dispatch::local::bob::task_messages(&self.bob_db, cwd, since, &cursor, BOB_BATCH)
                .map_err(|e| anyhow::anyhow!("reading {db}: {e}"))?;
        self.apply_bob(project_id, &source, cwd, &cursor, &rows)
    }

    /// Appends the messages `rows` read after `cursor` from Bob's database.
    fn apply_bob(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        cwd: &Path,
        cursor: &BobCursor,
        rows: &[TaskMessage],
    ) -> anyhow::Result<Polled> {
        if rows.is_empty() {
            return Ok(Polled::default());
        }
        let next = cursor.after(rows);
        let workspace = cwd.to_string_lossy();
        let entries: Vec<_> = rows
            .iter()
            .flat_map(|m| {
                let ts = m.created_ms.and_then(rfc3339_ms);
                quark_transcript::parse_bob_message(&m.data, ts.as_deref(), Some(&workspace))
            })
            .collect();
        self.store.apply_transcript(
            project_id,
            source,
            &bob_cursor_path(&self.bob_db, &next),
            next.position.max(0) as u64,
            &entries,
        )?;
        crate::ai_spans::report(project_id, source, &entries);
        Ok(Polled {
            moved: true,
            ..Polled::default()
        })
    }

    /// [`TranscriptTap::poll_bob`] for a worker on a worker host, whose Bob
    /// database is read there, through `places`. Nothing happens while the
    /// host is not connected.
    pub async fn poll_bob_host(
        &self,
        project_id: &str,
        source: TranscriptSource,
        places: &crate::worker_hosts::Places,
        host: &quark_core::HostId,
        cwd: &Path,
        since: Option<SystemTime>,
    ) -> anyhow::Result<Polled> {
        let before = self.store.transcript_cursor(&source)?;
        let cursor = before
            .as_ref()
            .and_then(|(path, position)| parse_bob_cursor(&self.bob_db, path, *position))
            .unwrap_or_default();
        let req = quark_relay::bob::Request {
            cwd: cwd.to_path_buf(),
            since_ms: since.map(quark_relay::conversation::epoch_ms),
            cursor: cursor.clone(),
            limit: BOB_BATCH,
        };
        let Some(answer) = places.read_bob(host, &req).await? else {
            return Ok(Polled::default());
        };
        if let Some(e) = answer.error {
            anyhow::bail!("reading Bob's database on {host}: {e}");
        }
        let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
        // Read again under the lock: a poll that raced this one moved it.
        if self.store.transcript_cursor(&source)? != before {
            return Ok(Polled::default());
        }
        self.apply_bob(project_id, &source, cwd, &cursor, &answer.messages)
    }

    /// Like [`Self::poll`], for a worker on OpenCode whose session is
    /// `session`. Without one nothing is read: no other session in the
    /// database is known to be this worker's. That, and a database that
    /// cannot be read, is logged once and leaves the transcript marked
    /// unreadable until it can be read.
    /// Blocking: call from a blocking task.
    pub fn poll_opencode(
        &self,
        project_id: &str,
        source: TranscriptSource,
        session: Option<&str>,
        ended: bool,
    ) -> anyhow::Result<Polled> {
        let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = session else {
            return self.unnamed_opencode(project_id, &source);
        };
        let before = self.store.transcript_cursor(&source)?;
        for req in opencode_requests(before.as_ref(), session, ended) {
            let answer = quark_relay::opencode::run(&req, self.opencode_db.as_deref());
            if let Some(polled) = self.apply_opencode(project_id, &source, &req, answer)? {
                return Ok(polled);
            }
        }
        Ok(Polled::default())
    }

    /// [`TranscriptTap::poll_opencode`] for a worker on a worker host, whose
    /// database is read there, through `places`. Nothing happens while the
    /// host is not connected.
    pub async fn poll_opencode_host(
        &self,
        project_id: &str,
        source: TranscriptSource,
        places: &crate::worker_hosts::Places,
        host: &quark_core::HostId,
        session: Option<&str>,
        ended: bool,
    ) -> anyhow::Result<Polled> {
        let Some(session) = session else {
            return self.unnamed_opencode(project_id, &source);
        };
        let before = self.store.transcript_cursor(&source)?;
        for req in opencode_requests(before.as_ref(), session, ended) {
            let Some(answer) = places.read_opencode(host, &req).await? else {
                return Ok(Polled::default());
            };
            let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
            // Read again under the lock: a poll that raced this one moved it.
            if self.store.transcript_cursor(&source)? != before {
                return Ok(Polled::default());
            }
            if let Some(polled) = self.apply_opencode(project_id, &source, &req, answer)? {
                return Ok(polled);
            }
        }
        Ok(Polled::default())
    }

    /// Appends what `answer` read for `req` and moves the cursor on. `None`
    /// when `req` was for the rest of an earlier conversation and there is
    /// none, so the current one is next.
    fn apply_opencode(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        req: &quark_relay::opencode::Request,
        answer: quark_relay::opencode::Answer,
    ) -> anyhow::Result<Option<Polled>> {
        self.set_opencode_problem(project_id, source, answer.error.as_deref())?;
        if answer.error.is_some() {
            return Ok(Some(Polled::default()));
        }
        let read = answer.read;
        if req.ended && read.entries.is_empty() {
            return Ok(None);
        }
        if read.cursor != req.cursor {
            self.store.apply_transcript(
                project_id,
                source,
                &opencode_cursor_path(&req.session, &read.cursor),
                read.cursor.position.max(0) as u64,
                &read.entries,
            )?;
            crate::ai_spans::report(project_id, source, &read.entries);
        }
        Ok(Some(Polled {
            moved: !read.entries.is_empty(),
            ..Polled::default()
        }))
    }

    /// Reads nothing for a worker whose session Quark does not know.
    fn unnamed_opencode(
        &self,
        project_id: &str,
        source: &TranscriptSource,
    ) -> anyhow::Result<Polled> {
        let why = "Quark does not know which OpenCode session is this worker's";
        self.set_opencode_problem(project_id, source, Some(why))?;
        Ok(Polled::default())
    }

    /// Records why an OpenCode conversation cannot be read, or that it can,
    /// and logs a problem when it starts.
    fn set_opencode_problem(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        problem: Option<&str>,
    ) -> anyhow::Result<()> {
        if self.store.transcript_unreadable(source)? == problem.is_some() {
            return Ok(());
        }
        match problem {
            Some(why) => {
                tracing::warn!(project = %project_id, ?source, %why, "cannot read an OpenCode worker's conversation; its transcript is unavailable until it can be read")
            }
            None => {
                tracing::info!(project = %project_id, ?source, "an OpenCode worker's conversation can be read again")
            }
        }
        Ok(self
            .store
            .set_transcript_unreadable(project_id, source, problem.is_some())?)
    }

    /// Appends what the Project's coordinator said since the last call: from
    /// Bob's database when the Project's agent is IBM Bob, else from the
    /// newest coordinator session log in `root`. Blocking: call from a
    /// blocking task.
    pub fn poll_coordinator(&self, project_id: &str, root: &Path) -> anyhow::Result<Polled> {
        let source = TranscriptSource::Coordinator {
            project_id: project_id.to_string(),
        };
        if coordinator_on_bob(&self.store, project_id) {
            return self.poll_bob(project_id, source, root, None);
        }
        self.poll(project_id, source, root, &SessionFormat::COORDINATOR, None)
    }

    /// Reads whatever `cwd`'s session log gained since the last call and
    /// appends it as events. Returns whether the log moved and the rate
    /// limit or passing API error the new lines leave the agent stopped at,
    /// if any; each is returned once, when its line is first read. `since`
    /// is when the agent's task took `cwd`, where known. Blocking: call from
    /// a blocking task.
    pub fn poll(
        &self,
        project_id: &str,
        source: TranscriptSource,
        cwd: &Path,
        formats: &[SessionFormat],
        since: Option<SystemTime>,
    ) -> anyhow::Result<Polled> {
        let Some((path, format)) = self.locate(&source, cwd, formats, since) else {
            return Ok(Polled::default());
        };
        let path_str = path.to_string_lossy().into_owned();
        let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
        let cursor = self.store.transcript_cursor(&source)?;
        let offset = match &cursor {
            Some((p, offset)) if *p == path_str => *offset,
            _ => 0,
        };
        let from = cursor
            .as_ref()
            .map(|(p, _)| p.as_str())
            .filter(|p| !p.is_empty() && *p != path_str);
        let read = match from {
            Some(_) => read_whole(&path, format),
            None => read_from(&path, offset, format),
        };
        let batch = match read {
            Ok(b) => b,
            Err(e) => {
                // The log moved or vanished: look again next tick.
                self.located.lock().unwrap().remove(&source);
                return Err(anyhow::anyhow!("reading {}: {e}", path.display()));
            }
        };
        match from {
            Some(from) => self.switch(project_id, &source, cwd, Path::new(from), &path, batch),
            None => self.apply(project_id, &source, &path, cursor.as_ref(), batch),
        }
    }

    /// Goes on in the log `path`, read whole as `batch`, after reading
    /// `from`. It may be one read before (Quark once took its own `codex
    /// exec` runs for the coordinator's conversation), so only what is not
    /// recorded yet is appended, and what such runs left is taken out.
    fn switch(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        cwd: &Path,
        from: &Path,
        path: &Path,
        mut batch: quark_transcript::ReadBatch,
    ) -> anyhow::Result<Polled> {
        let mut strays = Vec::new();
        if is_codex_one_off(from) {
            let roots = roots_with_accounts(&self.store, &self.roots);
            for log in codex_one_offs(cwd, &roots) {
                match read_whole(&log, SessionFormat::Codex) {
                    Ok(b) => strays.extend(b.entries.into_iter().map(|(_, e)| e)),
                    Err(e) => {
                        tracing::warn!(path = %log.display(), error = %e, "could not read a one-off Codex run")
                    }
                }
            }
        }
        let entries: Vec<_> = batch.entries.iter().map(|(_, e)| e.clone()).collect();
        let (fresh, read_before) = self
            .store
            .unrecorded_transcript(source, &entries, &strays)?;
        // A limit or error this log ended on when it was read before was
        // acted on then. In a log never read, or gone on since, it is news.
        if read_before && fresh.is_empty() {
            if let Some(read_at) = self.store.transcript_read_at(source)? {
                let new = |ts: &Option<String>| {
                    ts.as_deref()
                        .and_then(parse_rfc3339)
                        .is_none_or(|ts| ts > read_at)
                };
                batch.rate_limit = batch.rate_limit.take().filter(|l| new(&l.ts));
                batch.api_error = batch.api_error.take().filter(|e| new(&e.ts));
                batch.auth_error = batch.auth_error.take().filter(|e| new(&e.ts));
            }
        }
        batch.entries = fresh.into_iter().map(|e| (0, e)).collect();
        batch.agent_wrote &= !batch.entries.is_empty();
        self.apply(project_id, source, path, None, batch)
    }

    /// [`TranscriptTap::poll`] for a worker on a worker host: its log is
    /// found and read there, through `places`. Nothing happens while the
    /// host is not connected.
    #[allow(clippy::too_many_arguments)]
    pub async fn poll_host(
        &self,
        project_id: &str,
        source: TranscriptSource,
        places: &crate::worker_hosts::Places,
        host: &quark_core::HostId,
        cwd: &Path,
        format: SessionFormat,
        since: Option<SystemTime>,
    ) -> anyhow::Result<Polled> {
        let cached = self
            .located
            .lock()
            .unwrap()
            .get(&source)
            .filter(|(at, _)| at.elapsed() < RELOCATE_AFTER)
            .map(|(_, found)| found.clone());
        let found = match cached {
            Some(found) => found,
            None => {
                let found = places
                    .locate_log(host, format, cwd, since)
                    .await?
                    .map(|p| (p, format));
                self.located
                    .lock()
                    .unwrap()
                    .insert(source.clone(), (Instant::now(), found.clone()));
                found
            }
        };
        let Some((path, format)) = found else {
            return Ok(Polled::default());
        };
        let path_str = path.to_string_lossy().into_owned();
        let cursor = self.store.transcript_cursor(&source)?;
        let offset = match &cursor {
            Some((p, offset)) if *p == path_str => *offset,
            _ => 0,
        };
        let read = places
            .read_log(host, &path, offset, quark_transcript::MAX_BATCH_BYTES)
            .await;
        let (start, bytes) = match read {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(Polled::default()),
            Err(e) => {
                self.located.lock().unwrap().remove(&source);
                return Err(anyhow::anyhow!("reading {} on {host}: {e}", path.display()));
            }
        };
        let mut batch = quark_transcript::read_bytes(&bytes, start, format);
        batch.restarted = start < offset;
        if batch.restarted {
            // Its host came back as it was earlier: what was read stays recorded once.
            if let Some(read_at) = self.store.transcript_read_at(&source)? {
                self.reread
                    .lock()
                    .unwrap()
                    .entry(source.clone())
                    .or_insert((offset, read_at));
            }
        }
        self.leave_out_known(&source, start, &mut batch);
        let _polling = self.polling.lock().unwrap_or_else(|e| e.into_inner());
        // Read again under the lock: a poll that raced this one moved it.
        if self.store.transcript_cursor(&source)? != cursor {
            return Ok(Polled::default());
        }
        self.apply(project_id, &source, &path, cursor.as_ref(), batch)
    }

    /// Drops the entries of `batch`, read from byte `start`, that were
    /// recorded before their log went back with its host: those logged by
    /// the last read, in the part being read again. The first such batch
    /// starts with a notice that it went back.
    fn leave_out_known(
        &self,
        source: &TranscriptSource,
        start: u64,
        batch: &mut quark_transcript::ReadBatch,
    ) {
        use time::format_description::well_known::Rfc3339;
        let mut reread = self.reread.lock().unwrap();
        let Some(&(until, read_at)) = reread.get(source) else {
            return;
        };
        if start >= until {
            reread.remove(source);
            return;
        }
        let new = |ts: &Option<String>| {
            ts.as_deref()
                .and_then(|ts| time::OffsetDateTime::parse(ts, &Rfc3339).ok())
                .is_some_and(|ts| ts > read_at)
        };
        batch.entries.retain(|(_, e)| new(&e.ts));
        // Each by its own time: a harness can log one without an entry.
        batch.rate_limit = batch.rate_limit.take().filter(|l| new(&l.ts));
        batch.api_error = batch.api_error.take().filter(|e| new(&e.ts));
        batch.auth_error = batch.auth_error.take().filter(|e| new(&e.ts));
        batch.agent_wrote &= !batch.entries.is_empty();
        if batch.restarted {
            batch.entries.insert(0, (start, went_back()));
        }
    }

    /// Appends what a read of `path` found and moves its cursor on.
    fn apply(
        &self,
        project_id: &str,
        source: &TranscriptSource,
        path: &Path,
        cursor: Option<&(String, u64)>,
        batch: quark_transcript::ReadBatch,
    ) -> anyhow::Result<Polled> {
        let path_str = path.to_string_lossy().into_owned();
        if batch.malformed > 0 {
            tracing::warn!(path = %path.display(), lines = batch.malformed, "skipped malformed session-log lines");
        }
        let moved =
            cursor.map(|(p, o)| (p.as_str(), *o)) != Some((path_str.as_str(), batch.next_offset));
        if !moved {
            return Ok(Polled::default());
        }
        {
            let entries: Vec<_> = batch.entries.into_iter().map(|(_, e)| e).collect();
            self.store.apply_transcript(
                project_id,
                source,
                &path_str,
                batch.next_offset,
                &entries,
            )?;
            crate::ai_spans::report(project_id, source, &entries);
        }
        if batch.rate_limit.is_some() {
            // The agent is about to be replaced: look for its new log.
            self.located.lock().unwrap().remove(source);
        }
        Ok(Polled {
            moved: true,
            rate_limit: batch.rate_limit,
            api_error: batch.api_error,
            auth_error: batch.auth_error,
            agent_wrote: batch.agent_wrote,
        })
    }

    fn locate(
        &self,
        source: &TranscriptSource,
        cwd: &Path,
        formats: &[SessionFormat],
        since: Option<SystemTime>,
    ) -> Located {
        if let Some((at, found)) = self.located.lock().unwrap().get(source) {
            if at.elapsed() < RELOCATE_AFTER {
                return found.clone();
            }
        }
        let roots = roots_with_accounts(&self.store, &self.roots);
        let found = locate_any(cwd, formats, &roots, since);
        self.located
            .lock()
            .unwrap()
            .insert(source.clone(), (Instant::now(), found.clone()));
        found
    }
}

/// Every complete line of the log at `path`, in one batch.
fn read_whole(path: &Path, format: SessionFormat) -> std::io::Result<quark_transcript::ReadBatch> {
    let mut all = read_from(path, 0, format)?;
    loop {
        let next = read_from(path, all.next_offset, format)?;
        if next.next_offset == all.next_offset {
            return Ok(all);
        }
        all.entries.extend(next.entries);
        all.next_offset = next.next_offset;
        all.malformed += next.malformed;
        all.agent_wrote |= next.agent_wrote;
        all.rate_limit = next.rate_limit;
        all.api_error = next.api_error;
        all.auth_error = next.auth_error;
    }
}

fn parse_rfc3339(ts: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339).ok()
}

/// Epoch milliseconds as an RFC 3339 UTC time.
fn rfc3339_ms(ms: i64) -> Option<String> {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::from_unix_timestamp_nanos(ms as i128 * 1_000_000)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

/// `roots` plus every added account's config directory, where an agent
/// started under that account writes its session log.
pub fn roots_with_accounts(store: &Store, roots: &SessionRoots) -> SessionRoots {
    let mut roots = roots.clone();
    let accounts = store.account_rows().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "could not read accounts for session logs");
        Vec::new()
    });
    // Key and token accounts have no directory: their agents log under the default one.
    for a in accounts
        .into_iter()
        .filter(|a| !a.is_token() && a.key_service().is_none())
    {
        let Some(format) = SessionFormat::for_harness(crate::engine::engine_harness(&a.harness))
        else {
            continue;
        };
        let list = roots.for_format_mut(format);
        let dir = PathBuf::from(a.config_dir);
        if !list.contains(&dir) {
            list.push(dir);
        }
    }
    roots
}

/// The most recently written session log for an agent working in `cwd`,
/// among `formats`, and written at or after `since` when given.
pub fn locate_any(
    cwd: &Path,
    formats: &[SessionFormat],
    roots: &SessionRoots,
    since: Option<SystemTime>,
) -> Option<(PathBuf, SessionFormat)> {
    formats
        .iter()
        .filter_map(|&f| locate_since(f, cwd, roots, since).map(|p| (p, f)))
        .max_by_key(|(p, _)| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        })
}

/// The cursor path of a transcript read from Bob's database `db` up to
/// `cursor`: the database, `#position:`, and the ids of the messages read at
/// the cursor's position (the offset). A cursor whose path is the bare
/// database counted rows, as Quark did before.
pub fn bob_cursor_path(db: &Path, cursor: &BobCursor) -> String {
    format!(
        "{}#position:{}",
        db.to_string_lossy(),
        cursor.seen.join(",")
    )
}

/// The [`BobCursor`] a transcript cursor (`path`, `offset`) holds, when it
/// was written by [`bob_cursor_path`] for `db`.
pub fn parse_bob_cursor(db: &Path, path: &str, offset: u64) -> Option<BobCursor> {
    let prefix = format!("{}#position:", db.to_string_lossy());
    let ids = path.strip_prefix(&prefix)?;
    Some(BobCursor {
        position: offset as i64,
        seen: ids
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    })
}

/// What to read for a worker whose current session is `current`, in order: the rest of the one its cursor is in, when a relaunch replaced
/// that, then the current one on from the cursor.
fn opencode_requests(
    cursor: Option<&(String, u64)>,
    current: &str,
    ended: bool,
) -> Vec<quark_relay::opencode::Request> {
    let read = cursor.and_then(|(path, position)| parse_opencode_cursor(path, *position));
    let (before, on_from) = match read {
        Some((session, cursor)) if session == current => (None, cursor),
        other => (other, opencode::Cursor::default()),
    };
    let rest = before.map(|(session, cursor)| quark_relay::opencode::Request {
        session,
        cursor,
        ended: true,
    });
    let current = quark_relay::opencode::Request {
        session: current.to_string(),
        cursor: on_from,
        ended,
    };
    rest.into_iter().chain([current]).collect()
}

/// The cursor path of a transcript read from OpenCode's `session` up to
/// `cursor`, whose position is the offset.
fn opencode_cursor_path(session: &str, cursor: &opencode::Cursor) -> String {
    format!("opencode:{session}#{}", cursor.seen.join(","))
}

/// The session and [`opencode::Cursor`] a transcript cursor (`path`,
/// `offset`) holds, when [`opencode_cursor_path`] wrote it.
fn parse_opencode_cursor(path: &str, offset: u64) -> Option<(String, opencode::Cursor)> {
    let (session, seen) = path.strip_prefix("opencode:")?.split_once('#')?;
    let cursor = opencode::Cursor {
        position: offset as i64,
        seen: seen
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    };
    Some((session.to_string(), cursor))
}

/// Bob's database in the user's home, `~/.bob/db/bob.db`.
pub fn default_bob_db() -> PathBuf {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".bob").join("db").join("bob.db"))
        .unwrap_or_default()
}

/// Whether the Project's coordinator runs on IBM Bob, whose conversation is
/// in its database rather than a session log.
pub fn coordinator_on_bob(store: &Store, project_id: &str) -> bool {
    store.get_project(project_id).ok().is_some_and(|p| {
        p.agent_config
            .as_ref()
            .is_some_and(|a| crate::engine::engine_harness(&a.harness) == "bob")
    })
}

/// What a transcript says where its log went back with its host.
const WENT_BACK: &str = "This worker's host crashed. The worker carries on from \
     its last checkpoint: the newest work above, after that checkpoint, may be lost.";

fn went_back() -> TranscriptEntry {
    use time::format_description::well_known::Rfc3339;
    TranscriptEntry {
        role: TranscriptRole::Notice,
        text: WENT_BACK.into(),
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated: false,
        ts: time::OffsetDateTime::now_utc().format(&Rfc3339).ok(),
        tool: None,
        turn_end: false,
        compaction: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_that_went_back_with_its_host_is_recorded_once() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let tap = TranscriptTap::new(store, SessionRoots::default());
        let source = TranscriptSource::Task {
            task_id: "t".into(),
        };
        let read_at = time::macros::datetime!(2026-12-25 14:30 UTC);
        let lines = |stamps: &[&str]| {
            let text: String = stamps
                .iter()
                .map(|ts| {
                    format!(
                        r#"{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":"x"}}}}"#
                    ) + "\n"
                })
                .collect();
            quark_transcript::read_bytes(text.as_bytes(), 0, SessionFormat::Claude)
        };
        let stamps = ["2026-12-25T10:00:00Z", "2026-12-25T14:35:00Z"];

        let mut batch = lines(&stamps);
        tap.leave_out_known(&source, 0, &mut batch);
        assert_eq!(batch.entries.len(), 2, "nothing went back");

        tap.reread
            .lock()
            .unwrap()
            .insert(source.clone(), (1000, read_at));
        tap.leave_out_known(&source, 0, &mut batch);
        assert_eq!(batch.entries.len(), 1);
        assert_eq!(batch.entries[0].1.ts.as_deref(), Some(stamps[1]));

        // The first read after it went back says so, before what came since.
        let mut batch = lines(&stamps);
        batch.restarted = true;
        tap.leave_out_known(&source, 0, &mut batch);
        let roles: Vec<_> = batch.entries.iter().map(|(_, e)| e.role).collect();
        assert_eq!(roles, [TranscriptRole::Notice, TranscriptRole::User]);

        // A new error logged without an entry still counts, and an old one doesn't.
        for (ts, kept) in [(stamps[0], false), (stamps[1], true)] {
            let mut batch = lines(&[]);
            batch.api_error = Some(ApiError {
                ts: Some(ts.into()),
                message: None,
            });
            tap.leave_out_known(&source, 0, &mut batch);
            assert_eq!(batch.api_error.is_some(), kept);
        }

        // Past what had been read, everything is new again.
        let mut batch = lines(&stamps);
        tap.leave_out_known(&source, 1000, &mut batch);
        assert_eq!(batch.entries.len(), 2);
        assert!(tap.reread.lock().unwrap().is_empty());
    }

    #[test]
    fn an_exited_workers_current_session_is_drained() {
        let cursor = Some((
            opencode_cursor_path("ses_1", &opencode::Cursor::default()),
            0u64,
        ));
        let live = opencode_requests(cursor.as_ref(), "ses_1", false);
        assert_eq!(live.len(), 1);
        assert!(!live[0].ended);
        let drained = opencode_requests(cursor.as_ref(), "ses_1", true);
        assert_eq!(drained.len(), 1);
        assert!(drained[0].ended);
        // A relaunch still drains the earlier session first, then the new
        // one, ended only when its worker is.
        let relaunched = opencode_requests(cursor.as_ref(), "ses_2", false);
        assert_eq!(
            relaunched
                .iter()
                .map(|r| (r.session.as_str(), r.ended))
                .collect::<Vec<_>>(),
            [("ses_1", true), ("ses_2", false)]
        );
    }
}
