//! Quark's tools and turn signals for an OpenCode worker.
//!
//! OpenCode takes neither an MCP server nor a plugin on its command line. It
//! does read one more configuration from a variable, on top of the person's
//! own files (checked with OpenCode 2.6.7: `opencode debug config
//! --standalone` lists them all). So a launch gets a configuration of its
//! own in the environment, and nothing is written to the worktree or the
//! person's config folders. It adds three things:
//!
//! - quarkd's worker MCP server, as `quark`. Its address holds the worker's
//!   token, so the configuration names the variable it is in;
//! - an `allow` rule for each of that server's tools, and no other rule: the
//!   person's rules decide everything else;
//! - the plugin `opencode_worker.ts`, which signals turns.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use quark_core::harness::HarnessManifest;
use serde_json::json;

use crate::prepare::WORKER_TOOLS;

/// The `[hooks] install` value of OpenCode.
const OPENCODE: &str = "opencode-plugin";
const PLUGIN: &str = include_str!("opencode_worker.ts");
/// OpenCode loads a folder, by the `server.ts` in it.
const PLUGIN_FILE: &str = "server.ts";
const CONFIG_FILE: &str = "opencode.json";

/// The configuration itself. OpenCode reads it after the person's and the
/// project's files.
const CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";
/// The path of a configuration file. OpenCode reads it between the
/// person's files and the project's, so a project can override it.
const FILE_ENV: &str = "OPENCODE_CONFIG";

/// The file Quark's plugin says in, inside the worker's tools folder, why
/// OpenCode has no Quark tools.
pub const PROBLEM_FILE: &str = "problem";

/// What a launch adds: variables, and files to write before it starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wiring {
    pub env: BTreeMap<String, String>,
    pub files: Vec<(PathBuf, String)>,
}

/// The wiring for a worker of `m` whose tools folder is `dir`, or `None`
/// when `m` is not OpenCode. `env` is the launch's environment and
/// `inherited` names the variables it is added to: a variable the person
/// uses is theirs, so the other one carries Quark's configuration. With both
/// in use the worker starts without it, and the error says so.
pub fn wire(
    m: &HarnessManifest,
    dir: &Path,
    env: &BTreeMap<String, String>,
    inherited: &BTreeSet<String>,
) -> Option<Result<Wiring, String>> {
    m.hooks.as_ref().filter(|h| h.install == OPENCODE)?;
    let taken = |name: &str| {
        inherited.contains(name)
            || env.contains_key(name)
            || env.contains_key(&format!("QUARK_SECRET_{name}"))
    };
    let mut files = vec![(dir.join(PLUGIN_FILE), PLUGIN.to_string())];
    let (name, value) = if !taken(CONTENT_ENV) {
        (CONTENT_ENV, config(dir, CONTENT_ENV))
    } else if !taken(FILE_ENV) {
        let file = dir.join(CONFIG_FILE);
        files.push((file.clone(), config(dir, FILE_ENV)));
        (FILE_ENV, file.to_string_lossy().into_owned())
    } else {
        return Some(Err(format!(
            "{CONTENT_ENV} and {FILE_ENV} are both set, so OpenCode starts without Quark's tools \
             and turn signals; the worker reports through its status file"
        )));
    };
    Some(Ok(Wiring {
        env: BTreeMap::from([(name.to_string(), value)]),
        files,
    }))
}

/// Quark's configuration, carried by `variable`.
fn config(dir: &Path, variable: &str) -> String {
    let allow: Vec<_> = WORKER_TOOLS
        .iter()
        .map(|t| json!({"action": format!("quark_{t}"), "resource": "*", "effect": "allow"}))
        .collect();
    json!({
        "mcp": {"servers": {"quark": {
            "type": "remote",
            "url": "{env:QUARK_MCP_URL}",
            "oauth": false,
            // Tools of their own for the model, not functions for a script.
            "codemode": false,
        }}},
        "permissions": allow,
        "plugins": [{"package": dir, "options": {"variable": variable}}],
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;
    use serde_json::Value;

    const DIR: &str = "/state/p/t1/g1/tools";

    fn wired(env: &[(&str, &str)], inherited: &[&str]) -> Result<Wiring, String> {
        let reg = ManifestRegistry::builtin();
        let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        let inherited = inherited.iter().map(|k| k.to_string()).collect();
        let m = reg.get("opencode").unwrap();
        wire(m, Path::new(DIR), &env.collect(), &inherited).expect("OpenCode is wired")
    }

    fn check_config(text: &str) {
        let c: Value = serde_json::from_str(text).unwrap();
        // Only these keys: nothing here sets a model, a provider or an agent.
        let keys: Vec<&String> = c.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["mcp", "permissions", "plugins"]);
        let servers = c["mcp"]["servers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers["quark"]["url"], "{env:QUARK_MCP_URL}");
        assert_eq!(servers["quark"]["codemode"], false);
        assert_eq!(c["plugins"][0]["package"], DIR);
        // Each rule allows one of Quark's tools by its whole name, so a
        // person's server called `quark_x` gains nothing.
        let rules = c["permissions"].as_array().unwrap();
        assert_eq!(rules.len(), WORKER_TOOLS.len());
        for (rule, tool) in rules.iter().zip(WORKER_TOOLS) {
            assert_eq!(rule["action"], format!("quark_{tool}"));
            assert_eq!(rule["effect"], "allow");
        }
    }

    #[test]
    fn a_launch_gets_a_configuration_of_its_own() {
        let w = wired(&[("QUARK_MCP_URL", "http://q/mcp/t1/secret")], &[]).unwrap();
        assert_eq!(w.env.keys().collect::<Vec<_>>(), [CONTENT_ENV]);
        check_config(&w.env[CONTENT_ENV]);
        assert_eq!(w.files.len(), 1);
        assert_eq!(w.files[0].0, Path::new(DIR).join("server.ts"));
        assert!(w.files[0].1.contains("QUARK_HOOK_URL"));
        // The worker's token is in no file and no configuration.
        assert!(!format!("{w:?}").contains("secret"));
    }

    #[test]
    fn a_variable_the_person_uses_is_left_alone() {
        let theirs = [(CONTENT_ENV, r#"{"model":"a/b"}"#)];
        let secret = [("QUARK_SECRET_OPENCODE_CONFIG_CONTENT", "keychain:x")];
        for w in [
            wired(&[], &[CONTENT_ENV]),
            wired(&theirs, &[]),
            wired(&secret, &[]),
        ] {
            let w = w.unwrap();
            assert_eq!(w.env.keys().collect::<Vec<_>>(), [FILE_ENV]);
            let file = w
                .files
                .iter()
                .find(|(p, _)| w.env[FILE_ENV] == *p.to_string_lossy());
            check_config(&file.expect("the file is written").1);
        }
        // Using only the file variable does not get in the way.
        let w = wired(&[(FILE_ENV, "/home/u/oc.json")], &[]).unwrap();
        assert_eq!(w.env.keys().collect::<Vec<_>>(), [CONTENT_ENV]);

        let err = wired(&theirs, &[FILE_ENV]).unwrap_err();
        assert!(err.contains("status file"), "{err}");
        assert!(!err.contains("a/b"), "{err}");
    }

    #[test]
    fn only_opencode_is_wired() {
        let reg = ManifestRegistry::builtin();
        for m in crate::builtin().iter().filter(|m| m.id != "opencode") {
            let m = reg.get(&m.id).unwrap();
            let got = wire(m, Path::new(DIR), &BTreeMap::new(), &BTreeSet::new());
            assert!(got.is_none(), "{}", m.id);
        }
    }
}
