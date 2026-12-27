//! Declarative harness manifests.
//!
//! Each agent CLI is described by one TOML manifest loaded at runtime, so a
//! new harness needs no quarkd release. This module defines the schema as
//! serde types; `quark-harness` owns parsing (TOML), the built-in manifests
//! and the plugin host. Field names are the TOML keys.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::Result;

/// Current manifest schema version, the `schema` key.
pub const MANIFEST_SCHEMA: u32 = 1;

/// Values of `turn_signals.busy` and `turn_signals.turn_end`.
pub const SIGNAL_SOURCES: &[&str] = &["hooks", "extension", "transcript", "pane", "none"];

/// One harness, as written in `<id>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessManifest {
    pub schema: u32,
    /// Stable id such as `claude-code`.
    pub id: String,
    pub name: String,
    /// Other names an engine reports for this harness, such as firstmate's
    /// adapter name `claude` for `claude-code`.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Which neutral roles may run on it (`coordinator`, `worker`, ...).
    #[serde(default)]
    pub roles: Vec<String>,
    pub detect: Detect,
    #[serde(default)]
    pub models: Models,
    /// Effort levels the harness accepts, lowest first; empty for none.
    #[serde(default)]
    pub efforts: Vec<String>,
    pub launch: Launch,
    #[serde(default)]
    pub account: Option<Account>,
    #[serde(default)]
    pub hooks: Option<Hooks>,
    pub turn_signals: TurnSignals,
    #[serde(default)]
    pub transcript: Option<TranscriptLocator>,
    pub keys: Keys,
    #[serde(default)]
    pub quota: Option<QuotaSource>,
    /// Escape hatch for behavior a manifest cannot express.
    #[serde(default)]
    pub plugin: Option<Plugin>,
}

/// How to find the executable and tell it is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detect {
    /// Executable names looked up on `PATH`, in order.
    pub bins: Vec<String>,
    /// Home-relative paths tried when none is on `PATH`.
    #[serde(default)]
    pub fallback_bins: Vec<String>,
    /// Arguments that print a version, such as `["--version"]`.
    #[serde(default)]
    pub version_args: Vec<String>,
    #[serde(default)]
    pub install_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Models {
    /// `free_form` (any id), `provider_qualified` (a `provider/model` id),
    /// `listed` (only `known`), `automatic` (the harness picks; a configured
    /// model is ignored) or `none`.
    #[serde(default = "default_selection")]
    pub selection: String,
    #[serde(default)]
    pub known: Vec<String>,
    #[serde(default)]
    pub default: Option<String>,
    /// Where a person can see the list, shown in the app.
    #[serde(default)]
    pub discovery: Option<String>,
    /// A command printing the harness's model catalog as JSON (a `models`
    /// list of objects with `model_id` or `id`, or of strings). When set, a
    /// launch naming a model the catalog does not list is refused, for
    /// harnesses that silently start their default on an unknown id. A
    /// catalog that cannot be read lets the launch go ahead.
    #[serde(default)]
    pub list: Vec<String>,
    /// A command printing the models a model picker offers, run as each
    /// enabled account; never used to refuse a launch. Absent, `list` is
    /// used. Its output is read as `catalog_format` says.
    #[serde(default)]
    pub catalog: Vec<String>,
    /// `json` (as `list`; objects may name the id `model_id`, `id`, `slug`
    /// or `selector`, and one with `visibility: "hide"` is left out),
    /// `lines` (the first word of each line that is a model id) or `table`
    /// (a header line, then `provider  model  …` rows, read as `provider/model`).
    #[serde(default)]
    pub catalog_format: Option<String>,
}

fn default_selection() -> String {
    "free_form".into()
}

impl Default for Models {
    fn default() -> Self {
        Self {
            selection: default_selection(),
            known: Vec::new(),
            default: None,
            discovery: None,
            list: Vec::new(),
            catalog: Vec::new(),
            catalog_format: None,
        }
    }
}

