//! Incremental reads of an append-only session log.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

use crate::{ApiError, RateLimit, SessionFormat, TranscriptEntry, TranscriptRole};

/// Most bytes one [`read_from`] call consumes; the next call continues from
/// `next_offset`, so a large backlog is projected over several ticks.
pub const MAX_BATCH_BYTES: u64 = 4 * 1024 * 1024;

/// What one read found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadBatch {
    /// Entries in log order, each with the byte offset of the line it came from.
    pub entries: Vec<(u64, TranscriptEntry)>,
    /// Offset to pass on the next call. Always at a line boundary: a line the
    /// harness is still writing is left for the next read.
    pub next_offset: u64,
    /// `true` when the file was shorter than `offset`, so it was replaced or
    /// truncated and was read again from the start.
    pub restarted: bool,
    /// Complete lines that were not JSON.
    pub malformed: usize,
    /// The rate limit the agent is stopped at: the last one the read found,
    /// when the read reached the end of the log and the agent wrote nothing
    /// of its own after it. A limit the agent already worked past is not
    /// reported.
    pub rate_limit: Option<RateLimit>,
    /// The passing API error the agent's last turn ended on, by the same
    /// rule as `rate_limit`.
    pub api_error: Option<ApiError>,
    /// The refused sign-in the agent's last turn ended on, by the same rule
    /// as `rate_limit`: the agent cannot work until it is signed in again.
    pub auth_error: Option<ApiError>,
    /// The read found something the agent itself wrote (a reply, thinking
    /// or a tool call), so it is working.
    pub agent_wrote: bool,
}

/// Parses complete lines appended to `path` since byte `offset`.
pub fn read_from(path: &Path, offset: u64, format: SessionFormat) -> io::Result<ReadBatch> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut pos = offset;
    let restarted = len < offset;
    if restarted {
        pos = 0;
    }
    file.seek(SeekFrom::Start(pos))?;
    let mut batch = read_lines(BufReader::new(file), pos, format)?;
    batch.restarted = restarted;
    Ok(batch)
}

/// [`read_from`] over bytes already read from a log (on a worker host):
/// `bytes` is the log from byte `start` on.
pub fn read_bytes(bytes: &[u8], start: u64, format: SessionFormat) -> ReadBatch {
    read_lines(bytes, start, format).expect("reading memory")
}

fn read_lines(
    mut reader: impl BufRead,
    mut pos: u64,
    format: SessionFormat,
) -> io::Result<ReadBatch> {
    let mut batch = ReadBatch::default();
    let mut line = Vec::new();
    let start = pos;
    let mut at_end = false;
    while pos - start < MAX_BATCH_BYTES {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 || line.last() != Some(&b'\n') {
            at_end = true;
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if !text.is_empty() {
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(v) => {
                    let entries = format.parse_value(&v);
                    if let Some(limit) = format.rate_limit(&v) {
                        batch.rate_limit = Some(limit);
                        batch.api_error = None;
                        batch.auth_error = None;
                    } else if let Some(error) = format.auth_error(&v) {
                        batch.auth_error = Some(error);
                        batch.rate_limit = None;
                        batch.api_error = None;
                    } else if let Some(error) = format.api_error(&v) {
                        batch.api_error = Some(error);
                        batch.rate_limit = None;
                        batch.auth_error = None;
                    } else if entries.iter().any(|e| {
                        // Ending a turn is not writing: Codex ends one after
                        // an API error too.
                        !e.turn_end
                            && matches!(
                                e.role,
                                TranscriptRole::Assistant
                                    | TranscriptRole::Thinking
                                    | TranscriptRole::ToolCall
                            )
                    }) {
                        batch.rate_limit = None;
                        batch.api_error = None;
                        batch.auth_error = None;
                        batch.agent_wrote = true;
                    }
                    batch.entries.extend(entries.into_iter().map(|e| (pos, e)));
                }
                Err(_) => batch.malformed += 1,
            }
        }
        pos += n as u64;
    }
    if !at_end {
        batch.rate_limit = None;
        batch.api_error = None;
        batch.auth_error = None;
    }
    batch.next_offset = pos;
    Ok(batch)
}

