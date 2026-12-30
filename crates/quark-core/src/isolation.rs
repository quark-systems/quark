//! Running a worker process natively or in a sandbox.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// A plain child process.
    Native,
    /// Seatbelt on macOS, bubblewrap on Linux.
    Sandbox,
    /// Containers and microVMs, with Cloud mode.
    Container,
}

/// What the sandbox lets the process touch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Paths writable inside the sandbox; the worktree is always one.
    pub writable: Vec<PathBuf>,
    /// Paths readable but not writable.
    pub readable: Vec<PathBuf>,
    /// Hosts reachable over the network; empty with `network` false means
    /// none.
    pub allowed_hosts: Vec<String>,
    pub network: bool,
}

/// A command to wrap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub mode: IsolationMode,
    pub policy: Policy,
}

/// Turns a [`ProcessSpec`] into the argv a session backend runs, so
/// isolation composes with tmux and the PTY supervisor rather than owning
/// the process.
#[async_trait]
pub trait Isolation: Send + Sync {
    /// Modes this host supports.
    fn modes(&self) -> Vec<IsolationMode>;

    /// The wrapped argv and env, such as `sandbox-exec -f <profile> ...`.
    /// [`crate::CoreError::Unsupported`] for a mode not in
    /// [`Isolation::modes`].
    async fn wrap(&self, spec: &ProcessSpec) -> Result<(Vec<String>, BTreeMap<String, String>)>;

    /// Wrap `spec` in the process-only wrapper: its own PID namespace and
    /// fresh `/proc`, nothing else changed (Linux only; see
    /// `quark-isolation`). Hosts without it refuse.
    async fn wrap_process_only(
        &self,
        _spec: &ProcessSpec,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        Err(crate::CoreError::Unsupported(
            "process-only isolation is not available on this host".into(),
        ))
    }

    /// Whether [`Self::wrap_process_only`] can be used here, honestly
    /// checked. The error names the reason in plain words.
    async fn check_process_only(&self) -> Result<(), String> {
        Err("process-only isolation is not available on this host".into())
    }

    /// The `bwrap` path a fresh check just proved usable, detected
    /// afresh on every call. [`Self::wrap_process_only_at`] wraps
    /// with exactly this path, so a check and the wrap it green-lit
    /// cannot disagree about which `bwrap` they used.
    async fn process_only_exe(&self) -> Result<PathBuf, String> {
        Err("process-only isolation is not available on this host".into())
    }

    /// Wrap `spec` with the `bwrap` at `exe`, proved usable by a
    /// fresh [`Self::process_only_exe`] call.
    async fn wrap_process_only_at(
        &self,
        _spec: &ProcessSpec,
        _exe: &Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        Err(crate::CoreError::Unsupported(
            "process-only isolation is not available on this host".into(),
        ))
    }
}
