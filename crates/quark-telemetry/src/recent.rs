//! `<home>/telemetry/recent.jsonl`: the last events recorded, sent or not,
//! so anyone can see what left the machine.

use std::io::Write;
use std::path::Path;

use quark_systems::TelemetryEvent;

const FILE: &str = "recent.jsonl";
/// The file is cut back to `KEEP` lines once it passes `MAX`.
const MAX: usize = 1000;
const KEEP: usize = 500;

pub(crate) fn append(dir: &Path, event: &TelemetryEvent) {
    let path = dir.join(FILE);
    let Ok(mut line) = serde_json::to_string(event) else {
        return;
    };
    // One write for the line and its end: written apart, two events recorded
    // at once run together on one line and neither can be read.
    line.push('\n');
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        f.write_all(line.as_bytes())
    };
    if let Err(e) = write() {
        tracing::debug!(error = %e, "telemetry: recording an event");
        return;
    }
    // Trim now and then, not on every event.
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > (MAX as u64) * 256 {
            if let Ok(text) = std::fs::read_to_string(&path) {
                let lines: Vec<&str> = text.lines().collect();
                if lines.len() > MAX {
                    let kept = lines[lines.len() - KEEP..].join("\n") + "\n";
                    let _ = std::fs::write(&path, kept);
                }
            }
        }
    }
}

/// The last `limit` events recorded under `home`, oldest first.
pub fn read_recent(home: &Path, limit: usize) -> Vec<TelemetryEvent> {
    let Ok(text) = std::fs::read_to_string(home.join("telemetry").join(FILE)) else {
        return Vec::new();
    };
    let all: Vec<TelemetryEvent> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let skip = all.len().saturating_sub(limit);
    all.into_iter().skip(skip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_recorded_at_once_are_all_kept() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("telemetry");
        std::fs::create_dir_all(&dir).unwrap();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..50 {
                        append(
                            &dir,
                            &TelemetryEvent {
                                event: "e".into(),
                                at: String::new(),
                                properties: Default::default(),
                                sent: false,
                            },
                        );
                    }
                });
            }
        });
        assert_eq!(read_recent(home.path(), 1000).len(), 400);
    }
}
