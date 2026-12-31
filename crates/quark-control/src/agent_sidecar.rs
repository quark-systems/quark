//! A deployment's agent sidecar on its Quark Clusters
//! (docs/configuration/agent-sidecar.md).
//!
//! A deployment may run a daemon of its own beside the coding agents in every
//! actor of a Cluster, its core and its worker hosts (the workspace image
//! starts it). Quark Cloud is deployed with the sidecar's settings
//! ([`CONFIG_VAR`]) and the environment agents need to reach it
//! ([`AGENT_ENV_VAR`]). Each Cluster's core asks for them here
//! ([`core_agent_sidecar`]), with its owner's ids; it writes the settings for
//! the sidecar in every actor and gives the environment to every agent it
//! starts. Deployed without [`CONFIG_VAR`], the sidecar is off: a Cluster's
//! core is told so, and no other data plane is told anything.

use std::collections::BTreeMap;

use anyhow::{bail, Context};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Serialize;
use serde_json::{json, Value};

use crate::api::{core_caller, ApiError, ApiResult, St};
use crate::db::DataPlane;

/// The sidecar's settings: a JSON object of [`KEY_PREFIX`] keys and string
/// values. Unset or blank: no sidecar; `{}` is one with only Quark's settings.
pub const CONFIG_VAR: &str = "QUARK_CONTROL_AGENT_SIDECAR_CONFIG";
/// The environment every agent starts with, such as a variable naming the
/// sidecar's address: a JSON object of variable names and string values.
pub const AGENT_ENV_VAR: &str = "QUARK_CONTROL_AGENT_SIDECAR_AGENT_ENV";

/// Every settings key starts with this, so nothing in the sidecar's file can
/// change the shell that reads it (`PATH`, `LD_PRELOAD`, ...).
pub const KEY_PREFIX: &str = "AGENT_SIDECAR_";
/// The keys Quark writes in the sidecar's settings itself: the ids of the
/// person who owns the runtime, of their org, and of the actor the file is in
/// (the core writes that one, the same across cold boots).
pub const USER_ID_KEY: &str = "AGENT_SIDECAR_USER_ID";
pub const ORG_ID_KEY: &str = "AGENT_SIDECAR_ORG_ID";
pub const RUNTIME_ID_KEY: &str = "AGENT_SIDECAR_RUNTIME_ID";

/// Agent variables a deployment may not set, by prefix, and why. Quark sets
/// these for each agent itself, or they change how every program in the
/// actor runs: a deployment's value would break agents, not point them at
/// the sidecar.
const REFUSED_AGENT_ENV_PREFIXES: &[(&str, &str)] = &[
    (
        "QUARK_",
        "Quark's own: how an agent reaches Quark, its task and its secrets",
    ),
    ("GH_", "the Project's GitHub access"),
    ("GIT_", "the commit identity on worker hosts"),
    ("AWS_CONTAINER_", "the Project's AWS credentials endpoint"),
    ("LD_", "the dynamic linker, for every program in the actor"),
];
/// Agent variables a deployment may not set, by name, and why.
const REFUSED_AGENT_ENV_NAMES: &[(&str, &str)] = &[
    ("GITHUB_TOKEN", "the Project's GitHub access"),
    ("PATH", "where every program in the actor is found"),
    ("HOME", "where every program in the actor keeps its files"),
    ("SHELL", "the shell every program in the actor starts"),
    ("USER", "who the actor's programs run as"),
];

/// Most keys in either object, and the longest name and value: every actor
/// gets the settings and every agent the environment.
const MAX_KEYS: usize = 64;
const MAX_NAME: usize = 128;
const MAX_VALUE: usize = 4096;

/// What the deployment set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// The sidecar's settings, written to its file in every actor.
    pub config: BTreeMap<String, String>,
    /// What every agent starts with.
    pub agent_env: BTreeMap<String, String>,
}

/// The settings this Quark Cloud was deployed with; `None`: no sidecar.
/// An error names what is wrong, so quark-control refuses to start with it.
pub fn settings() -> anyhow::Result<Option<Settings>> {
    parse(
        std::env::var(CONFIG_VAR).ok().as_deref(),
        std::env::var(AGENT_ENV_VAR).ok().as_deref(),
    )
}