/// Launch command. `{model}`, `{effort}`, `{prompt}`, `{prompt_file}` and
/// `{cwd}` are substituted anywhere inside an argument; an argument whose
/// placeholder has no value is dropped. `optional` flags go just before the
/// first argument carrying `{prompt}` or `{prompt_file}` (before the flag in
/// front of it, whose value it may be), else at the end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Flag/placeholder pairs such as `["--model", "{model}"]` added only
    /// when the placeholder has a value.
    #[serde(default)]
    pub optional: Vec<Vec<String>>,
    /// How the brief reaches the agent: `argv` (through `{prompt}` or
    /// `{prompt_file}`), `stdin`, or `paste` (typed into the composer once
    /// the agent is ready).
    #[serde(default = "default_prompt_via")]
    pub prompt_via: String,
    /// How a brief that starts with a dash is kept from being read as an
    /// option when it goes out as a standalone `{prompt}` argument: the
    /// string `"separator"` puts `--` in front of it (only for an agent
    /// whose parser was confirmed to treat `--` as end-of-options), or
    /// any other string is put on a neutral first line above the brief,
    /// so the argument no longer starts with a dash. Optional: a
    /// manifest that omits it (for example one a person wrote before the
    /// field existed) gets the neutral first line `Task:`, which is safe
    /// for any parser. Flag-embedded (`--prompt={prompt}`) and pasted
    /// briefs need none. The built-in manifests all set it; a test
    /// enforces that, so a built-in never relies on the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash_prompt: Option<String>,
    /// Arguments added to continue the agent's latest conversation in its
    /// working directory, such as Claude Code's `["--continue"]`; empty
    /// when the harness cannot.
    #[serde(default)]
    pub resume: Vec<String>,
    /// The whole command that continues the agent's latest conversation,
    /// used instead of `argv` plus `resume` when resuming is a subcommand
    /// that must come before the prompt, such as Codex's
    /// `codex resume --last <prompt>`. Placeholders and `optional` work as
    /// in `argv`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_argv: Vec<String>,
    /// The id Quark gives the agent's new conversation, with `{uuid}` for a
    /// fresh random part, for a harness that takes one (`{agent_session}` in
    /// `argv` or `optional`). Quark then knows which conversation is the
    /// worker's from the start (OpenCode's `ses_{uuid}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Questions the harness asks on start that the engine answers before
    /// typing anything in.
    #[serde(default)]
    pub dialogs: Vec<Dialog>,
    /// A short first message for a worker of a harness that takes its brief
    /// on the command line but only offers a model its MCP tools from the
    /// second turn on (the Antigravity CLI). A worker that gets Quark's
    /// tools starts on this message instead, and the brief is typed in once
    /// that turn is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_up: Option<String>,
    /// Press Enter once more this many milliseconds after typing the
    /// brief or a steering message, for a harness that can leave a pasted
    /// message unsent. Enter on an empty composer does nothing.
    #[serde(default)]
    pub enter_again_ms: Option<u64>,
    /// One-time agreements the harness asks for on its first run on a
    /// machine (IBM Bob's license). Never answered by the engine on its
    /// own: once a person has given one, it is written on every machine
    /// before the harness starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consents: Vec<Consent>,
}

/// A one-time agreement a harness asks for on its first run, and where the
/// harness records that it was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    /// Names it within the harness (`license`).
    pub id: String,
    /// What a person is asked to accept, e.g. `IBM Bob license`.
    pub title: String,
    /// Where its text is, relative to the directory of the harness's
    /// executable once symlinks are followed (Bob's npm package keeps it
    /// beside `bob.js`), so the person reads what the installed version
    /// ships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_near_bin: Option<String>,
    /// Text that, all on screen together, is the harness asking for it.
    pub detect: Vec<String>,
    /// The home-relative JSON file the harness records it in.
    pub file: String,
    /// The top-level key set to `true` there once it is given.
    pub key: String,
    /// Set by the engine for a launch when a person has given it; never in
    /// a manifest file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub given: bool,
}

