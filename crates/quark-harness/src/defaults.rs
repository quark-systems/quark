//! Per-harness default models and efforts.
//!
//! A worker launched with no model (or no effort) starts on its harness's
//! own default, which Quark cannot see until the harness reports it. A
//! person can name the model and effort each harness starts with instead,
//! in `~/.quark/harness-defaults.toml`:
//!
//! ```toml
//! [antigravity]
//! model = "gemini-4-neon"
//! effort = "high"
//! ```
//!
//! They fill in only what a launch leaves unnamed: a dispatch rule's
//! profile, the coordinator's pick and a relaunch's agent all win.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quark_core::harness::HarnessManifest;
use quark_systems::HarnessDefault;
use serde::{Deserialize, Serialize};

/// The file under Quark's home that holds the defaults.
pub const FILE: &str = "harness-defaults.toml";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

/// `harness-defaults.toml` under `home`.
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

/// Every saved default, by harness id. A missing file has none.
pub fn read(file: &Path) -> Result<Vec<HarnessDefault>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    parse(&text).map_err(|e| format!("{}: {e}", file.display()))
}

fn parse(text: &str) -> Result<Vec<HarnessDefault>, String> {
    let map: BTreeMap<String, Entry> = toml::from_str(text).map_err(|e| e.to_string())?;
    Ok(map
        .into_iter()
        .map(|(harness, e)| HarnessDefault {
            harness,
            model: e.model,
            effort: e.effort,
        })
        .collect())
}

fn blank(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Into::into)
}

/// Write `defaults` as the whole file. Blank values are dropped, and a
/// harness left with neither a model nor an effort is not written.
pub fn save(file: &Path, defaults: &[HarnessDefault]) -> Result<Vec<HarnessDefault>, String> {
    let mut map = BTreeMap::new();
    for d in defaults {
        let harness = d.harness.trim();
        if harness.is_empty() {
            return Err("a default names no harness".into());
        }
        let e = Entry {
            model: blank(&d.model),
            effort: blank(&d.effort),
        };
        if e.model.is_none() && e.effort.is_none() {
            continue;
        }
        if map.insert(harness.to_string(), e).is_some() {
            return Err(format!("harness {harness} is listed twice"));
        }
    }
    let body = toml::to_string(&map).map_err(|e| e.to_string())?;
    let text = format!("{HEADER}{body}");
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = file.with_extension("toml.tmp");
    std::fs::write(&tmp, &text)
        .and_then(|()| std::fs::rename(&tmp, file))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    parse(&text)
}

const HEADER: &str = "\
# The model and effort each harness's workers start with when nothing names
# one (dispatch rule, coordinator, relaunch). Edit them in the app under
# Dispatch > Harness defaults.
";

/// The default for `m` among `defaults`, matched by its id or an alias.
pub fn for_manifest<'a>(
    defaults: &'a [HarnessDefault],
    m: &HarnessManifest,
) -> Option<&'a HarnessDefault> {
    defaults
        .iter()
        .find(|d| d.harness == m.id)
        .or_else(|| defaults.iter().find(|d| m.aliases.contains(&d.harness)))
}

/// Fill the unnamed half of a launch's `model` and `effort` from `defaults`.
/// An effort the harness does not take is left out rather than refused, so
/// a stale default cannot stop every launch.
pub fn fill(
    defaults: &[HarnessDefault],
    m: &HarnessManifest,
    model: Option<String>,
    effort: Option<String>,
) -> (Option<String>, Option<String>) {
    let Some(d) = for_manifest(defaults, m) else {
        return (model, effort);
    };
    let model = model.or_else(|| blank(&d.model));
    let effort = effort.or_else(|| blank(&d.effort).filter(|e| m.efforts.contains(e)));
    (model, effort)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> HarnessManifest {
        crate::parse(include_str!("../manifests/antigravity.toml")).unwrap()
    }

    fn d(h: &str, m: Option<&str>, e: Option<&str>) -> HarnessDefault {
        HarnessDefault {
            harness: h.into(),
            model: m.map(Into::into),
            effort: e.map(Into::into),
        }
    }

    #[test]
    fn fills_only_what_the_launch_leaves_unnamed() {
        let m = manifest();
        let defs = [d("antigravity", Some("gemini-4-neon"), Some("high"))];
        assert_eq!(
            fill(&defs, &m, None, None),
            (Some("gemini-4-neon".into()), Some("high".into()))
        );
        assert_eq!(
            fill(&defs, &m, Some("claude-opus-5-5".into()), None),
            (Some("claude-opus-5-5".into()), Some("high".into()))
        );
        assert_eq!(fill(&[], &m, None, None), (None, None));
    }

    #[test]
    fn matches_aliases_and_drops_an_effort_the_harness_lacks() {
        let m = manifest();
        let defs = [d("agy", None, Some("turbo"))];
        assert_eq!(fill(&defs, &m, None, None), (None, None));
        let defs = [d("agy", Some("x"), Some("low"))];
        assert_eq!(
            fill(&defs, &m, None, None),
            (Some("x".into()), Some("low".into()))
        );
    }

    #[test]
    fn saves_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        assert_eq!(read(&file).unwrap(), vec![]);
        let saved = save(
            &file,
            &[
                d("codex", None, Some("high")),
                d("antigravity", Some(" gemini-4-neon "), None),
                d("kiro", Some(""), None),
            ],
        )
        .unwrap();
        assert_eq!(
            saved,
            vec![
                d("antigravity", Some("gemini-4-neon"), None),
                d("codex", None, Some("high")),
            ]
        );
        assert_eq!(read(&file).unwrap(), saved);
        assert!(save(&file, &[d("a", Some("x"), None), d("a", Some("y"), None)]).is_err());
    }
}
