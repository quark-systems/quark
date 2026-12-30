//! The process-only setting, kept in `process-only.json` under
//! Quark's home, like the per-harness defaults.
//!
//! The supervisor reads it at each launch, so a change takes effect
//! with the next generation and a running worker is never affected.
//! A missing file is off (the default); an unreadable or unparseable
//! file is also off, and the caller records a launch warning naming
//! the file — never a silent wrap.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// The file under Quark's home that holds the setting.
pub const FILE: &str = "process-only.json";

/// `process-only.json` under `home`.
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    /// Required: a file without it (or with a misspelled key) is
    /// broken, not "off", so the launch warning names it.
    enabled: bool,
}

/// Whether the setting is on. A missing file is off.
pub fn read(file: &Path) -> Result<bool, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let stored: Stored =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(stored.enabled)
}

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write the setting as the whole file, atomically. Each write
/// uses its own temporary file in the same directory (process id
/// plus a counter), so two writes at once never share one and
/// cannot leave a broken file behind; a failed write removes its
/// temporary file.
pub fn write(file: &Path, enabled: bool) -> Result<bool, String> {
    let text = serde_json::to_string(&Stored { enabled }).map_err(|e| e.to_string())?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let stem = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "process-only.json".into());
    let mut attempt = 0;
    loop {
        let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{stem}.tmp-{}-{seq}", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        match options.open(&tmp) {
            Ok(mut f) => {
                use std::io::Write as _;
                let result = f
                    .write_all(text.as_bytes())
                    .and_then(|()| f.flush())
                    .and_then(|()| f.sync_all())
                    .and_then(|()| std::fs::rename(&tmp, file));
                return result.map(|()| enabled).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    format!("{}: {e}", file.display())
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(e) => return Err(format!("{}: {e}", file.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_off_and_writes_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        assert!(!read(&file).unwrap());
        assert!(write(&file, true).unwrap());
        assert!(read(&file).unwrap());
        assert!(!write(&file, false).unwrap());
        assert!(!read(&file).unwrap());
        std::fs::write(&file, "{not json").unwrap();
        assert!(read(&file).is_err());
    }

    #[test]
    fn a_file_without_enabled_or_with_a_misspelled_key_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        for text in [
            "{}",
            r#"{"enable": true}"#,
            r#"{"enabled": true, "extra": 1}"#,
        ] {
            std::fs::write(&file, text).unwrap();
            assert!(read(&file).is_err(), "{text} should not read as off");
        }
        std::fs::write(&file, r#"{"enabled": false}"#).unwrap();
        assert!(!read(&file).unwrap());
    }

    #[test]
    fn many_concurrent_writes_always_leave_a_parseable_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for n in 0..10 {
                        write(&file, n % 2 == 0).unwrap();
                    }
                    let _ = i;
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        // Parses, and no temporary files are left behind.
        assert!(read(&file).is_ok());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }
}
