//! Process-only isolation for workers on this machine (Linux only).
//!
//! A Quark-wide setting, not a Project's: when on, each worker Quark
//! starts on this machine in its own PID namespace with a fresh
//! `/proc`, and nothing else changed. It stops accidents — one
//! worker cannot see or signal another's processes — not a worker
//! that means harm: files, network and servers on loopback are as
//! today. Workers on worker hosts and the coordinator are not
//! wrapped. Off by default; a worker started before the setting
//! changed keeps running as it started, and its next generation
//! follows the setting. When the setting is on but the mode cannot
//! be used here, the worker starts without the wrapper, as today,
//! and the reason is recorded.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The setting as the API reads and writes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProcessOnlySetting {
    /// Wrap workers started on this machine in their own PID
    /// namespace. Linux only; off by default.
    pub enabled: bool,
}

/// The setting and whether the mode can be used on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProcessOnlyStatus {
    /// The setting, as saved.
    pub enabled: bool,
    /// Whether the wrapper was honestly checked and can be used.
    pub available: bool,
    /// Why it cannot be used, when it cannot; absent when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_and_omits_reason_when_available() {
        let available = ProcessOnlyStatus {
            enabled: true,
            available: true,
            reason: None,
        };
        assert_eq!(
            serde_json::to_string(&available).unwrap(),
            r#"{"enabled":true,"available":true}"#
        );
        let back: ProcessOnlyStatus = serde_json::from_str(
            r#"{"enabled":false,"available":false,"reason":"no bubblewrap (bwrap) on PATH"}"#,
        )
        .unwrap();
        assert!(!back.enabled && !back.available);
        assert_eq!(
            back.reason.as_deref(),
            Some("no bubblewrap (bwrap) on PATH")
        );
    }
}