impl Launch {
    /// Whether the harness can continue a conversation it logged.
    pub fn can_resume(&self) -> bool {
        !self.resume.is_empty() || !self.resume_argv.is_empty()
    }

    /// A fresh id for the agent's conversation, when the harness takes one.
    pub fn new_session_id(&self) -> Option<String> {
        let uuid = uuid::Uuid::now_v7().simple().to_string();
        Some(self.session_id.as_ref()?.replace("{uuid}", &uuid))
    }
}

/// A start-up question answered by moving a selector, such as Kiro's
/// trust-all-tools confirmation. It is read from the visible screen only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dialog {
    /// Text that, all on screen together, is the dialog. Any one of them on
    /// screen alone means it is still drawing, so nothing is typed.
    pub detect: Vec<String>,
    /// The options in on-screen order, top first.
    pub options: Vec<String>,
    /// The option to pick; Enter is pressed only with the selector on it.
    pub choose: String,
    /// The selector shown before the highlighted option, such as `❯`.
    pub cursor: String,
}

fn default_prompt_via() -> String {
    "paste".into()
}

/// Per-account configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// Variable pointing the harness at an account's config directory;
    /// absent when the harness supports only its default account.
    #[serde(default)]
    pub env: Option<String>,
    /// Home-relative config directory of the default account.
    pub config_dir: String,
    /// API-key variables.
    #[serde(default)]
    pub auth_env: Vec<String>,
    /// Credential files relative to the config directory.
    #[serde(default)]
    pub auth_files: Vec<String>,
    /// Login Keychain services (generic passwords) that hold the default
    /// account's login on macOS.
    #[serde(default)]
    pub auth_keychain: Vec<String>,
    /// `auth_env`, `auth_files` and `auth_keychain` are the only credential
    /// sources.
    #[serde(default)]
    pub auth_exhaustive: bool,
    /// Variable that signs the harness in with an API key, for a harness
    /// whose extra accounts are keys rather than directories. Quark keeps
    /// each key in the Keychain and sets it only on the worker's launch.
    #[serde(default)]
    pub key_env: Option<String>,
    /// Variable Quark sets to a key account's team, for a launch flag such
    /// as `["--team-id", "{env:BOB_TEAM_ID}"]` in `launch.optional`.
    #[serde(default)]
    pub team_env: Option<String>,
    /// Variable that signs the harness in on a worker host, from a token
    /// the person keeps for the account (`CLAUDE_CODE_OAUTH_TOKEN` from
    /// `claude setup-token`). An account's config directory is this
    /// machine's and does not travel.
    #[serde(default)]
    pub host_token_env: Option<String>,
    /// The command that makes a host token, shown where the person sets
    /// one.
    #[serde(default)]
    pub host_token_command: Option<String>,
}

/// Harness hooks that post events to quarkd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    /// `claude-settings`, `codex-config`, `gemini-settings`, ...: how
    /// `quark-harness` installs them for one task.
    pub install: String,
    /// Harness hook names mapped to neutral worker signals (`busy`,
    /// `turn_end`, `report`).
    #[serde(default)]
    pub events: BTreeMap<String, String>,
}

