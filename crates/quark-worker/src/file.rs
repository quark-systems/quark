//! The file fallback, for harnesses with neither MCP nor hooks.
//!
//! The worker appends one line per message to a status file quarkd names in
//! its instructions, in firstmate's status grammar so existing briefs keep
//! working:
//!
//! ```text
//! working: starting on the parser
//! blocked: the staging token expired
//! needs-decision [key=api-shape]: REST or gRPC? I recommend REST.
//! learned: integration tests need tmux 3.2 or newer
//! done: PR https://github.com/o/r/pull/12 checks green
//! {"tool": "learned", "fact": "a JSON worker message also works"}
//! ```
//!
//! [`StatusFile::poll`] reads complete lines past its cursor and records
//! each one. Event ids are derived from the task, generation, byte offset
//! and line, so re-reading the file from the start (after a restart)
//! records nothing twice.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use quark_core::worker::{StatusMark, Transport, WorkerMessage};
use quark_core::{CoreError, EventId, Result};
use uuid::Uuid;

use crate::recorder::{Recorder, WorkerIdentity};

/// Parses one status line. `Ok(None)` for blank lines and `#` comments.
///
/// `<verb>[ corr=<id>][ [key=<slug>]]: <note>` maps by verb: `done` to
/// [`WorkerMessage::Done`] (the pull request is the first URL ending in
/// `/pull/<n>`, as firstmate finds it; any later ones are the rest of a
/// stack, in order), `needs-decision` or `ask` to
/// [`WorkerMessage::Ask`] (key `default` when none is stated, before the
/// colon or at the head of the note), `learned` to
/// [`WorkerMessage::Learned`], `artifact [path=<file>]` to
/// [`WorkerMessage::Artifact`] (also `[slug=...]`, `[kind=...]`; the note is
/// its title), `pr` (and its spellings) to
/// [`WorkerMessage::PullRequest`] — a link named while still working, not a
/// progress report, so it never starts a round — and any other verb to
/// [`WorkerMessage::Report`] with the verb as the state; a `blocked` report
/// keeps its stated key, because firstmate opens a decision for it. The verb
/// ends at the first space or `[`. A line starting with `{` is a JSON worker
/// message.
pub fn parse_status_line(line: &str) -> Result<Option<WorkerMessage>> {
    parse_status_line_in(line, None)
}

/// As [`parse_status_line`], for a worker whose worktree is a clone of
/// `repo` (its web URL, such as `https://github.com/o/r`, from
/// [`repo_web_url`]). Any line, not only `done`, records the pull requests
/// whose full URLs it gives, so one opened mid-task is tracked at once;
/// `pr: <url> <note>` says so explicitly. Only a `pr:` line with no URL may
/// use a short reference (`PR #12`, `r#12`, `o/r#12`), which then names
/// `repo`'s pull request. In any other line a number may as well be
/// another repo's pull request the worker only mentions, so it is only a
/// claim ([`pull_request_claims`]), which the forge has to confirm.
pub fn parse_status_line_in(line: &str, repo: Option<&str>) -> Result<Option<WorkerMessage>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    if line.starts_with('{') {
        return serde_json::from_str(line)
            .map(Some)
            .map_err(|e| CoreError::Invalid(format!("status line: {e}")));
    }
    let Some((head, note)) = line.split_once(':') else {
        return Err(CoreError::Invalid(format!(
            "status line has no `<state>:` prefix: {line}"
        )));
    };
    let verb = head
        .split('[')
        .next()
        .and_then(|h| h.split_whitespace().next())
        .unwrap_or("")
        .to_ascii_lowercase();
    if verb.is_empty() {
        return Err(CoreError::Invalid(format!(
            "status line has no state: {line}"
        )));
    }
    let mut key = key_token(head);
    let mut note = note.trim();
    if let Some(rest) = note.strip_prefix("[key=") {
        if let Some((k, after)) = rest.split_once(']') {
            if valid_key(k) {
                if key.is_none() {
                    key = Some(k.to_string());
                }
                note = after.trim();
            }
        }
    }
    let note = note.to_string();
    Ok(Some(match verb.as_str() {
        "done" => {
            let mut prs = pull_requests_in(&note).into_iter();
            WorkerMessage::Done {
                pull_request: prs.next(),
                more_pull_requests: prs.collect(),
                summary: if note.is_empty() { "done".into() } else { note },
            }
        }
        "needs-decision" | "ask" => WorkerMessage::Ask {
            key: key.unwrap_or_else(|| "default".into()),
            question: note,
        },
        "learned" => WorkerMessage::Learned { fact: note },
        "artifact" => match tag(head, "path") {
            Some(path) => WorkerMessage::Artifact {
                path,
                title: Some(note).filter(|n| !n.is_empty()),
                slug: tag(head, "slug"),
                kind: tag(head, "kind"),
            },
            None => {
                return Err(CoreError::Invalid(format!(
                    "an artifact line names its file: `artifact [path=docs/plan.md]: Title`, not {line}"
                )))
            }
        },
        "pr" | "pull-request" | "pull_request" => WorkerMessage::PullRequest {
            pull_requests: pull_requests_named(&note, repo),
            note,
        },
        _ => WorkerMessage::Report {
            key: if verb == "blocked" { key } else { None },
            state: verb,
            pull_requests: pull_requests_in(&note),
            note,
        },
    }))
}