/// [`settings`] from the two variables' values.
pub fn parse(config: Option<&str>, agent_env: Option<&str>) -> anyhow::Result<Option<Settings>> {
    let Some(config) = set(config) else {
        if set(agent_env).is_some() {
            bail!("{AGENT_ENV_VAR} is set without {CONFIG_VAR}: agents would point at a sidecar that isn't there");
        }
        return Ok(None);
    };
    let config = object(config).context(CONFIG_VAR)?;
    let agent_env = match set(agent_env) {
        Some(v) => object(v).context(AGENT_ENV_VAR)?,
        None => BTreeMap::new(),
    };
    for (k, v) in &config {
        if let Some(why) = config_key_problem(k) {
            bail!("{CONFIG_VAR}: {k}: {why}");
        }
        if let Some(why) = value_problem(v) {
            bail!("{CONFIG_VAR}: {k}: {why}");
        }
    }
    for (k, v) in &agent_env {
        if let Some(why) = agent_env_name_problem(k) {
            bail!("{AGENT_ENV_VAR}: {k}: {why}");
        }
        if let Some(why) = value_problem(v) {
            bail!("{AGENT_ENV_VAR}: {k}: {why}");
        }
    }
    Ok(Some(Settings { config, agent_env }))
}

/// `value` when it is set and not blank.
fn set(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// A JSON object of strings.
fn object(value: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let map: BTreeMap<String, String> =
        serde_json::from_str(value).context("not a JSON object of string values")?;
    if map.len() > MAX_KEYS {
        bail!("more than {MAX_KEYS} keys");
    }
    Ok(map)
}

/// A name a shell takes as a variable: a letter or `_`, then letters, digits
/// and `_`.
fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Why `key` can't be one of the sidecar's settings, or `None`.
fn config_key_problem(key: &str) -> Option<&'static str> {
    if key.len() > MAX_NAME {
        return Some("name too long");
    }
    let Some(rest) = key.strip_prefix(KEY_PREFIX) else {
        return Some("starts with AGENT_SIDECAR_");
    };
    // Upper case after the prefix, so every key reads the same in the file.
    let ok = !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !ok {
        return Some("after AGENT_SIDECAR_, use upper-case letters, digits and _");
    }
    if [USER_ID_KEY, ORG_ID_KEY, RUNTIME_ID_KEY].contains(&key) {
        return Some("Quark writes this one itself");
    }
    None
}

/// Why agents can't be given `name`, or `None`.
fn agent_env_name_problem(name: &str) -> Option<&'static str> {
    if name.len() > MAX_NAME {
        return Some("name too long");
    }
    if !is_shell_name(name) {
        return Some("not a variable name: letters, digits and _, not starting with a digit");
    }
    if let Some((_, why)) = REFUSED_AGENT_ENV_NAMES.iter().find(|(n, _)| *n == name) {
        return Some(why);
    }
    if let Some((_, why)) = REFUSED_AGENT_ENV_PREFIXES
        .iter()
        .find(|(p, _)| name.starts_with(p))
    {
        return Some(why);
    }
    None
}

/// Why `value` can't be a setting's or a variable's value, or `None`. The
/// sidecar's file holds each as `KEY='value'` on one line, which a shell and
/// the sidecar's supervisor (which strips the quotes, nothing more) read
/// alike: so one line, and no `'`.
fn value_problem(value: &str) -> Option<&'static str> {
    if value.len() > MAX_VALUE {
        return Some("value too long");
    }
    if value.contains(['\n', '\r', '\0']) {
        return Some("a value is one line");
    }
    if value.contains('\'') {
        return Some("a value has no single quote (use double quotes)");
    }
    None
}

/// What a Cluster's core is told: off, or the settings with its owner's ids.
fn answer(settings: Option<&Settings>, d: &DataPlane) -> Value {
    match settings {
        None => json!({"enabled": false}),
        Some(s) => json!({
            "enabled": true,
            "config": s.config,
            "agent_env": s.agent_env,
            // The runtime's owner (none for one made before owners were
            // kept) and their org, for the sidecar to act for.
            "user_id": d.created_by,
            "org_id": d.org_id,
        }),
    }
}

