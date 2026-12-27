//! `quark-relay prepare`: on a worker host, ready a harness's own config
//! for a worker's folder, as quarkd does on its own machine before a local
//! launch (`quark_harness::prepare_folder`), and say whether the harness's
//! hooks reach quarkd. Reads a [`Request`] as JSON on stdin and prints a
//! [`Answer`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quark_core::HarnessManifest;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub manifest: HarnessManifest,
    pub folder: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// Why the folder could not be prepared, if it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// As `quark_harness::hooks_reach_quark`.
    #[serde(default)]
    pub hooks_reach_quark: Option<bool>,
}

/// Prepare `req.folder` for the harness under `home`.
pub fn run(req: &Request, home: Option<&Path>) -> Answer {
    // Without it a worker still starts; its `gh` is the host's own.
    if let Some(Err(e)) = home.map(guard_gh) {
        eprintln!("quark-relay prepare: no gh wrapper: {e}");
    }
    let mut error = quark_harness::prepare_folder(&req.manifest, &req.folder, &req.env, home)
        .err()
        .map(|e| e.to_string());
    // A worker host's Claude Code signs in with a token, never through its
    // first-run screens, which would take the worker's brief as answers.
    if error.is_none() && is_claude(&req.manifest) {
        if let Some(home) = home {
            error = onboarded(&req.env, home).err().map(|e| e.to_string());
        }
    }
    Answer {
        error,
        hooks_reach_quark: quark_harness::hooks_reach_quark(&req.manifest, &req.env, home),
    }
}

/// Where the host's `gh` wrapper is, under the login's home.
pub const SHIMS: &str = ".quark/shims";

/// Put the `gh` wrapper on this host, for workers started through
/// `quark_supervisor::hosts::GH_LAUNCHER` (`.quark/gh-env`).
fn guard_gh(home: &Path) -> std::io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    quark_gh::shim::install(&home.join(SHIMS), &exe)?;
    quark_gh::shim::install_launcher(&home.join(".quark/gh-env"), &exe)
}

fn is_claude(m: &HarnessManifest) -> bool {
    m.hooks
        .as_ref()
        .is_some_and(|h| h.install == "claude-settings")
}

/// Mark Claude Code's first run done in its state file.
fn onboarded(env: &BTreeMap<String, String>, home: &Path) -> std::io::Result<()> {
    let state = match env.get("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join(".claude.json"),
        None => home.join(".claude.json"),
    };
    let mut v: serde_json::Value = match std::fs::read_to_string(&state) {
        Ok(s) if !s.trim().is_empty() => serde_json::from_str(&s)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        Ok(_) => serde_json::json!({}),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e),
    };
    let Some(obj) = v.as_object_mut() else {
        return Ok(());
    };
    if obj.get("hasCompletedOnboarding") == Some(&serde_json::Value::Bool(true)) {
        return Ok(());
    }
    obj.insert("hasCompletedOnboarding".into(), true.into());
    if let Some(dir) = state.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = state.with_extension("json.quark-tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
    std::fs::rename(tmp, state)
}