/// The full pull request URLs in `note`; when it has none, the short
/// references that resolve against `repo`. In order and each once.
pub fn pull_requests_named(note: &str, repo: Option<&str>) -> Vec<String> {
    let urls = pull_requests_in(note);
    match repo {
        Some(repo) if urls.is_empty() => {
            let mut out: Vec<String> = Vec::new();
            for r in short_refs_in(note, repo).into_iter().filter(|r| !r.bare) {
                if !out.contains(&r.url) {
                    out.push(r.url);
                }
            }
            out
        }
        _ => urls,
    }
}

/// A pull request a message gives by number. The number alone does not say
/// it is the task's, or that it exists: the forge does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestClaim {
    /// The pull request, if the number is `repo`'s.
    pub url: String,
    /// The text opens with it, such as `PR #100 ready`: what the message is
    /// about, not one it refers to on the way (`built on PR #226`).
    pub leads: bool,
}

/// The pull requests `note` gives by number, as `repo`'s, in order and each
/// once: every short reference a `pr:` line may use, `PR100`, and `#100`
/// alone. A note with a full URL claims none: a number beside it is a
/// mention.
pub fn pull_request_claims(note: &str, repo: &str) -> Vec<PullRequestClaim> {
    let mut out: Vec<PullRequestClaim> = Vec::new();
    if !pull_requests_in(note).is_empty() {
        return out;
    }
    for r in short_refs_in(note, repo) {
        match out.iter_mut().find(|c| c.url == r.url) {
            Some(c) => c.leads |= r.leads,
            None => out.push(PullRequestClaim {
                url: r.url,
                leads: r.leads,
            }),
        }
    }
    out
}

/// A clone URL as the repo's web URL: `git@github.com:o/r.git`,
/// `ssh://git@github.com/o/r.git` and `https://github.com/o/r.git` are all
/// `https://github.com/o/r`. `None` for anything else, such as a path.
pub fn repo_web_url(remote: &str) -> Option<String> {
    let r = remote.trim();
    let (host, path) = if let Some(rest) = r
        .strip_prefix("https://")
        .or_else(|| r.strip_prefix("http://"))
        .or_else(|| r.strip_prefix("ssh://"))
        .or_else(|| r.strip_prefix("git://"))
    {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
        rest.split_once('/')?
    } else {
        // scp-like: [user@]host:owner/name
        let (head, path) = r.split_once(':')?;
        if head.contains('/') {
            return None;
        }
        (head.rsplit_once('@').map_or(head, |(_, h)| h), path)
    };
    // A port belongs to ssh, not to the web URL.
    let host = host.split(':').next()?;
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if host.is_empty() || owner.is_empty() || name.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("https://{host}/{owner}/{name}"))
}

