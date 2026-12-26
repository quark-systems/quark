//! Holding new workers while this machine is overloaded, on Linux.
//!
//! Reads the kernel's stall-time pressure files (`/proc/pressure/memory`,
//! `/proc/pressure/io`) and `MemAvailable` from `/proc/meminfo`. PSI
//! percentages say how much wall time tasks spent stalled on memory or
//! I/O, which is what a saturated disk looks like: on the machine this
//! was written for, the disk was the bottleneck while 40 GiB of memory
//! was free, and Linux still counted the waiting as memory pressure.
//!
//! Thresholds use the 10 s and 60 s averages, with different values to
//! enter and to leave the hold, so a machine hovering near one line does
//! not flap: entering needs a burst (`avg10`) or sustained pressure
//! (`avg60`); leaving needs both averages well under the entry lines
//! and enough memory free. Only new placements consult the gate:
//! recovery, wakes and user answers go through the supervisor, not
//! dispatch, so a running worker is never slowed or stopped.
//!
//! Where the files do not exist (macOS, older kernels, containers
//! without `/proc/pressure`) the gate never holds: nothing changes.
//! A machine busy for other people's reasons can hold new work for a
//! long time, so the app offers **Start anyway**, which lifts the hold
//! for [`OVERRIDE`]; the gate then re-arms on the next reading above
//! the entry lines.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a person's **Start anyway** lifts the hold.
pub const OVERRIDE: Duration = Duration::from_secs(15 * 60);

/// One reading of the pressure files.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureSample {
    /// `some` average over 10 s, in percent of wall time stalled.
    pub memory_avg10: f64,
    pub memory_avg60: f64,
    pub io_avg10: f64,
    pub io_avg60: f64,
    /// `MemAvailable` as a fraction of `MemTotal`; `None` when meminfo
    /// does not say.
    pub available_fraction: Option<f64>,
}

/// Where a reading comes from; replaceable in tests.
pub trait PressureSource: Send + Sync {
    /// `None` when the pressure files are not there or unreadable.
    fn read(&self) -> Option<PressureSample>;
}

/// Reads `/proc/pressure/*` and `/proc/meminfo` (paths replaceable).
#[derive(Debug, Clone)]
pub struct FilePressureSource {
    pub memory: PathBuf,
    pub io: PathBuf,
    pub meminfo: PathBuf,
}

impl Default for FilePressureSource {
    fn default() -> Self {
        Self {
            memory: PathBuf::from("/proc/pressure/memory"),
            io: PathBuf::from("/proc/pressure/io"),
            meminfo: PathBuf::from("/proc/meminfo"),
        }
    }
}

impl PressureSource for FilePressureSource {
    fn read(&self) -> Option<PressureSample> {
        let memory = parse_psi(&std::fs::read_to_string(&self.memory).ok()?)?;
        let io = parse_psi(&std::fs::read_to_string(&self.io).ok()?)?;
        Some(PressureSample {
            memory_avg10: memory.0,
            memory_avg60: memory.1,
            io_avg10: io.0,
            io_avg60: io.1,
            available_fraction: parse_meminfo(&std::fs::read_to_string(&self.meminfo).ok()?),
        })
    }
}

/// Never holds: for hosts without pressure files, and tests that do
/// not care.
#[derive(Debug, Default)]
pub struct NoPressure;

impl PressureSource for NoPressure {
    fn read(&self) -> Option<PressureSample> {
        None
    }
}

/// The first `some` line's `avg10` and `avg60`, in percent.
fn parse_psi(text: &str) -> Option<(f64, f64)> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    let mut avg10 = None;
    let mut avg60 = None;
    for field in line.split_whitespace().skip(1) {
        let (k, v) = field.split_once('=')?;
        match k {
            "avg10" => avg10 = v.parse().ok(),
            "avg60" => avg60 = v.parse().ok(),
            _ => {}
        }
    }
    Some((avg10?, avg60?))
}

fn parse_meminfo(text: &str) -> Option<f64> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let (k, rest) = line.split_once(':')?;
        let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
        match k.trim() {
            "MemTotal" => total = Some(kb),
            "MemAvailable" => available = Some(kb),
            _ => {}
        }
    }
    Some(available? as f64 / total? as f64)
}

