use std::path::{Path, PathBuf};

use quark_transcript::{
    codex_one_offs, is_codex_one_off, locate, read_from, SessionFormat, SessionRoots, ToolKind,
    TranscriptEntry, TranscriptRole,
};

use TranscriptRole::{Assistant, Thinking, ToolCall, ToolResult, User};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn parse(format: SessionFormat, name: &str) -> Vec<TranscriptEntry> {
    let batch = read_from(&fixture(name), 0, format).unwrap();
    assert_eq!(batch.malformed, 0);
    batch.entries.into_iter().map(|(_, e)| e).collect()
}

/// Kind and title of each tool call's summary.
fn tools(entries: &[TranscriptEntry]) -> Vec<(ToolKind, &str)> {
    entries
        .iter()
        .filter(|e| e.role == ToolCall)
        .map(|e| {
            let t = e.tool.as_ref().expect("every tool call has a summary");
            (t.kind, t.title.as_str())
        })
        .collect()
}

fn shape(entries: &[TranscriptEntry]) -> Vec<(TranscriptRole, &str, Option<&str>, bool)> {
    entries
        .iter()
        .map(|e| (e.role, e.text.as_str(), e.tool_name.as_deref(), e.is_error))
        .collect()
}

#[test]
fn claude_session_log() {
    let entries = parse(SessionFormat::Claude, "claude.jsonl");
    assert_eq!(
        shape(&entries),
        vec![
            (User, "Fix #42 and add tests for the parser", None, false),
            (Thinking, "Read the parser first.", None, false),
            (
                ToolCall,
                r#"{"file_path":"src/parser.rs"}"#,
                Some("Read"),
                false
            ),
            (ToolResult, "fn parse() {}", None, false),
            (ToolCall, r#"{"command":"cargo test"}"#, Some("Bash"), false),
            (ToolResult, "1 failed", None, true),
            (
                Assistant,
                "The test fails on empty input; fixing it now.",
                None,
                false
            ),
        ]
    );
    assert_eq!(entries[2].tool_call_id.as_deref(), Some("toolu_1"));
    assert_eq!(entries[3].tool_call_id.as_deref(), Some("toolu_1"));
    assert_eq!(entries[0].ts.as_deref(), Some("2026-10-02T10:00:01.000Z"));
    assert_eq!(
        tools(&entries),
        vec![
            (ToolKind::Read, "Read src/parser.rs"),
            (ToolKind::Shell, "Run cargo test")
        ]
    );
    assert!(entries
        .iter()
        .all(|e| (e.role == ToolCall) == e.tool.is_some()));
}

#[test]
fn codex_rollout() {
    let entries = parse(SessionFormat::Codex, "codex.jsonl");
    assert_eq!(
        shape(&entries),
        vec![
            (User, "Fix #42 and add tests for the parser", None, false),
            (Thinking, "**Reading the parser**", None, false),
            (
                ToolCall,
                r#"{"command":["cargo","test"]}"#,
                Some("shell"),
                false
            ),
            (ToolResult, "1 failed", None, false),
            (
                ToolCall,
                "*** Begin Patch\n*** End Patch",
                Some("apply_patch"),
                false
            ),
            (ToolResult, "Success.", None, false),
            (Assistant, "Fixed the empty-input case.", None, false),
        ]
    );
    assert_eq!(entries[2].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(entries[3].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(
        tools(&entries),
        vec![
            (ToolKind::Shell, "Run cargo test"),
            (ToolKind::Edit, "Apply a patch")
        ]
    );
}

/// Codex 0.16x records the user's words as an `item_completed` `UserMessage`
/// instead of a `user_message` event, and its agent messages as items too.
/// Each `task_complete` ends a turn, also one whose last step was a tool call
/// and whose final message is empty.
#[test]
fn codex_item_rollout() {
    let entries = parse(SessionFormat::Codex, "codex-items.jsonl");
    assert_eq!(
        shape(&entries),
        vec![
            (User, "Start on the do next list", None, false),
            (Assistant, "Starting the source refresh.", None, false),
            (Assistant, "", None, false),
            (User, "Wake p#65: 1 item needs your judgment.", None, false),
            (
                ToolCall,
                r#"text(await tools.mcp__quark_coordinator__tell_user({text:"PR #46 merged."}))"#,
                Some("exec"),
                false
            ),
            (ToolResult, "Told the user.", None, false),
            (Assistant, "", None, false),
        ]
    );
    let ends: Vec<usize> = (0..entries.len())
        .filter(|&i| entries[i].turn_end)
        .collect();
    assert_eq!(ends, vec![2, 6]);
    assert_eq!(entries[6].ts.as_deref(), Some("2026-11-16T22:29:05.987Z"));
    assert_eq!(entries[0].ts.as_deref(), Some("2026-11-15T23:17:42.421Z"));
}

/// Recorded from Codex 0.171: `/compact` typed with instructions is a
/// message to the model, which answers it, and the rollout holds no
/// compaction.
#[test]
fn codex_takes_a_compact_with_instructions_for_a_message() {
    let entries = parse(SessionFormat::Codex, "codex-compact-as-prompt.jsonl");
    let users: Vec<&str> = entries
        .iter()
        .filter(|e| e.role == User)
        .map(|e| e.text.as_str())
        .collect();
    assert_eq!(users.len(), 2);
    assert!(users[0].starts_with("Engine note: Your context holds about 28k tokens"));
    assert!(users[1].starts_with("/compact Keep the user's standing rules and preferences"));
    assert!(entries.iter().all(|e| e.role != TranscriptRole::Compaction));
    // The model replied to it: a turn like any other.
    assert_eq!(entries.last().map(|e| e.turn_end), Some(true));
    assert!(entries.iter().filter(|e| e.role == Assistant).count() >= 3);
}

/// Recorded from Codex 0.171: a bare `/compact` leaves a `compacted` line
/// with the size of the conversation it replaced, no user message and (the
/// summary being kept on OpenAI's side) no summary text.
#[test]
fn codex_records_a_bare_compact_as_a_compaction() {
    let entries = parse(SessionFormat::Codex, "codex-compacted.jsonl");
    let at = entries
        .iter()
        .position(|e| e.role == TranscriptRole::Compaction)
        .expect("a compaction entry");
    let c = &entries[at];
    assert_eq!(c.text, "Codex compacted the conversation at 30k tokens");
    assert_eq!(c.ts.as_deref(), Some("2026-12-05T15:11:45.614Z"));
    let info = c.compaction.as_ref().unwrap();
    assert_eq!(info.harness, "Codex");
    assert_eq!(info.tokens_before, Some(29_511));
    assert!(entries
        .iter()
        .all(|e| e.role != TranscriptRole::CompactionSummary));
    // Its task ends like a turn, and the next message is the user's.
    assert!(entries[at + 1].turn_end);
    assert_eq!(entries[at + 2].role, User);
    assert!(entries[at + 2].text.starts_with("Run `sleep 25`"));
    assert!(entries[..at].iter().all(|e| e.role != User));
}

#[test]
fn pi_session_log() {
    let entries = parse(SessionFormat::Pi, "pi.jsonl");
    assert_eq!(
        shape(&entries),
        vec![
            (User, "Fix #42 and add tests for the parser", None, false),
            (Thinking, "Read the parser first.", None, false),
            (ToolCall, r#"{"path":"src/parser.rs"}"#, Some("read"), false),
            (ToolResult, "fn parse() {}", Some("read"), false),
            (ToolCall, "cargo test", Some("bash"), false),
            (ToolResult, "1 failed", Some("bash"), true),
            (Assistant, "Fixed the empty-input case.", None, false),
        ]
    );
    assert_eq!(entries[3].tool_call_id.as_deref(), Some("tc_1"));
    assert_eq!(
        tools(&entries),
        vec![
            (ToolKind::Read, "Read src/parser.rs"),
            (ToolKind::Shell, "Run cargo test")
        ]
    );
}

#[test]
fn locates_each_harness_log_by_working_directory() {
    let home = tempfile::tempdir().unwrap();
    let cwd = Path::new("/work/fix-42");
    let roots = SessionRoots {
        claude: vec![home.path().join(".claude")],
        codex: vec![home.path().join(".codex")],
        pi: vec![home.path().join(".pi/agent")],
        kiro: vec![home.path().join(".kiro")],
        antigravity: vec![home.path().join(".gemini/antigravity-cli")],
    };
    for f in SessionFormat::ALL {
        assert_eq!(locate(f, cwd, &roots), None);
    }

    let claude_dir = home.path().join(".claude/projects/-work-fix-42");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let old = claude_dir.join("old.jsonl");
    std::fs::write(&old, "").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let new = claude_dir.join("new.jsonl");
    // Written rather than copied: a copy keeps the fixture's older mtime on macOS.
    std::fs::write(&new, std::fs::read(fixture("claude.jsonl")).unwrap()).unwrap();
    assert_eq!(locate(SessionFormat::Claude, cwd, &roots), Some(new));

    let pi_dir = home.path().join(".pi/agent/sessions/--work-fix-42--");
    std::fs::create_dir_all(&pi_dir).unwrap();
    let pi = pi_dir.join("2026-10-02T10-00-00-000Z_7a1e.jsonl");
    std::fs::copy(fixture("pi.jsonl"), &pi).unwrap();
    assert_eq!(locate(SessionFormat::Pi, cwd, &roots), Some(pi));

    // Codex keys rollouts by date, not directory: only the session_meta line
    // tells which working directory a rollout belongs to.
    let day = home.path().join(".codex/sessions/2026/10/02");
    std::fs::create_dir_all(&day).unwrap();
    let mine = day.join("rollout-2026-10-02T10-00-00-0199.jsonl");
    std::fs::copy(fixture("codex.jsonl"), &mine).unwrap();
    let other = day.join("rollout-2026-10-02T11-00-00-0200.jsonl");
    std::fs::write(
        &other,
        r#"{"timestamp":"t","type":"session_meta","payload":{"id":"0200","cwd":"/elsewhere"}}
"#,
    )
    .unwrap();
    assert_eq!(locate(SessionFormat::Codex, cwd, &roots), Some(mine));

    // Kiro keys sessions by a workspace hash: session.json names the directory.
    let kiro = |hash: &str, sess: &str, workspace: &str| {
        let dir = home.path().join(".kiro/sessions").join(hash).join(sess);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("session.json"),
            format!(r#"{{"id":"{sess}","modelId":"auto","workspacePaths":["{workspace}"]}}"#),
        )
        .unwrap();
        let log = dir.join("messages.jsonl");
        std::fs::write(&log, "").unwrap();
        log
    };
    kiro("aa", "sess_old", "/work/fix-42");
    kiro("bb", "sess_other", "/elsewhere");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let newest = kiro("aa", "sess_new", "/work/fix-42");
    kiro("cli", "sess_legacy", "/work/fix-42");
    assert_eq!(locate(SessionFormat::Kiro, cwd, &roots), Some(newest));
}

#[test]
fn a_codex_session_is_followed_past_one_off_runs_in_its_directory() {
    let home = tempfile::tempdir().unwrap();
    let cwd = Path::new("/work/coordinator");
    let roots = SessionRoots {
        codex: vec![home.path().join(".codex")],
        ..SessionRoots::default()
    };
    let rollout = |day: &str, id: &str, source: &str| {
        let dir = home.path().join(".codex/sessions").join(day);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join(format!(
            "rollout-{}T10-00-00-{id}.jsonl",
            day.replace('/', "-")
        ));
        std::fs::write(
            &log,
            format!(
                r#"{{"timestamp":"t","type":"session_meta","payload":{{"id":"{id}","cwd":"/work/coordinator","source":{source}}}}}
"#
            ),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        log
    };

    let session = rollout("2026/11/15", "a", r#""cli""#);
    // Far more days of one-off runs than the session's own day is behind.
    let runs: Vec<_> = (1..=28)
        .map(|d| rollout(&format!("2026/12/{d:02}"), "b", r#""exec""#))
        .collect();
    let agent = rollout(
        "2026/12/29",
        "c",
        r#"{"subagent":{"thread_spawn":{"depth":1}}}"#,
    );
    assert_eq!(
        locate(SessionFormat::Codex, cwd, &roots),
        Some(session.clone())
    );
    assert!(is_codex_one_off(&runs[0]) && is_codex_one_off(&agent));
    assert!(!is_codex_one_off(&session));
    assert_eq!(codex_one_offs(cwd, &roots).len(), 29);
    assert!(codex_one_offs(Path::new("/elsewhere"), &roots).is_empty());

    // Of two sessions held there, the one written last is followed.
    let newer = rollout("2026/12/30", "d", r#""cli""#);
    assert_eq!(locate(SessionFormat::Codex, cwd, &roots), Some(newer));
    let mut line = std::fs::read(&session).unwrap();
    line.extend_from_slice(b"{}\n");
    std::fs::write(&session, line).unwrap();
    assert_eq!(locate(SessionFormat::Codex, cwd, &roots), Some(session));
}

#[test]
fn each_harness_compaction_is_a_marker_then_its_summary() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            SessionFormat::Codex,
            r#"{"timestamp":"2026-10-23T10:00:00Z","type":"compacted","payload":{"message":"summary"}}"#,
            "Codex compacted the conversation",
            "summary",
        ),
        (
            SessionFormat::Pi,
            r#"{"type":"compaction","id":"c1","timestamp":"2026-10-23T10:00:00Z","summary":"s","tokensBefore":98700}"#,
            "Pi compacted the conversation at 99k tokens",
            "s",
        ),
    ];
    for (i, (format, line, text, summary)) in cases.into_iter().enumerate() {
        let path = dir.path().join(format!("{i}.jsonl"));
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let batch = read_from(&path, 0, format).unwrap();
        let entries: Vec<_> = batch.entries.into_iter().map(|(_, e)| e).collect();
        assert_eq!(entries.len(), 2, "{format:?}");
        assert_eq!(entries[0].role, TranscriptRole::Compaction);
        assert_eq!(entries[0].text, text);
        assert_eq!(entries[1].role, TranscriptRole::CompactionSummary);
        assert_eq!(entries[1].text, summary);
    }
}