/// What the harness recorded taking from its input ([`SessionFormat::input`])
/// in the complete lines of `path` after byte `offset`, in log order. A file
/// shorter than `offset` was replaced, and is read from its start.
pub fn read_inputs(path: &Path, offset: u64, format: SessionFormat) -> io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let start = if file.metadata()?.len() < offset {
        0
    } else {
        offset
    };
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut inputs = Vec::new();
    let mut read = 0;
    while read < MAX_BATCH_BYTES {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 || line.last() != Some(&b'\n') {
            break;
        }
        read += n as u64;
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) {
            inputs.extend(format.input(&v));
        }
    }
    Ok(inputs)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const USER: &str = r#"{"type":"user","message":{"role":"user","content":"hello"}}"#;
    const REPLY: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#;

    #[test]
    fn reads_only_complete_lines_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let mut f = File::create(&path).unwrap();
        write!(f, "{USER}\n{}", &REPLY[..20]).unwrap();
        f.flush().unwrap();

        let first = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.entries[0].1.role, TranscriptRole::User);
        assert_eq!(first.next_offset, USER.len() as u64 + 1);

        writeln!(f, "{}", &REPLY[20..]).unwrap();
        f.flush().unwrap();
        let second = read_from(&path, first.next_offset, SessionFormat::Claude).unwrap();
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].0, first.next_offset);
        assert_eq!(second.entries[0].1.text, "hi");
        assert!(!second.restarted);

        let none = read_from(&path, second.next_offset, SessionFormat::Claude).unwrap();
        assert!(none.entries.is_empty());
        assert_eq!(none.next_offset, second.next_offset);
    }

    #[test]
    fn bytes_read_elsewhere_parse_like_the_file() {
        let log = format!("{USER}\n{REPLY}\n{}", &REPLY[..20]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, &log).unwrap();
        let from_file = read_from(&path, 0, SessionFormat::Claude).unwrap();
        let from_bytes = read_bytes(log.as_bytes(), 0, SessionFormat::Claude);
        assert_eq!(from_bytes, from_file);
        // From an offset: the bytes start there, offsets stay the file's.
        let at = USER.len() as u64 + 1;
        let rest = read_bytes(&log.as_bytes()[at as usize..], at, SessionFormat::Claude);
        assert_eq!(rest.entries.len(), 1);
        assert_eq!(rest.entries[0].0, at);
        assert_eq!(rest.next_offset, from_file.next_offset);
    }

    #[test]
    fn reads_what_each_harness_took_from_its_input() {
        let dir = tempfile::tempdir().unwrap();
        // Claude Code: a user line, then input queued during the turn.
        let claude = dir.path().join("claude.jsonl");
        let queued = r#"{"type":"queue-operation","operation":"enqueue","content":"Wake p#2: 1 item needs your judgment."}"#;
        std::fs::write(
            &claude,
            format!("{USER}\n{REPLY}\n{queued}\n{{\"type\":\"us"),
        )
        .unwrap();
        assert_eq!(
            read_inputs(&claude, 0, SessionFormat::Claude).unwrap(),
            ["hello", "Wake p#2: 1 item needs your judgment."]
        );
        // Only what was appended after the offset counts.
        let after = USER.len() as u64 + 1;
        assert_eq!(
            read_inputs(&claude, after, SessionFormat::Claude).unwrap(),
            ["Wake p#2: 1 item needs your judgment."]
        );
        // A log replaced by a shorter one is read from its start.
        assert_eq!(
            read_inputs(&claude, 10_000, SessionFormat::Claude)
                .unwrap()
                .len(),
            2
        );

        // Codex: both the form before 0.169 and the one since.
        let codex = dir.path().join("rollout.jsonl");
        let old = r#"{"timestamp":"t","type":"event_msg","payload":{"type":"user_message","message":"Wake p#3: old form"}}"#;
        let new = r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"Wake p#4: new form"}]}}}"#;
        let injected = r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>"}]}}"#;
        std::fs::write(&codex, format!("{old}\n{injected}\n{new}\n")).unwrap();
        assert_eq!(
            read_inputs(&codex, 0, SessionFormat::Codex).unwrap(),
            ["Wake p#3: old form", "Wake p#4: new form"]
        );
    }

    #[test]
    fn restarts_when_the_file_shrank() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{USER}\n")).unwrap();
        let batch = read_from(&path, 10_000, SessionFormat::Claude).unwrap();
        assert!(batch.restarted);
        assert_eq!(batch.entries.len(), 1);
    }

    #[test]
    fn counts_malformed_lines_and_moves_past_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{{broken\n{USER}\n")).unwrap();
        let batch = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert_eq!(batch.malformed, 1);
        assert_eq!(batch.entries.len(), 1);
    }

    const LIMITED: &str = r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"You've hit your session limit"}]}}"#;

    #[test]
    fn reports_a_rate_limit_the_agent_is_stopped_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{USER}\n{REPLY}\n{LIMITED}\n{USER}\n")).unwrap();
        let batch = read_from(&path, 0, SessionFormat::Claude).unwrap();
        let limit = batch.rate_limit.expect("a rate limit");
        assert_eq!(
            limit.message.as_deref(),
            Some("You've hit your session limit")
        );
        // The harness's own message still reaches the transcript.
        assert_eq!(batch.entries.len(), 4);

        let none = read_from(&path, batch.next_offset, SessionFormat::Claude).unwrap();
        assert_eq!(none.rate_limit, None);
    }

    #[test]
    fn a_rate_limit_the_agent_worked_past_is_not_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{LIMITED}\n{USER}\n{REPLY}\n")).unwrap();
        let batch = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert_eq!(batch.rate_limit, None);
    }

    const SIGNED_OUT: &str = r#"{"type":"assistant","isApiErrorMessage":true,"error":"authentication_failed","message":{"role":"assistant","content":[{"type":"text","text":"Invalid API key · Please run /login"}]}}"#;

    #[test]
    fn reports_a_refused_sign_in_the_agent_is_stopped_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{USER}\n{REPLY}\n{USER}\n{SIGNED_OUT}\n")).unwrap();
        let batch = read_from(&path, 0, SessionFormat::Claude).unwrap();
        let e = batch.auth_error.expect("a refused sign-in");
        assert_eq!(
            e.message.as_deref(),
            Some("Invalid API key · Please run /login")
        );
        assert_eq!(batch.api_error, None);

        // A steer typed at the stopped agent is not the agent working.
        let more = format!("{USER}\n");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(more.as_bytes()))
            .unwrap();
        let typed = read_from(&path, batch.next_offset, SessionFormat::Claude).unwrap();
        assert!(!typed.agent_wrote);

        std::fs::write(&path, format!("{SIGNED_OUT}\n{USER}\n{REPLY}\n")).unwrap();
        let past = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert_eq!(past.auth_error, None);
        assert!(past.agent_wrote);
    }

    const SLEPT: &str = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"API Error: Your computer went to sleep mid-response."}]}}"#;

    #[test]
    fn reports_an_api_error_the_agent_is_stopped_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{USER}\n{REPLY}\n{SLEPT}\n")).unwrap();
        let batch = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert!(batch.api_error.is_some());
        assert_eq!(batch.rate_limit, None);

        std::fs::write(&path, format!("{SLEPT}\n{USER}\n{REPLY}\n")).unwrap();
        let past = read_from(&path, 0, SessionFormat::Claude).unwrap();
        assert_eq!(past.api_error, None);
    }
}
