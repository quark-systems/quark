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
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        writeln!(f, "{line}")?;
        Ok(())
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