/// How quarkd tells the agent is busy and when its turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSignals {
    /// `hooks`, `extension` (an engine-owned plugin loaded into the
    /// harness), `transcript`, `pane` or `none`.
    pub busy: String,
    pub turn_end: String,
    /// One line for people, such as `Claude Code hooks (UserPromptSubmit,
    /// Stop)`.
    #[serde(default)]
    pub summary: Option<String>,
    /// Pane text that means the agent is waiting, for `pane` signals.
    #[serde(default)]
    pub idle_patterns: Vec<String>,
    /// Screen text the harness prints when a turn dies on an error that
    /// passes by itself (the connection dropped, the host slept mid-reply)
    /// and then waits at its prompt. Shown near the bottom of a screen that
    /// stays still, it means the worker stalled and is asked to carry on.
    /// Never a rate limit or a refused sign-in: carrying on does not help
    /// those.
    #[serde(default)]
    pub stall_patterns: Vec<String>,
    /// Screen text that means the launch itself was refused, such as an
    /// OpenCode model with no variant for the effort a rule named
    /// (`Variant unavailable for genesis/glimmer: low`). Carrying on does
    /// not help, and neither does asking again: the worker is marked
    /// unhealthy and its task blocked at once, with the line as the reason.
    ///
    /// Left out when empty: a worker host's relay can be a release behind
    /// quarkd, and refuses a manifest with a field it doesn't know. The same
    /// goes for any field added here later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fatal_patterns: Vec<String>,
}

/// Where the session log lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptLocator {
    /// A format `quark-transcript` reads, such as `claude-jsonl`.
    pub format: String,
    /// Directory inside the account's config directory.
    pub dir: String,
    /// How a session maps to a file: `cwd-slug`, `newest` or `session-id`.
    #[serde(default = "default_key")]
    pub key: String,
}

fn default_key() -> String {
    "cwd-slug".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keys {
    /// Key names sent to interrupt a turn, such as `["Escape"]`.
    pub interrupt: Vec<String>,
    /// Text typed to exit cleanly, such as `/exit`.
    pub exit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaSource {
    /// Quota provider name (`claude`, `codex`, `bob`, `kiro`), or `none`.
    pub provider: String,
    /// The harness signs in to many providers (Pi, OpenCode): Accounts
    /// reads every login it holds, one row per provider, under the
    /// harness's own id. Dispatch still takes `provider`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logins: bool,
}

/// Behavior implemented outside the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Plugin {
    /// A WASM module path relative to the manifest.
    Wasm { module: String },
    /// A subprocess speaking JSON lines on stdin and stdout.
    Subprocess { argv: Vec<String> },
}

impl HarnessManifest {
    /// Checks a loader runs after parsing, before registering the manifest.
    pub fn validate(&self) -> Result<()> {
        let bad = |m: String| {
            Err(crate::CoreError::Invalid(format!(
                "harness {}: {m}",
                self.id
            )))
        };
        if self.schema != MANIFEST_SCHEMA {
            return bad(format!("schema {} (want {MANIFEST_SCHEMA})", self.schema));
        }
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return bad("id must be lowercase letters, digits and dashes".into());
        }
        if self.detect.bins.is_empty() {
            return bad("detect.bins is empty".into());
        }
        if self.launch.argv.is_empty() {
            return bad("launch.argv is empty".into());
        }
        if !matches!(self.launch.prompt_via.as_str(), "argv" | "stdin" | "paste") {
            return bad(format!("launch.prompt_via {:?}", self.launch.prompt_via));
        }
        if self.launch.prompt_via == "argv"
            && !self
                .launch
                .argv
                .iter()
                .any(|a| a.contains("{prompt}") || a.contains("{prompt_file}"))
        {
            return bad("launch.prompt_via is argv but no argument has {prompt}".into());
        }
        if let Some(id) = &self.launch.session_id {
            let mut args = (self.launch.argv.iter()).chain(self.launch.optional.iter().flatten());
            if !id.contains("{uuid}") || !args.any(|a| a.contains("{agent_session}")) {
                return bad("launch.session_id needs {uuid}, and {agent_session} in argv".into());
            }
        }
        if let Some(a) = &self.account {
            if a.team_env.is_some() && a.key_env.is_none() {
                return bad("account.team_env needs account.key_env".into());
            }
        }
        for d in &self.launch.dialogs {
            if d.detect.is_empty() || d.cursor.is_empty() || !d.options.contains(&d.choose) {
                return bad("launch.dialogs needs detect, cursor and choose among options".into());
            }
        }
        if !matches!(
            self.models.selection.as_str(),
            "free_form" | "provider_qualified" | "listed" | "automatic" | "none"
        ) {
            return bad(format!("models.selection {:?}", self.models.selection));
        }
        for (key, v) in [
            ("busy", &self.turn_signals.busy),
            ("turn_end", &self.turn_signals.turn_end),
        ] {
            if !SIGNAL_SOURCES.contains(&v.as_str()) {
                return bad(format!("turn_signals.{key} {v:?}"));
            }
        }
        Ok(())
    }
}