/// Short pull request references to `repo` (`https://host/owner/name`):
/// `owner/name#12` and `name#12` for this repo, and `PR #12`, `PR 12` or
/// `pull request #12` unless a different repo is named right before it
/// (`tempo-api PR #140` in a tempo-ui worktree is not tempo-ui's #140).
/// `#12` alone is marked `bare`: it is as often an issue or a step.
fn short_refs_in(note: &str, repo: &str) -> Vec<ShortRef> {
    let mut out: Vec<ShortRef> = Vec::new();
    // The word after the references the note opens with.
    let mut lead = 0;
    let mut push = |n: &str, start: usize, end: usize, bare: bool, whose: bool| {
        let leads = start == lead && !bare && !whose;
        if leads {
            lead = end;
        }
        out.push(ShortRef {
            url: format!("{}/pull/{n}", repo.trim_end_matches('/')),
            leads,
            bare,
        });
    };
    let mut segs = repo.trim_end_matches('/').rsplitn(3, '/');
    let (name, owner) = match (segs.next(), segs.next()) {
        (Some(n), Some(o)) => (n.to_ascii_lowercase(), o.to_ascii_lowercase()),
        _ => return out,
    };
    let own = |t: &str| {
        let t = t.to_ascii_lowercase();
        t == name || t == format!("{owner}/{name}")
    };
    let digits = |s: &str| -> Option<String> {
        let n: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        let after = s[n.len()..].chars().next();
        (!n.is_empty() && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')).then_some(n)
    };
    // `PR #226's tooling` is about the tooling.
    let whose = |t: &str| t.contains('\'') || t.contains('\u{2019}');
    let trim = |t: &str| {
        t.trim_matches(|c: char| "()[]{}<>,;:.\"'`*".contains(c))
            .to_string()
    };
    let words: Vec<&str> = note.split_whitespace().collect();
    for (i, raw) in words.iter().enumerate() {
        let w = trim(raw);
        // `name#12`, `owner/name#12`: only this repo.
        if let Some((head, tail)) = w.split_once('#') {
            if !head.is_empty() && !head.eq_ignore_ascii_case("pr") {
                if let Some(n) = digits(tail) {
                    if own(head) {
                        push(&n, i, i + 1, false, whose(tail));
                    }
                }
                continue;
            }
            // `#12`, unless `PR` right before it already took it.
            let taken = i > 0 && {
                let before = trim(words[i - 1]);
                before.eq_ignore_ascii_case("pr") || before.eq_ignore_ascii_case("request")
            };
            if head.is_empty() && !taken {
                if let Some(n) = digits(tail) {
                    push(&n, i, i + 1, true, whose(tail));
                }
                continue;
            }
        }
        // `PR #12`, `PR#12`, `PR12`, `PR 12`, `pull request #12`.
        let (number, start) = if w.eq_ignore_ascii_case("pr") {
            (words.get(i + 1).map(|n| trim(n)), i)
        } else if let Some(rest) = w.strip_prefix("PR").or_else(|| w.strip_prefix("pr")) {
            (Some(rest.to_string()), i)
        } else if w.eq_ignore_ascii_case("request")
            && i > 0
            && trim(words[i - 1]).eq_ignore_ascii_case("pull")
        {
            (words.get(i + 1).map(|n| trim(n)), i - 1)
        } else {
            continue;
        };
        let Some(n) = number.and_then(|n| digits(n.strip_prefix('#').unwrap_or(&n))) else {
            continue;
        };
        let mut from = start;
        if start > 0 {
            let before = trim(words[start - 1]);
            let repo_like = before.contains('/') || before.contains('-') || before.contains('_');
            if own(&before) {
                from = start - 1;
            } else if repo_like {
                continue;
            }
        }
        let end = if w.bytes().any(|b| b.is_ascii_digit()) {
            i + 1
        } else {
            i + 2
        };
        push(&n, from, end, false, whose(words[end - 1]));
    }
    out
}

/// One short reference, as [`short_refs_in`] finds it.
struct ShortRef {
    url: String,
    /// Nothing but other references comes before it.
    leads: bool,
    /// `#12` alone.
    bare: bool,
}

/// The value of `[name=value]` stated before the colon.
fn tag(head: &str, name: &str) -> Option<String> {
    let open = format!("[{name}=");
    let start = head.find(&open)? + open.len();
    let len = head[start..].find(']')?;
    Some(head[start..start + len].trim().to_string()).filter(|v| !v.is_empty())
}

/// The `[key=<slug>]` stated before the colon.
fn key_token(head: &str) -> Option<String> {
    let start = head.find("[key=")? + "[key=".len();
    let len = head[start..].find(']')?;
    let k = &head[start..start + len];
    valid_key(k).then(|| k.to_string())
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Every `https?://...` URL ending in `/pull/<n>`, in order and each once,
/// as firstmate's fleet snapshot finds a pull request in a status log.
pub(crate) fn pull_requests_in(note: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(i) = note[from..].find("http") {
        let start = from + i;
        let tail = &note[start..];
        let scheme = ["https://", "http://"]
            .iter()
            .find(|s| tail.starts_with(**s))
            .map(|s| s.len());
        let mut next = start + 4;
        if let Some(scheme) = scheme {
            let end = tail
                .find(|c: char| c.is_whitespace() || c == ')' || c == '"' || c == ',')
                .unwrap_or(tail.len());
            let url = &tail[..end];
            // The longest prefix of the URL that ends in /pull/<digits>.
            let mut best = None;
            let mut at = scheme;
            while let Some(p) = url[at..].find("/pull/") {
                let digits_at = at + p + "/pull/".len();
                let n = url[digits_at..]
                    .bytes()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if n > 0 {
                    best = Some(&url[..digits_at + n]);
                }
                at = digits_at;
            }
            if let Some(b) = best {
                if !out.iter().any(|o| o == b) {
                    out.push(b.to_string());
                }
                next = start + end.max(4);
            }
        }
        from = next;
    }
    out
}

/// What one [`StatusFile::poll`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Polled {
    /// Lines recorded in the log.
    pub recorded: usize,
    /// Lines that did not parse; skipped with a warning.
    pub invalid: usize,
    /// The worker's generation was replaced. Its lines are still recorded;
    /// the caller should stop polling this file.
    pub replaced: bool,
}

/// One worker's status file and how far it has been read.
#[derive(Debug, Clone)]
pub struct StatusFile {
    path: PathBuf,
    who: WorkerIdentity,
    offset: u64,
    /// Cuts in place seen so far: each time a read starts below the
    /// cursor, the file was shortened and its next lines are new.
    epoch: u64,
    /// The length of a cut a delivery mark already adopted, so the
    /// next read does not count that same cut again.
    pending_cut_len: Option<u64>,
    repo: Option<String>,
}

impl StatusFile {
    /// A reader starting at the beginning of `path`.
    pub fn new(path: impl Into<PathBuf>, who: WorkerIdentity) -> Self {
        Self {
            path: path.into(),
            who: who.via_file(),
            offset: 0,
            epoch: 0,
            pending_cut_len: None,
            repo: None,
        }
    }

    /// Short pull request references (`PR #12`) in this worker's lines
    /// name `repo`'s pull requests: its worktree's web URL, from
    /// [`repo_web_url`].
    pub fn with_repo(mut self, repo: Option<String>) -> Self {
        self.repo = repo;
        self
    }

    /// Bytes consumed so far; only whole lines are consumed.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Records every complete line past the cursor. A missing file is
    /// empty; a file shorter than the cursor was replaced and is read from
    /// the start. Stops without advancing on a log failure, so the next
    /// poll retries the same line.
    pub async fn poll(&mut self, recorder: &Recorder) -> Result<Polled> {
        let read = self.read_new()?;
        self.poll_read(read, recorder).await
    }

    /// The file as it stands now: identity and length. `None` when it is
    /// missing or its identity cannot be read. A file shorter than the
    /// cursor was cut before this mark: adopt the cut here, so the
    /// mark guards the cut file's lines and the next read does not
    /// count the same cut again.
    pub fn mark(&mut self) -> Option<StatusMark> {
        let md = std::fs::metadata(&self.path).ok()?;
        // Count a cut only when the file is shorter than the cut
        // already adopted: two marks before the next read see the
        // same cut, and counting it twice would make lines already
        // in the file look newer than the first mark.
        if md.len() < self.offset && self.pending_cut_len.is_none_or(|len| md.len() < len) {
            self.epoch += 1;
            self.pending_cut_len = Some(md.len());
        }
        Some(StatusMark {
            identity: identity_of(&md)?,
            len: md.len(),
            epoch: self.epoch,
        })
    }

    /// Records that a delivery mark on a file read elsewhere adopted a
    /// cut at `len`, so the next read does not count that same cut.
    /// Returns the reader's epoch after adopting it. A cut at or
    /// above one already adopted is not counted again.
    pub fn adopt_cut(&mut self, len: u64) -> u64 {
        if self.pending_cut_len.is_none_or(|adopted| len < adopted) {
            self.epoch += 1;
            self.pending_cut_len = Some(len);
        }
        self.epoch
    }

    /// Cuts in place seen so far, for a delivery mark read elsewhere.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The file's path, as the worker writes it.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// As [`StatusFile::poll`], with the file read elsewhere (such as on a
    /// worker host): `start` is where `bytes` begin, from
    /// [`StatusFile::offset`] or `0` when the file was replaced, and
    /// `identity` names that file (`None` when it could not be read, so
    /// lines then carry no position and answer as before).
    pub async fn poll_read(
        &mut self,
        (start, bytes, identity): (u64, Vec<u8>, Option<String>),
        recorder: &Recorder,
    ) -> Result<Polled> {
        // Reading from below the cursor means the file was cut in place:
        // the lines that follow belong to a new epoch, not to the old
        // contents a delivery mark may still name by length. A cut a
        // delivery mark already adopted is not counted again, unless
        // the file was cut again below that length.
        if start < self.offset
            && self
                .pending_cut_len
                .is_none_or(|len| start + (bytes.len() as u64) < len)
        {
            self.epoch += 1;
        }
        // The adopted cut is spent by this read, however the file has
        // since grown: a later cut above the old length must count
        // again, so the old length does not stay behind.
        self.pending_cut_len = None;
        self.offset = start;
        let mut polled = Polled::default();
        let mut at = start;
        let mut rest = &bytes[..];
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            let raw = &rest[..end];
            let line = String::from_utf8_lossy(raw);
            match parse_status_line_in(&line, self.repo.as_deref()) {
                Ok(None) => {}
                Ok(Some(message)) => {
                    let id = line_id(&self.who, at, raw);
                    // The line's end in the file as read: at or below a
                    // delivery's mark means it was already there when the
                    // message was typed.
                    let mut envelope = self.who.envelope(Transport::File, message);
                    if let Some(identity) = &identity {
                        envelope.file = Some(StatusMark {
                            identity: identity.clone(),
                            len: at + end as u64 + 1,
                            epoch: self.epoch,
                        });
                    }
                    match recorder.receive_as(id, envelope).await {
                        Ok(_) => polled.recorded += 1,
                        Err(CoreError::Refused(_)) => {
                            polled.recorded += 1;
                            polled.replaced = true;
                        }
                        Err(CoreError::Invalid(msg)) => {
                            tracing::warn!(path = %self.path.display(), "skipped status line: {msg}");
                            polled.invalid += 1;
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => {
                    tracing::warn!(path = %self.path.display(), "skipped status line: {e}");
                    polled.invalid += 1;
                }
            }
            at += end as u64 + 1;
            self.offset = at;
            rest = &rest[end + 1..];
        }
        Ok(polled)
    }

    /// Where reading starts, the bytes from there to the end, and the
    /// file's identity.
    fn read_new(&self) -> Result<(u64, Vec<u8>, Option<String>)> {
        let mut file = match std::fs::File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, Vec::new(), None)),
            Err(e) => return Err(io(&self.path, e)),
        };
        let md = file.metadata().map_err(|e| io(&self.path, e))?;
        let start = if md.len() < self.offset {
            0
        } else {
            self.offset
        };
        file.seek(SeekFrom::Start(start))
            .map_err(|e| io(&self.path, e))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| io(&self.path, e))?;
        Ok((start, bytes, identity_of(&md)))
    }

    /// Polls every `every` until the worker is replaced or the task is gone.
    /// Log failures are retried on the next tick.
    pub fn spawn(
        mut self,
        recorder: Arc<Recorder>,
        every: Duration,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                match self.poll(&recorder).await {
                    Ok(p) if p.replaced => return,
                    Ok(_) => {}
                    Err(CoreError::NotFound(_)) => return,
                    Err(e) => tracing::warn!(path = %self.path.display(), "status file: {e}"),
                }
            }
        })
    }
}

