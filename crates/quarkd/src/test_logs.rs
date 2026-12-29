//! One global log capture for tests, shared by every module.
//!
//! A thread-local subscriber (`set_default` / `with_default`) misses
//! log lines under parallel runs: tracing caches whether a call
//! site is enabled for the whole process, so a `warn!` first seen
//! while no subscriber was installed can stay cached as off for a
//! subscriber set only on one thread. A single global subscriber
//! installed once avoids that: every test that needs the log calls
//! [`install`], and the buffer is never cleared, so tests search it
//! for lines unique to them (a fixed reason, or a made-up secret
//! only they use) instead of asserting it is empty.

use std::sync::{Arc, Mutex, OnceLock};

struct Writer(Arc<Mutex<String>>);

impl std::io::Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_str(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct MakeWriter(Arc<Mutex<String>>);

impl tracing_subscriber::fmt::MakeWriter<'_> for MakeWriter {
    type Writer = Writer;

    fn make_writer(&self) -> Writer {
        Writer(self.0.clone())
    }
}

static BUFFER: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static INIT: std::sync::Once = std::sync::Once::new();

/// Installs the global capture subscriber once and returns the
/// shared buffer. Call before making the requests under test;
/// nothing else may install a subscriber for the log.
pub(crate) fn install() -> Arc<Mutex<String>> {
    let buffer = BUFFER.get_or_init(|| Arc::new(Mutex::new(String::new())));
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_writer(MakeWriter(buffer.clone()))
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .try_init();
    });
    buffer.clone()
}

/// Every captured line holding both `first` and `second`.
pub(crate) fn lines_with(buffer: &Arc<Mutex<String>>, first: &str, second: &str) -> Vec<String> {
    buffer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .lines()
        .filter(|line| line.contains(first) && line.contains(second))
        .map(str::to_owned)
        .collect()
}