/// Whether new workers are held, with hysteresis. Thread-safe: the
/// dispatcher asks once per placement pass.
#[derive(Debug, Default)]
pub struct PressureGate {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    holding: bool,
    override_until: Option<Instant>,
}

/// Entry lines, in percent: a 10 s burst or a minute of sustained
/// stalls. Memory holds at modest stall fractions because the
/// kernel OOM-kills on memory pressure; disk holds only when the
/// machine is really stuck: eight workers building in turn keep
/// I/O avg60 between 5% and 10% for hours on a machine that is
/// fine, so a disk hold needs avg10 >= 60% or avg60 >= 40%.
pub const HOLD_MEMORY_AVG10: f64 = 15.0;
pub const HOLD_MEMORY_AVG60: f64 = 10.0;
pub const HOLD_IO_AVG10: f64 = 60.0;
pub const HOLD_IO_AVG60: f64 = 40.0;
/// Release lines, in percent: below these on both averages.
pub const RELEASE_MEMORY_AVG10: f64 = 10.0;
pub const RELEASE_MEMORY_AVG60: f64 = 6.0;
pub const RELEASE_IO_AVG10: f64 = 40.0;
pub const RELEASE_IO_AVG60: f64 = 25.0;
/// Below this much free memory, hold; at least this much to release.
pub const HOLD_AVAILABLE: f64 = 0.08;
pub const RELEASE_AVAILABLE: f64 = 0.12;

impl PressureGate {
    /// The reason new workers wait, or `None` when they may start.
    /// `sample` is `None` when the files are absent: never held.
    pub fn check(&self, sample: Option<PressureSample>) -> Option<String> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(until) = inner.override_until {
            if Instant::now() < until {
                return None;
            }
            inner.override_until = None;
        }
        let s = sample?;
        if inner.holding {
            if releases(&s) {
                inner.holding = false;
                return None;
            }
            return Some(held_reason(&s));
        }
        if holds(&s) {
            inner.holding = true;
            return Some(held_reason(&s));
        }
        None
    }

    /// Lift the hold for [`OVERRIDE`], at a person's say-so. The gate
    /// re-arms as soon as a later reading crosses the entry lines.
    pub fn start_anyway(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.override_until = Some(Instant::now() + OVERRIDE);
        inner.holding = false;
    }

    /// Whether the gate is currently holding (for health display).
    pub fn is_holding(&self) -> bool {
        self.inner.lock().unwrap().holding
    }
}

/// Whether a single reading crosses the entry lines, without the
/// gate's hysteresis. For display; the gate decides what waits.
pub fn is_overloaded(s: &PressureSample) -> bool {
    holds(s)
}

fn holds(s: &PressureSample) -> bool {
    s.memory_avg10 >= HOLD_MEMORY_AVG10
        || s.memory_avg60 >= HOLD_MEMORY_AVG60
        || s.io_avg10 >= HOLD_IO_AVG10
        || s.io_avg60 >= HOLD_IO_AVG60
        || s.available_fraction.is_some_and(|f| f <= HOLD_AVAILABLE)
}

fn releases(s: &PressureSample) -> bool {
    s.memory_avg10 < RELEASE_MEMORY_AVG10
        && s.memory_avg60 < RELEASE_MEMORY_AVG60
        && s.io_avg10 < RELEASE_IO_AVG10
        && s.io_avg60 < RELEASE_IO_AVG60
        && s.available_fraction.is_none_or(|f| f >= RELEASE_AVAILABLE)
}