/// A file's identity, device and inode: a replaced file has a new one,
/// a cut-in-place file keeps its own.
#[cfg(unix)]
fn identity_of(md: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("{}:{}", md.dev(), md.ino()))
}

#[cfg(not(unix))]
fn identity_of(_md: &std::fs::Metadata) -> Option<String> {
    None
}

fn io(path: &std::path::Path, e: std::io::Error) -> CoreError {
    CoreError::Backend(format!("{}: {e}", path.display()))
}

/// A stable id for the line at `offset`: FNV-1a over the identity, offset
/// and bytes, as a UUIDv8. Stable across processes and Rust versions.
fn line_id(who: &WorkerIdentity, offset: u64, line: &[u8]) -> EventId {
    const BASIS: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013b;
    let mut h = BASIS;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u128::from(*b);
            h = h.wrapping_mul(PRIME);
        }
    };
    feed(b"quark-worker/status-line\0");
    feed(who.task.as_str().as_bytes());
    feed(b"\0");
    feed(who.generation.as_bytes());
    feed(b"\0");
    feed(&offset.to_le_bytes());
    feed(line);
    EventId(Uuid::new_v8(h.to_be_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::tests::setup;
    use quark_core::worker::WorkerEnvelope;
    use std::io::Write;

    fn parse(line: &str) -> WorkerMessage {
        parse_status_line(line).unwrap().unwrap()
    }

    const REPO: &str = "https://github.com/acme/tempo-api";

    fn named(line: &str) -> Vec<String> {
        parse_status_line_in(line, Some(REPO))
            .unwrap()
            .unwrap()
            .mentioned_pull_requests()
    }

    fn pr(n: u32) -> String {
        format!("{REPO}/pull/{n}")
    }

    #[test]
    fn any_line_records_the_pull_requests_it_names() {
        // Tempo's dev3 task wrote these, and Quark recorded neither.
        assert_eq!(
            named(
                "working: fix PR https://github.com/acme/tempo-data-plane/pull/306 opened \
                 (3930427f); just check running"
            ),
            vec!["https://github.com/acme/tempo-data-plane/pull/306".to_string()]
        );
        assert_eq!(
            named(
                "working: this task's pull requests (bottom first): \
                 https://github.com/acme/r/pull/306 (engine), https://github.com/acme/r/pull/305 (flip)"
            ),
            vec![
                "https://github.com/acme/r/pull/306".to_string(),
                "https://github.com/acme/r/pull/305".to_string()
            ]
        );
        assert_eq!(
            parse("pr: https://github.com/o/r/pull/9 opened, checks running"),
            WorkerMessage::PullRequest {
                note: "https://github.com/o/r/pull/9 opened, checks running".into(),
                pull_requests: vec!["https://github.com/o/r/pull/9".into()],
            }
        );
        // A blocked report keeps its pull request too.
        assert_eq!(
            named(&format!("blocked: {} waits on a team review", pr(306))),
            vec![pr(306)]
        );
        assert!(named("working: running the tests").is_empty());
    }

    #[test]
    fn a_pr_lines_short_references_resolve_against_the_worktrees_repo() {
        assert_eq!(named("pr: PR #107 open, waiting for checks"), vec![pr(107)]);
        assert_eq!(named("pr: PR 44 merged as 38cf7299"), vec![pr(44)]);
        assert_eq!(named("pr: PR#12 merged"), vec![pr(12)]);
        assert_eq!(named("pr: PR12 merged"), vec![pr(12)]);
        assert_eq!(named("pr: pull request #8 squash-merged"), vec![pr(8)]);
        assert_eq!(named("pr: pushed da813a6 to tempo-api#612"), vec![pr(612)]);
        assert_eq!(named("pr: merged acme/tempo-api#140."), vec![pr(140)]);
        // Another repo's, or a bare number, is not this repo's.
        assert!(named("pr: waiting on tempo-ui PR #60").is_empty());
        assert!(named("pr: rebased on acme/tempo-ui#61").is_empty());
        assert!(named("pr: step #3 of 5, PRs pending").is_empty());
        assert!(named("pr: PR review next").is_empty());
        // The repo's own name before `PR` is fine.
        assert_eq!(named("pr: tempo-api PR #146 green"), vec![pr(146)]);
        // With a full URL, a number beside it is only a mention.
        assert_eq!(
            named(&format!("pr: {} based on PR #140", pr(146))),
            vec![pr(146)]
        );
        // With no repo known, short forms name nothing.
        assert!(parse("pr: PR #107 merged")
            .mentioned_pull_requests()
            .is_empty());
    }

    #[test]
    fn a_number_in_any_note_is_a_claim() {
        let claims = |note: &str| -> Vec<(String, bool)> {
            pull_request_claims(note, REPO)
                .into_iter()
                .map(|c| (c.url, c.leads))
                .collect()
        };
        for note in [
            "PR100",
            "PR #100",
            "PR 100 ready, checks green",
            "pull request #100",
            "tempo-api#100 up",
            "tempo-api PR #100 up",
        ] {
            assert_eq!(claims(note), vec![(pr(100), true)], "{note}");
        }
        assert_eq!(
            claims("PR #100, PR #101 stacked on PR #99"),
            vec![(pr(100), true), (pr(101), true), (pr(99), false)]
        );
        // Referred to, or perhaps an issue.
        for note in [
            "opened PR #100",
            "PR #100's tooling now works",
            "#100 fixed",
            "fixes #100",
        ] {
            assert_eq!(claims(note), vec![(pr(100), false)], "{note}");
        }
        assert!(claims("pinned in tempo-ui PR #230").is_empty());
        assert!(claims("PROTOCOL9 and PRs pending").is_empty());
        assert!(claims(&format!("{} follows PR #226", pr(231))).is_empty());
    }

    #[test]
    fn a_number_in_prose_names_no_pull_request() {
        // quark#687: these meant another repo's pull requests, and each made
        // an entry in the task's own repo that never resolved.
        for line in [
            "working: starting from PR #226's tooling",
            "working: PR #107 open, waiting for checks",
            "blocked: waiting on tempo-api#612",
            "done: pinned in PR #230",
            "done: merged acme/tempo-api#140",
        ] {
            assert!(named(line).is_empty(), "{line}");
        }
        assert_eq!(
            named(&format!("done: {} follows PR #226", pr(231))),
            vec![pr(231)]
        );
    }

    #[test]
    fn clone_urls_become_web_urls() {
        for remote in [
            "git@github.com:acme/tempo-api.git",
            "git@github.com:acme/tempo-api",
            "ssh://git@github.com/acme/tempo-api.git",
            "ssh://git@github.com:22/acme/tempo-api.git",
            "https://github.com/acme/tempo-api.git\n",
            "https://x-access-token:t@github.com/acme/tempo-api",
        ] {
            assert_eq!(repo_web_url(remote).as_deref(), Some(REPO), "{remote}");
        }
        assert_eq!(repo_web_url("/Users/m/src/tempo-api"), None);
        assert_eq!(repo_web_url("https://github.com/acme"), None);
    }

    #[test]
    fn parses_artifact_lines() {
        assert_eq!(
            parse("artifact [path=docs/plan.md] [slug=plan]: Migration plan"),
            WorkerMessage::Artifact {
                path: "docs/plan.md".into(),
                title: Some("Migration plan".into()),
                slug: Some("plan".into()),
                kind: None,
            }
        );
        assert_eq!(
            parse("artifact [path=shot.png] [kind=image]:"),
            WorkerMessage::Artifact {
                path: "shot.png".into(),
                title: None,
                slug: None,
                kind: Some("image".into()),
            }
        );
        assert!(parse_status_line("artifact: no file named").is_err());
    }

    #[test]
    fn parses_firstmate_status_lines() {
        assert_eq!(
            parse("blocked: staging token expired"),
            WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "blocked".into(),
                note: "staging token expired".into(),
                key: None,
            }
        );
        assert_eq!(
            parse("blocked: [key=creds] staging token expired"),
            WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "blocked".into(),
                note: "staging token expired".into(),
                key: Some("creds".into()),
            }
        );
        assert_eq!(
            parse("done: PR https://github.com/o/r/pull/12. checks green"),
            WorkerMessage::Done {
                summary: "PR https://github.com/o/r/pull/12. checks green".into(),
                pull_request: Some("https://github.com/o/r/pull/12".into()),
                more_pull_requests: vec![],
            }
        );
        // A stack names every pull request, bottom first.
        assert_eq!(
            parse(
                "done: stack https://github.com/o/r/pull/20, then \
                 https://github.com/o/r/pull/21 (on #20); https://github.com/o/r/pull/20"
            )
            .pull_requests(),
            vec![
                "https://github.com/o/r/pull/20".to_string(),
                "https://github.com/o/r/pull/21".to_string()
            ]
        );
        let ask = |key: &str| WorkerMessage::Ask {
            key: key.into(),
            question: "REST or gRPC?".into(),
        };
        assert_eq!(
            parse("needs-decision [key=api-shape]: REST or gRPC?"),
            ask("api-shape")
        );
        assert_eq!(
            parse("needs-decision: [key=api-shape] REST or gRPC?"),
            ask("api-shape")
        );
        assert_eq!(
            parse("needs-decision corr=0123456789abcdef [key=api-shape]: REST or gRPC?"),
            ask("api-shape")
        );
        assert_eq!(parse("ask: REST or gRPC?"), ask("default"));
        assert_eq!(
            parse("learned: tests need tmux"),
            WorkerMessage::Learned {
                fact: "tests need tmux".into()
            }
        );
        assert_eq!(
            parse(r#"{"tool": "signal", "signal": "turn_end"}"#),
            WorkerMessage::Signal {
                signal: "turn_end".into()
            }
        );
        assert_eq!(parse_status_line("  ").unwrap(), None);
        assert_eq!(parse_status_line("# comment").unwrap(), None);
        assert!(parse_status_line("no colon here").is_err());
    }

    #[tokio::test]
    async fn polls_whole_lines_once() {
        let (rec, log, _) = setup();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t1.status");
        let mut sf = StatusFile::new(&path, WorkerIdentity::new("t1", "g2"));
        assert_eq!(sf.poll(&rec).await.unwrap(), Polled::default());

        let mut f = std::fs::File::create(&path).unwrap();
        write!(f, "working: start\nnot a line\nlearned: half").unwrap();
        let p = sf.poll(&rec).await.unwrap();
        assert_eq!((p.recorded, p.invalid), (1, 1));
        assert_eq!(sf.offset(), "working: start\nnot a line\n".len() as u64);

        writeln!(f, " a fact").unwrap();
        assert_eq!(sf.poll(&rec).await.unwrap().recorded, 1);
        assert_eq!(sf.poll(&rec).await.unwrap().recorded, 0);
        assert_eq!(log.events().len(), 2);
        let last: WorkerEnvelope = log.events()[1].decode().unwrap();
        assert_eq!(last.via, Transport::File);
        assert_eq!(
            last.message,
            WorkerMessage::Learned {
                fact: "half a fact".into()
            }
        );

        // A restart rereads from the start and records nothing new.
        let mut again = StatusFile::new(&path, WorkerIdentity::new("t1", "g2"));
        assert_eq!(again.poll(&rec).await.unwrap().recorded, 2);
        assert_eq!(log.events().len(), 2);
    }

    #[tokio::test]
    async fn a_cut_after_the_file_grew_past_the_cursor_counts_again() {
        let (rec, _, _) = setup();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t1.status");
        let mut sf = StatusFile::new(&path, WorkerIdentity::new("t1", "g2"));
        std::fs::write(&path, "working: a long line that the first poll consumes\n").unwrap();
        sf.poll(&rec).await.unwrap();
        // Cut, adopted by a mark.
        std::fs::write(&path, "working: a\n").unwrap();
        assert_eq!(sf.mark().unwrap().epoch, 1);
        // Grow past the cursor, then read: the adopted cut is spent.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "working: enough more to pass the old cursor").unwrap();
        writeln!(f, "working: and then some more").unwrap();
        drop(f);
        sf.poll(&rec).await.unwrap();
        // A later cut above the adopted length counts as a new cut.
        std::fs::write(&path, "working: cut again, still short of the cursor\n").unwrap();
        assert_eq!(sf.mark().unwrap().epoch, 2);
    }

    #[tokio::test]
    async fn replaced_worker_stops_the_reader() {
        let (rec, log, _) = setup();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t1.status");
        std::fs::write(&path, "working: old worker\n").unwrap();
        let sf = StatusFile::new(&path, WorkerIdentity::new("t1", "g1"));
        sf.spawn(rec, Duration::from_millis(5)).await.unwrap();
        assert_eq!(log.events().len(), 1);
    }
}