/// The set of manifests quarkd knows, built-in and user-supplied.
#[async_trait]
pub trait HarnessRegistry: Send + Sync {
    async fn list(&self) -> Result<Vec<HarnessManifest>>;

    async fn get(&self, id: &str) -> Result<HarnessManifest> {
        self.list()
            .await?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| crate::CoreError::NotFound(format!("harness {id}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> HarnessManifest {
        serde_json::from_value(serde_json::json!({
            "schema": 1,
            "id": "claude-code",
            "name": "Claude Code",
            "roles": ["coordinator", "worker"],
            "detect": { "bins": ["claude"], "version_args": ["--version"] },
            "efforts": ["low", "medium", "high", "xhigh", "max"],
            "launch": {
                "argv": ["claude"],
                "optional": [["--model", "{model}"], ["--effort", "{effort}"]]
            },
            "account": { "env": "CLAUDE_CONFIG_DIR", "config_dir": ".claude" },
            "turn_signals": { "busy": "hooks", "turn_end": "hooks" },
            "transcript": { "format": "claude-jsonl", "dir": "projects" },
            "keys": { "interrupt": ["Escape"], "exit": "/exit" }
        }))
        .unwrap()
    }

    #[test]
    fn an_older_relay_can_read_a_manifest_that_names_no_fatal_patterns() {
        let mut m = claude();
        let signals =
            |m: &HarnessManifest| serde_json::to_value(m).unwrap()["turn_signals"].clone();
        assert!(signals(&m).get("fatal_patterns").is_none());
        m.turn_signals.fatal_patterns = vec!["Variant unavailable".into()];
        assert_eq!(signals(&m)["fatal_patterns"][0], "Variant unavailable");
    }

    #[test]
    fn parses_with_defaults_and_validates() {
        let m = claude();
        assert_eq!(m.models.selection, "free_form");
        assert_eq!(m.launch.prompt_via, "paste");
        assert_eq!(m.transcript.as_ref().unwrap().key, "cwd-slug");
        m.validate().unwrap();
    }

    #[test]
    fn each_new_conversation_gets_its_own_id() {
        let mut m = claude();
        assert_eq!(m.launch.new_session_id(), None);
        m.launch.session_id = Some("ses_{uuid}".into());
        assert!(m.validate().is_err(), "nothing hands the id to the agent");
        (m.launch.optional).push(vec!["--session".into(), "{agent_session}".into()]);
        m.validate().unwrap();
        let ids = [(); 2].map(|()| m.launch.new_session_id().unwrap());
        assert!(ids
            .iter()
            .all(|id| id.starts_with("ses_") && id.len() == 36));
        assert_ne!(ids[0], ids[1]);
        m.launch.session_id = Some("ses_same".into());
        assert!(m.validate().is_err());
    }

    #[test]
    fn rejects_bad_manifests() {
        let mut m = claude();
        m.id = "Claude Code".into();
        assert!(m.validate().is_err());
        let mut m = claude();
        m.turn_signals.busy = "telepathy".into();
        assert!(m.validate().is_err());
        let mut m = claude();
        m.schema = 2;
        assert!(m.validate().is_err());
        let unknown = serde_json::json!({ "schema": 1, "bogus": true });
        assert!(serde_json::from_value::<HarnessManifest>(unknown).is_err());
    }
}