/// The agent sidecar's settings, for a Cluster's core. Only a Quark
/// Cluster's actors run the sidecar, so any other data plane gets 404.
pub async fn core_agent_sidecar(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    if d.region != "cluster" {
        return Err(ApiError::not_found("agent sidecar on this data plane"));
    }
    Ok(Json(answer(settings()?.as_ref(), &d)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(config: &str, env: &str) -> Settings {
        parse(Some(config), Some(env)).unwrap().unwrap()
    }

    fn refused(config: &str, env: &str) -> String {
        format!("{:#}", parse(Some(config), Some(env)).unwrap_err())
    }

    #[test]
    fn unset_or_blank_means_no_sidecar() {
        assert_eq!(parse(None, None).unwrap(), None);
        assert_eq!(parse(Some(""), Some("  ")).unwrap(), None);
        // `{}`: a sidecar with only Quark's settings.
        assert_eq!(parse(Some("{}"), None).unwrap(), Some(Settings::default()));
        // Agents pointed at a sidecar that isn't there is a mistake.
        let env = r#"{"FOO_URL": "http://127.0.0.1:1"}"#;
        assert!(format!("{:#}", parse(None, Some(env)).unwrap_err()).contains("without"));
    }

    #[test]
    fn settings_and_agent_env_are_kept_as_given() {
        let s = ok(
            r#"{"AGENT_SIDECAR_SETUP_COMMAND": "sidecar setup --quiet", "AGENT_SIDECAR_URL": "https://x.example/a?b=\"c\""}"#,
            r#"{"FOO_BASE_URL": "http://127.0.0.1:4141", "http_proxy": ""}"#,
        );
        assert_eq!(
            s.config["AGENT_SIDECAR_SETUP_COMMAND"],
            "sidecar setup --quiet"
        );
        assert_eq!(s.config["AGENT_SIDECAR_URL"], "https://x.example/a?b=\"c\"");
        assert_eq!(s.agent_env["FOO_BASE_URL"], "http://127.0.0.1:4141");
        assert_eq!(s.agent_env["http_proxy"], "");
        // The environment is optional.
        assert!(ok(r#"{"AGENT_SIDECAR_A": "1"}"#, "").agent_env.is_empty());
    }

    #[test]
    fn settings_keys_are_the_sidecars_own() {
        for (key, why) in [
            ("PATH", "not prefixed"),
            ("AGENT_SIDECAR_", "nothing after the prefix"),
            ("AGENT_SIDECAR_lower", "lower case"),
            ("AGENT_SIDECAR_A-B", "a dash"),
            ("AGENT_SIDECAR_USER_ID", "Quark's"),
            ("AGENT_SIDECAR_ORG_ID", "Quark's"),
            ("AGENT_SIDECAR_RUNTIME_ID", "Quark's"),
        ] {
            let config = json!({ key: "v" }).to_string();
            assert!(parse(Some(&config), None).is_err(), "{key}: {why}");
        }
        assert!(parse(Some(r#"{"AGENT_SIDECAR_A": "x\ny"}"#), None).is_err());
        assert!(parse(Some(r#"{"AGENT_SIDECAR_A": "it's"}"#), None).is_err());
        assert!(parse(Some(r#"{"AGENT_SIDECAR_A": 1}"#), None).is_err());
        assert!(parse(Some("[]"), None).is_err());
        let long = json!({ "AGENT_SIDECAR_A": "x".repeat(MAX_VALUE + 1) }).to_string();
        assert!(parse(Some(&long), None).is_err());
    }

    #[test]
    fn agents_keep_the_variables_quark_sets_for_them() {
        let config = r#"{"AGENT_SIDECAR_A": "1"}"#;
        for name in [
            "QUARK_MCP_URL",
            "QUARK_SECRET_GH_TOKEN",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GIT_AUTHOR_NAME",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "LD_PRELOAD",
            "PATH",
            "HOME",
            "SHELL",
            "USER",
            "1ABC",
            "A-B",
            "",
        ] {
            let env = json!({ name: "v" }).to_string();
            assert!(
                refused(config, &env).contains(AGENT_ENV_VAR),
                "{name:?} is refused"
            );
        }
        // Not prefixes of their own: names that only start the same way.
        for name in ["GHOST_URL", "PATHS", "USERNAME_HINT", "AWS_REGION", "_X"] {
            let env = json!({ name: "v" }).to_string();
            assert!(ok(config, &env).agent_env.contains_key(name), "{name}");
        }
    }

    #[test]
    fn a_core_is_told_off_or_the_settings_with_its_owner() {
        let d = DataPlane {
            id: "dp_1".into(),
            org_id: "org_1".into(),
            name: "mine".into(),
            region: "cluster".into(),
            status: "active".into(),
            jwks: None,
            address: None,
            version: None,
            epoch: None,
            nodes: None,
            last_seen: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            created_by: Some("usr_1".into()),
        };
        assert_eq!(answer(None, &d), json!({"enabled": false}));
        let s = ok(r#"{"AGENT_SIDECAR_A": "1"}"#, r#"{"B": "2"}"#);
        assert_eq!(
            answer(Some(&s), &d),
            json!({"enabled": true, "config": {"AGENT_SIDECAR_A": "1"}, "agent_env": {"B": "2"},
                   "user_id": "usr_1", "org_id": "org_1"})
        );
    }
}
