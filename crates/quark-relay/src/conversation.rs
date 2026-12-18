//! `quark-relay conversation`: on a worker host, whether a harness has
//! logged a conversation in a worker's folder since a time, as quarkd's
//! `native::Transcripts` reads its own machine, so a worker there can be
//! resumed. Reads a [`Request`] as JSON on stdin and prints an [`Answer`].

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quark_transcript::{locate_since, SessionFormat, SessionRoots};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub format: SessionFormat,
    /// The worker's folder.
    pub cwd: PathBuf,
    /// Only logs written at or after this many milliseconds since the Unix
    /// epoch count: when the task took the folder.
    #[serde(default)]
    pub since_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub found: bool,
    /// The log found, so the core can read it through the host (older
    /// relays leave it out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

/// Whether the host's default session roots hold such a log.
pub fn run(req: &Request) -> Answer {
    run_in(req, &SessionRoots::from_env())
}

/// [`run`] under `roots`.
pub fn run_in(req: &Request, roots: &SessionRoots) -> Answer {
    let since = req
        .since_ms
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms));
    let path = locate_since(req.format, &req.cwd, roots, since);
    Answer {
        found: path.is_some(),
        path,
    }
}

/// `t` in milliseconds since the Unix epoch, for [`Request::since_ms`].
pub fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_claude_conversation_logged_since_the_task_took_the_folder() {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().join("wt-1");
        std::fs::create_dir_all(&cwd).unwrap();
        let roots = SessionRoots {
            claude: vec![home.path().join(".claude")],
            codex: vec![],
            pi: vec![],
            kiro: vec![],
            antigravity: vec![],
        };
        let mut req = Request {
            format: SessionFormat::Claude,
            cwd: cwd.clone(),
            since_ms: None,
        };
        assert!(!run_in(&req, &roots).found);
        let slug: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = home.path().join(".claude/projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s.jsonl"), "{}\n").unwrap();
        assert!(run_in(&req, &roots).found);
        // A log from before the task took the folder is an earlier task's.
        req.since_ms = Some(epoch_ms(SystemTime::now() + Duration::from_secs(60)));
        assert!(!run_in(&req, &roots).found);
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""format":"claude""#), "{json}");
    }
}
