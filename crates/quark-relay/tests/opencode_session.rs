//! `quark-relay opencode-session` against a small OpenCode database in a
//! temporary folder, as the relay's own host: only its own data is read,
//! and an unknown command is the usage text an older relay prints.

use std::io::Write;
use std::process::{Command, Stdio};

fn relay(db: &std::path::Path, stdin: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .arg("opencode-session")
        .env("OPENCODE_DB", db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn answers_present_absent_and_unknown_from_its_own_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("opencode.db");
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY); INSERT INTO session_v2 VALUES ('ses_known');",
    )
    .unwrap();
    drop(con);
    let out = relay(&db, r#"{"session":"ses_known"}"#);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<quark_relay::opencode_session::Answer>(&out.stdout)
            .unwrap()
            .state,
        quark_harness::opencode::SessionState::Present
    );
    let out = relay(&db, r#"{"session":"ses_other"}"#);
    assert_eq!(
        serde_json::from_slice::<quark_relay::opencode_session::Answer>(&out.stdout)
            .unwrap()
            .state,
        quark_harness::opencode::SessionState::Absent
    );
    // A malformed id, and one naming another path, are never looked up.
    for stdin in [
        r#"{"session":"ses_1/../x"}"#,
        r#"{"session":"ses_known","db":"/elsewhere.db"}"#,
    ] {
        let out = relay(&db, stdin);
        assert!(out.status.success());
        let answer: quark_relay::opencode_session::Answer =
            serde_json::from_slice(&out.stdout).unwrap();
        // The second names the known id, so it answers from its own db;
        // the first cannot be told.
        let want = if stdin.contains("ses_known") {
            quark_harness::opencode::SessionState::Present
        } else {
            quark_harness::opencode::SessionState::Unknown
        };
        assert_eq!(answer.state, want, "{stdin}");
    }
    // An unreadable database is unknown, not absent.
    let plain = dir.path().join("plain.db");
    std::fs::write(&plain, b"not a database").unwrap();
    let out = relay(&plain, r#"{"session":"ses_known"}"#);
    assert_eq!(
        serde_json::from_slice::<quark_relay::opencode_session::Answer>(&out.stdout)
            .unwrap()
            .state,
        quark_harness::opencode::SessionState::Unknown
    );
}

#[test]
fn an_unknown_command_is_usage_like_an_older_relay() {
    let out = Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .arg("opencode-session-older")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage: quark-relay"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("opencode-session"));
}
