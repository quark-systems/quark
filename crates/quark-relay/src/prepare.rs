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
    let error = quark_harness::prepare_folder(&req.manifest, &req.folder, &req.env, home)
        .err()
        .map(|e| e.to_string());
    Answer {
        error,
        hooks_reach_quark: quark_harness::hooks_reach_quark(&req.manifest, &req.env, home),
    }
}
