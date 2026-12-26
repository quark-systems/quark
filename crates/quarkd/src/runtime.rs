//! Runtime configuration and live activity state shared with `/v1` API handlers
//! via an Axum [`axum::Extension`].
//!
//! Keeping these in an extension (with a desktop-compatible [`Default`]) lets
//! handlers access hosted flags, persisted `instance_id`, and activity tracking
//! without requiring every unit test's [`crate::api::AppState`] fixture to
//! specify them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use quark_systems::Capabilities;
use time::OffsetDateTime;

/// Tracks user-driven activity and in-flight long-running operations (setup
/// fixes, PR merges, verifications) for the Q7 loopback idle-probe endpoint.
#[derive(Debug, Default)]
pub struct ActivityTracker {
    last_activity: Mutex<Option<OffsetDateTime>>,
    in_flight_ops: AtomicUsize,
    open_writes: AtomicUsize,
}

impl ActivityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a user message, terminal keystroke, or other activity that should
    /// advance `last_activity` on the idle probe.
    pub fn record_activity(&self) {
        self.record_activity_at(OffsetDateTime::now_utc());
    }

    pub fn record_activity_at(&self, at: OffsetDateTime) {
        let mut last = self.last_activity.lock().unwrap_or_else(|p| p.into_inner());
        if last.is_none_or(|prev| at > prev) {
            *last = Some(at);
        }
    }

    pub fn last_activity(&self) -> Option<OffsetDateTime> {
        *self.last_activity.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Mark a setup, verification, or merge operation as in flight until the
    /// returned guard is dropped.
    pub fn begin_op(self: &Arc<Self>) -> OpGuard {
        self.in_flight_ops.fetch_add(1, Ordering::SeqCst);
        OpGuard {
            tracker: self.clone(),
        }
    }

    /// Count a person's request that changes something as open until the
    /// returned guard is dropped.
    pub fn begin_write(self: &Arc<Self>) -> WriteGuard {
        self.open_writes.fetch_add(1, Ordering::SeqCst);
        WriteGuard {
            tracker: self.clone(),
        }
    }

    pub fn open_writes(&self) -> usize {
        self.open_writes.load(Ordering::SeqCst)
    }

    pub fn has_in_flight(&self) -> bool {
        self.in_flight_ops.load(Ordering::SeqCst) > 0
    }
}

/// RAII guard for an in-flight setup, verification, or merge operation.
pub struct OpGuard {
    tracker: Arc<ActivityTracker>,
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        self.tracker.in_flight_ops.fetch_sub(1, Ordering::SeqCst);
    }
}

/// RAII guard for a person's open request.
pub struct WriteGuard {
    tracker: Arc<ActivityTracker>,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        self.tracker.open_writes.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runtime flags and handles attached to the `/v1` router as an `Extension`.
#[derive(Clone)]
pub struct DaemonRuntime {
    pub instance_id: String,
    pub hosted: bool,
    /// How full this sandbox is; `None` on a person's own machine.
    pub memory: Option<crate::memory_guard::MemoryGuard>,
    pub capabilities: Capabilities,
    pub github_connect_url: Option<String>,
    pub activity: Arc<ActivityTracker>,
    pub supervisor: Option<Arc<quark_supervisor::Supervisor>>,
    /// The terminal drawer's shells ([`crate::shells`]).
    pub shells: Arc<crate::shells::Shells>,
    /// Connected worker hosts, where a host worker's files are read.
    pub places: Option<crate::worker_hosts::Places>,
    /// Why new workers wait on this machine's overload, from the
    /// dispatcher's own gate (with its hysteresis and Start anyway).
    pub pressure_hold: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// Sign-in for devices that reach the hosted listener; `None` when there
    /// is no such listener or something else checks its callers.
    pub pairing: Option<Arc<crate::pairing::Pairing>>,
}

impl Default for DaemonRuntime {
    fn default() -> Self {
        Self {
            instance_id: uuid::Uuid::new_v4().to_string(),
            hosted: false,
            memory: None,
            capabilities: Capabilities::default(),
            github_connect_url: None,
            activity: Arc::new(ActivityTracker::new()),
            supervisor: None,
            shells: crate::shells::Shells::new(None),
            places: None,
            pressure_hold: None,
            pairing: None,
        }
    }
}
