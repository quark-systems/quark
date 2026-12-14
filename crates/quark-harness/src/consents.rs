//! One-time agreements a person gave for a harness (IBM Bob's license).
//!
//! A harness that asks on its first run on each machine records the answer
//! in its own config there, so a new worker host would ask again. Quark
//! keeps who accepted it, and when, in `~/.quark/consents.json`, and writes
//! the harness's own entry on every machine before it starts
//! ([`crate::prepare_folder`]). Nothing here ever gives one: only a person
//! does, through the API.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quark_core::harness::{Consent, HarnessManifest};
use serde::{Deserialize, Serialize};

/// The file under Quark's home that holds them.
pub const FILE: &str = "consents.json";

/// `consents.json` under `home`.
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

/// One consent given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Given {
    /// When, RFC 3339.
    pub at: String,
    /// Who, when known (a Quark Cloud user or the machine's person).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Every consent given, by `<harness>/<consent id>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consents {
    #[serde(default)]
    pub given: BTreeMap<String, Given>,
}

fn key(harness: &str, id: &str) -> String {
    format!("{harness}/{id}")
}

impl Consents {
    /// The file at `path`; empty when it is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn get(&self, harness: &str, id: &str) -> Option<&Given> {
        self.given.get(&key(harness, id))
    }

    /// Marks each of `m`'s consents a person gave as given, for a launch.
    pub fn apply(&self, m: &mut HarnessManifest) {
        let harness = m.id.clone();
        for c in &mut m.launch.consents {
            c.given = self.get(&harness, &c.id).is_some();
        }
    }
}

/// Record that a person gave `harness`'s consent `id`, in the file at
/// `path`. Giving it again keeps the first record.
pub fn give(path: &Path, harness: &str, id: &str, by: Option<String>) -> std::io::Result<Given> {
    let mut all = Consents::load(path);
    let entry = all
        .given
        .entry(key(harness, id))
        .or_insert_with(|| Given {
            at: time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
            by,
        })
        .clone();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("quark-{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&all)? + "\n")?;
    std::fs::rename(&tmp, path)?;
    Ok(entry)
}

/// The consent's text as the installed harness ships it, when the manifest
/// says where and the file is there. `bin` is the harness's executable.
pub fn text(c: &Consent, bin: &Path) -> Option<String> {
    let rel = c.text_near_bin.as_deref()?;
    let real = bin.canonicalize().ok()?;
    let file = real.parent()?.join(rel);
    std::fs::read_to_string(file).ok()
}

/// Whether `screen` shows the harness asking for consent `c`.
pub fn shows(c: &Consent, screen: &str) -> bool {
    !c.detect.is_empty() && c.detect.iter().all(|t| screen.contains(t.as_str()))
}

/// The consent of `m` that `screen` shows the harness asking for, if any.
pub fn showing<'a>(m: &'a HarnessManifest, screen: &str) -> Option<&'a Consent> {
    m.launch.consents.iter().find(|c| shows(c, screen))
}

/// What a person is asked when `c` is on an agent's screen: the agreement by
/// name, and that one answer counts for every host, in place of the screen's
/// own last line (Bob's is "Press Enter to open the selected license file").
pub fn ask_line(c: &Consent) -> String {
    format!(
        "Accept the {}? It is asked once: Quark keeps your answer and gives it on every host. \
         Connect an agent and Accounts show its full text.",
        c.title
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;

    #[test]
    fn given_once_and_applied_to_a_launch() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        let reg = ManifestRegistry::builtin();
        let mut bob = (*reg.get("bob").unwrap().clone()).clone();
        Consents::load(&file).apply(&mut bob);
        assert!(!bob.launch.consents[0].given);
        let first = give(&file, "bob", "license", Some("usr_1".into())).unwrap();
        let again = give(&file, "bob", "license", Some("usr_2".into())).unwrap();
        assert_eq!(first, again);
        Consents::load(&file).apply(&mut bob);
        assert!(bob.launch.consents[0].given);
        // A manifest file never carries `given`.
        let toml = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("manifests/bob.toml"),
        )
        .unwrap();
        assert!(!toml.contains("given"));
    }

    #[test]
    fn reads_the_text_beside_the_real_executable() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg/dist");
        std::fs::create_dir_all(pkg.join("ibm-licence")).unwrap();
        std::fs::write(pkg.join("bob.js"), "").unwrap();
        std::fs::write(pkg.join("ibm-licence/license.txt"), "LICENSE INFORMATION").unwrap();
        let bin = dir.path().join("bob");
        std::os::unix::fs::symlink(pkg.join("bob.js"), &bin).unwrap();
        let reg = ManifestRegistry::builtin();
        let c = &reg.get("bob").unwrap().launch.consents[0];
        assert_eq!(text(c, &bin).as_deref(), Some("LICENSE INFORMATION"));
        assert!(shows(
            c,
            "IBM License Agreement\n Press y to accept or n to decline"
        ));
        assert!(!shows(c, "IBM License Agreement"));
    }

    #[test]
    fn a_screen_asking_for_one_names_it() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let screen = "IBM License Agreement\n Press Enter to open the selected license file\n Press y to accept or n to decline";
        let c = showing(bob, screen).expect("the license");
        assert!(ask_line(c).starts_with("Accept the IBM Bob license?"));
        assert!(showing(bob, "IBM License Agreement").is_none());
        assert!(showing(reg.get("claude-code").unwrap(), screen).is_none());
    }
}