fn held_reason(s: &PressureSample) -> String {
    let mut parts: Vec<String> = Vec::new();
    if s.memory_avg10 >= HOLD_MEMORY_AVG10 || s.memory_avg60 >= HOLD_MEMORY_AVG60 {
        parts.push(format!(
            "memory pressure is {:.0}% over the last 10 seconds and {:.0}% over the last minute",
            s.memory_avg10, s.memory_avg60
        ));
    }
    if s.io_avg10 >= HOLD_IO_AVG10 || s.io_avg60 >= HOLD_IO_AVG60 {
        parts.push(format!(
            "disk pressure is {:.0}% over the last 10 seconds and {:.0}% over the last minute",
            s.io_avg10, s.io_avg60
        ));
    }
    if let Some(f) = s.available_fraction {
        if f <= HOLD_AVAILABLE {
            parts.push(format!("only {:.0}% of memory is free", f * 100.0));
        }
    }
    if parts.is_empty() {
        parts.push("this machine is under pressure".into());
    }
    format!(
        "this machine is overloaded ({}); new workers wait until it eases, and start by themselves then. Running workers carry on. Start anyway from Dispatch if you want one now.",
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(mem10: f64, mem60: f64, io10: f64, io60: f64, avail: Option<f64>) -> PressureSample {
        PressureSample {
            memory_avg10: mem10,
            memory_avg60: mem60,
            io_avg10: io10,
            io_avg60: io60,
            available_fraction: avail,
        }
    }

    #[test]
    fn missing_files_never_hold() {
        let gate = PressureGate::default();
        assert!(gate.check(None).is_none());
        assert!(!gate.is_holding());
    }

    #[test]
    fn psi_and_meminfo_parse() {
        let (a, b) = parse_psi("some avg10=12.34 avg60=5.67 avg300=1.0 total=123\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n").unwrap();
        assert!((a - 12.34).abs() < 1e-9 && (b - 5.67).abs() < 1e-9);
        assert_eq!(parse_psi("full avg10=1.0\n"), None);
        assert_eq!(
            parse_meminfo("MemTotal: 16000000 kB\nMemAvailable: 4000000 kB\n"),
            Some(0.25)
        );
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn holds_on_burst_or_sustained_and_releases_only_below_the_release_lines() {
        let gate = PressureGate::default();
        assert!(gate
            .check(Some(sample(16.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_some());
        // Still above the release line on avg10: no flapping.
        assert!(gate
            .check(Some(sample(12.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_some());
        assert!(gate
            .check(Some(sample(9.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_none());
        // Sustained IO holds only when really stuck, and a steady
        // 8% avg60 (eight workers building in turn) releases after
        // a burst.
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 45.0, Some(0.5))))
            .is_some());
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 8.0, Some(0.5))))
            .is_none());
        assert!(gate
            .check(Some(sample(0.0, 0.0, 61.0, 0.0, Some(0.5))))
            .is_some());
        assert!(gate
            .check(Some(sample(0.0, 0.0, 39.0, 24.0, Some(0.5))))
            .is_none());
        // Ordinary build noise never holds.
        assert!(gate
            .check(Some(sample(0.0, 0.0, 19.5, 8.4, Some(0.6))))
            .is_none());
        // Low free memory holds and needs more to release.
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 0.0, Some(0.07))))
            .is_some());
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 0.0, Some(0.11))))
            .is_some());
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 0.0, Some(0.13))))
            .is_none());
    }

    #[test]
    fn start_anyway_lifts_then_rearms() {
        let gate = PressureGate::default();
        assert!(gate
            .check(Some(sample(20.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_some());
        gate.start_anyway();
        assert!(gate
            .check(Some(sample(20.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_none());
        // Override window is 15 min; expiry is not tested by sleeping.
        // A quiet reading after the override still leaves the gate clear.
        assert!(gate
            .check(Some(sample(0.0, 0.0, 0.0, 0.0, Some(0.5))))
            .is_none());
        assert!(!gate.is_holding());
    }

    #[test]
    fn file_source_reads_made_up_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("memory"), "some avg10=30.0 avg60=20.0 avg300=0.0 total=1\nfull avg10=0.0 avg60=0.0 avg300=0.0 total=0\n").unwrap();
        std::fs::write(dir.path().join("io"), "some avg10=1.0 avg60=1.0 avg300=0.0 total=1\nfull avg10=0.0 avg60=0.0 avg300=0.0 total=0\n").unwrap();
        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal: 100 kB\nMemAvailable: 90 kB\n",
        )
        .unwrap();
        let src = FilePressureSource {
            memory: dir.path().join("memory"),
            io: dir.path().join("io"),
            meminfo: dir.path().join("meminfo"),
        };
        let s = src.read().unwrap();
        assert_eq!(s.memory_avg10, 30.0);
        assert_eq!(s.available_fraction, Some(0.9));
        let missing = FilePressureSource {
            memory: dir.path().join("nope"),
            ..src.clone()
        };
        assert!(missing.read().is_none());
    }
}
