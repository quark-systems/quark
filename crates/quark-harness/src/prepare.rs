//! Getting a harness past its first-run questions in a folder, before an
//! agent is started there.
//!
//! Claude Code opens a folder it has not seen on "Do you trust this
//! folder?", a first run with `--dangerously-skip-permissions` on a
//! bypass-permissions warning, an `ANTHROPIC_API_KEY` it has not seen on
//! "Do you want to use this API key?", and a fresh machine on its text
//! style and sign-in screens. Each takes a brief or a message typed in with
//! Enter as its answer, mostly "No, exit". [`prepare_folder`] records the
//! answers in the agent's config directory first, the same entries Claude
//! Code writes when a person gives them: `hasCompletedOnboarding`, the
//! key's `customApiKeyResponses` and the folder's `hasTrustDialogAccepted`
//! in `.claude.json`, and `skipDangerousModePermissionPrompt` in
//! `settings.json`. Nothing is written into the folder itself, so a
//! worker's worktree stays clean, and nothing beyond those answers changes.
//!
//! IBM Bob gets Quark's worker hooks in its settings (Bob keeps one
//! settings file), each a no-op unless `QUARK_HOOK_URL` is set, and Quark's
//! worker tools as a plugin folder in the worktree that git ignores.
//!
//! The Kiro CLI gets both in an agent file of Quark's own in
//! `~/.kiro/agents`, used only by the workers Quark starts with it.
//!
//! IBM Bob asks before every read, write or edit outside its workspace,
//! whatever `--auto-approve` says, unless the person opted those tool groups
//! in; a worker writes its status file outside its worktree, so it would
//! stall on its first report. That opt-in is the person's trust boundary,
//! so [`launch_warnings`] only checks it, read-only.
//!
//! The Antigravity CLI gets them in its global hooks file
//! (`~/.gemini/config/hooks.json`), as one named hook that is likewise a
//! no-op without `QUARK_HOOK_URL`: agy reads hooks from there or from the
//! workspace's `.agents/`, which in a worktree would be the repository's.
//!
//! Claude Code, Codex and Pi get their hooks and tools on the command line,
//! from the manifest.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quark_core::harness::HarnessManifest;
use serde_json::{json, Value};

/// The `[hooks] install` value of harnesses with Claude Code's config.
const CLAUDE: &str = "claude-settings";
const CONFIG_ENV: &str = "CLAUDE_CONFIG_DIR";
/// The `[hooks] install` value of IBM Bob.
const BOB: &str = "bob-settings";
/// The tool groups a Bob worker needs outside its workspace.
const BOB_GROUPS: [&str; 3] = ["read", "write", "edit"];
/// The `[hooks] install` value of the Antigravity CLI.
const AGY: &str = "agy-hooks";
/// The `[hooks] install` value of the Kiro CLI.
const KIRO: &str = "kiro-hooks";
/// The name of Quark's hook in agy's hooks file.
const AGY_HOOK: &str = "quark-worker";

/// The variable a worker's hook URL is in.
const HOOK_ENV: &str = "QUARK_HOOK_URL";
/// The variable a worker's Quark MCP endpoint is in.
const MCP_ENV: &str = "QUARK_MCP_URL";

/// The tools of Quark's worker MCP server (`quark_worker::mcp::tools`), for
/// a harness that asks before a tool its settings do not name.
pub const WORKER_TOOLS: &[&str] = &[
    "report",
    "ask",
    "learned",
    "pull_request",
    "artifact",
    "artifacts",
    "read_artifact",
    "resolve_comment",
    "recall",
    "done",
];

/// Record that `folder` is trusted and the bypass-permissions warning was
/// accepted, for the account `env` selects (its `CLAUDE_CONFIG_DIR`, else
/// the default under `home`). A no-op for harnesses that ask neither.
pub fn prepare_folder(
    m: &HarnessManifest,
    folder: &Path,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
) -> std::io::Result<()> {
    // One-time agreements a person gave (IBM Bob's license), in the
    // harness's own config on this machine, so it does not ask again here.
    if let Some(home) = home {
        for c in m.launch.consents.iter().filter(|c| c.given) {
            edit_json(&home.join(&c.file), |v| v[c.key.as_str()] = json!(true))?;
        }
    }
    let worker = env.get(MCP_ENV).is_some_and(|u| !u.is_empty());
    if m.id == "codex" {
        write_codex_login(env, home)?;
    }
    if m.id == "kiro" {
        write_kiro_login(env, home)?;
    }
    if let Some(h) = m.hooks.as_ref().filter(|h| h.install == BOB) {
        if worker {
            install_bob_tools(folder)?;
        }
        return match home {
            Some(home) => install_bob_hooks(h, home),
            None => Ok(()),
        };
    }
    if let Some(h) = m.hooks.as_ref().filter(|h| h.install == KIRO) {
        return match kiro_agent_file(env, home).filter(|_| worker) {
            Some(file) => install_kiro_agent(h, &file),
            None => Ok(()),
        };
    }
    if let Some(h) = m.hooks.as_ref().filter(|h| h.install == AGY) {
        return match home {
            Some(home) => install_agy_hooks(h, home),
            None => Ok(()),
        };
    }
    if m.hooks.as_ref().is_none_or(|h| h.install != CLAUDE) {
        return Ok(());
    }
    let (state, settings) = match env.get(CONFIG_ENV).filter(|d| !d.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            (dir.join(".claude.json"), dir.join("settings.json"))
        }
        None => {
            let Some(home) = home else {
                return Ok(());
            };
            (
                home.join(".claude.json"),
                home.join(".claude").join("settings.json"),
            )
        }
    };
    let mut keys = vec![folder.to_string_lossy().into_owned()];
    if let Ok(real) = folder.canonicalize() {
        let real = real.to_string_lossy().into_owned();
        if !keys.contains(&real) {
            keys.push(real);
        }
    }
    // An API key in the agent's environment opens Claude Code on "Detected
    // a custom API key… Do you want to use this API key?", with "No" picked.
    // The key is the one the account (or the org, at a Cluster's edge) gives
    // the agent, so it is approved the way Claude Code records a person's
    // yes: by its last 20 characters.
    let api_key = env
        .get(API_KEY_ENV)
        .cloned()
        .or_else(|| std::env::var(API_KEY_ENV).ok())
        .filter(|k| !k.is_empty() && !k.starts_with("keychain:"));
    // An agent signed in without its first-run screens (a token, a key, a
    // cloud provider, or a login saved on this machine) must not open on
    // them (text style, then sign-in), which would take the brief as
    // answers. One with no sign-in at all keeps them, for a person to sign
    // in through.
    let signed_in = api_key.is_some()
        || env
            .iter()
            .any(|(k, v)| !v.is_empty() && SIGN_IN_ENV.iter().any(|s| k.ends_with(s)))
        || SIGN_IN_ENV
            .iter()
            .any(|s| std::env::var(s).is_ok_and(|v| !v.is_empty()))
        || settings
            .parent()
            .is_some_and(|d| d.join(".credentials.json").is_file());
    edit_json(&state, |v| {
        if signed_in {
            v["hasCompletedOnboarding"] = json!(true);
        }
        if let Some(key) = &api_key {
            approve_api_key(v, key);
        }
        for key in &keys {
            let p = &mut v["projects"][key.as_str()];
            if !p.is_object() {
                *p = json!({});
            }
            p["hasTrustDialogAccepted"] = json!(true);
        }
    })?;
    edit_json(&settings, |v| {
        v["skipDangerousModePermissionPrompt"] = json!(true);
    })
}

/// The variable a Codex launch carries a placeholder ChatGPT login in
/// (quarkd's `person_agents::CODEX_LOGIN_ENV`): base64 of its `auth.json`.
const CODEX_LOGIN_ENV: &str = "QUARK_CODEX_CHATGPT_AUTH";

/// Writes the placeholder ChatGPT login a Codex launch carries into the
/// account's `CODEX_HOME`, else `~/.codex` under `home` (a worker host's),
/// with `last_refresh` now so Codex doesn't try to refresh it. Its tokens
/// are placeholders the Quark Cluster's edge replaces with the owner's own.
fn write_codex_login(env: &BTreeMap<String, String>, home: Option<&Path>) -> std::io::Result<()> {
    use base64::Engine as _;
    let Some(raw) = env.get(CODEX_LOGIN_ENV).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let bad = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{CODEX_LOGIN_ENV}: {what}"),
        )
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|_| bad("not base64"))?;
    let mut login: Value = serde_json::from_slice(&bytes).map_err(|_| bad("not JSON"))?;
    if !login["tokens"]["access_token"].is_string() {
        return Err(bad("no ChatGPT tokens"));
    }
    login["last_refresh"] = json!(time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default());
    let dir = match env.get("CODEX_HOME").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => match home {
            Some(h) => h.join(".codex"),
            None => return Ok(()),
        },
    };
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(".auth.json.quark");
    std::fs::write(&tmp, login.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, dir.join("auth.json"))
}

/// The variable a Kiro launch carries a placeholder Builder ID login in
/// (quarkd's `person_agents::KIRO_LOGIN_ENV`): base64 of
/// `{"token", "registration"}`, the rows Kiro keeps its login in.
const KIRO_LOGIN_ENV: &str = "QUARK_KIRO_SSO_LOGIN";
/// Kiro's rows in its store's `auth_kv` table.
const KIRO_TOKEN_KEY: &str = "kirocli:odic:token";
const KIRO_REGISTRATION_KEY: &str = "kirocli:odic:device-registration";

/// Kiro's store under `home`: its data directory (`XDG_DATA_HOME` on Linux
/// when `env` sets it) and `data.sqlite3`.
fn kiro_store(env: &BTreeMap<String, String>, home: &Path) -> PathBuf {
    let data = if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else {
        match env.get("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => home.join(".local").join("share"),
        }
    };
    data.join("kiro-cli").join("data.sqlite3")
}

/// Signs Kiro in under `home` with the placeholder Builder ID login a launch
/// carries, dated ten years out so Kiro never refreshes it itself. Its
/// tokens are placeholders the Quark Cluster's edge replaces with the
/// owner's own.
///
/// Kiro makes its store on first run, with tables of its own, so a missing
/// store is made by running `kiro-cli whoami` once; then the two rows are
/// written as `kiro-cli login` writes them.
fn write_kiro_login(env: &BTreeMap<String, String>, home: Option<&Path>) -> std::io::Result<()> {
    write_kiro_login_wait(env, home, std::time::Duration::from_secs(5))
}

fn write_kiro_login_wait(
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    busy_timeout: std::time::Duration,
) -> std::io::Result<()> {
    use base64::Engine as _;
    let Some(raw) = env.get(KIRO_LOGIN_ENV).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let Some(home) = home else {
        return Ok(());
    };
    let bad = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{KIRO_LOGIN_ENV}: {what}"),
        )
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|_| bad("not base64"))?;
    let login: Value = serde_json::from_slice(&bytes).map_err(|_| bad("not JSON"))?;
    let (mut token, mut registration) = (login["token"].clone(), login["registration"].clone());
    if !token["access_token"].is_string() || !registration["client_id"].is_string() {
        return Err(bad("no Builder ID login"));
    }
    let later = (time::OffsetDateTime::now_utc() + time::Duration::days(3650))
        .replace_nanosecond(0)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    token["expires_at"] = json!(later);
    registration["client_secret_expires_at"] = json!(later);
    let store = kiro_store(env, home);
    if !store.is_file() {
        make_kiro_store(env, home);
    }
    if !store.is_file() {
        return Err(std::io::Error::other(format!(
            "Kiro made no store at {}",
            store.display()
        )));
    }
    let db = rusqlite::Connection::open(&store).map_err(db_err)?;
    db.busy_timeout(busy_timeout).map_err(db_err)?;
    for (key, value) in [
        (KIRO_TOKEN_KEY, token),
        (KIRO_REGISTRATION_KEY, registration),
    ] {
        db.execute(
            "INSERT INTO auth_kv (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value.to_string()],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

/// A Kiro store error as an `io::Error`, keeping a locked store's kind:
/// a store another process holds for a moment is `ResourceBusy`, so a
/// launch can retry it instead of failing the task over a passing lock.
fn db_err(e: rusqlite::Error) -> std::io::Error {
    use rusqlite::ffi::ErrorCode;
    let kind = match &e {
        rusqlite::Error::SqliteFailure(f, _) => match f.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => std::io::ErrorKind::ResourceBusy,
            _ => std::io::ErrorKind::InvalidData,
        },
        _ => std::io::ErrorKind::Other,
    };
    std::io::Error::new(kind, e.to_string())
}

/// Runs `kiro-cli whoami` under `home` so Kiro makes its store, giving up
/// after 30 seconds. Its answer doesn't matter: nobody is signed in yet.
fn make_kiro_store(env: &BTreeMap<String, String>, home: &Path) {
    let mut cmd = std::process::Command::new("kiro-cli");
    cmd.arg("whoami")
        .env("HOME", home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(path) = env.get("PATH") {
        cmd.env("PATH", path);
    }
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Claude Code's sign-in token variable; Quark's secret-backed forms
/// (`QUARK_SECRET_…`, `QUARK_HOST_SECRET_…`) end with it too.
const TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Variables that sign Claude Code in without its first-run screens.
const SIGN_IN_ENV: &[&str] = &[
    TOKEN_ENV,
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
];

/// The API key variable Claude Code asks about before using it.
const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// Record `key` as approved in Claude Code's state `v`
/// (`customApiKeyResponses`), as Claude Code does when a person says yes:
/// its last 20 characters, moved out of `rejected` if a person once said no.
fn approve_api_key(v: &mut Value, key: &str) {
    let chars: Vec<char> = key.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(20)..].iter().collect();
    let r = &mut v["customApiKeyResponses"];
    if !r.is_object() {
        *r = json!({});
    }
    for list in ["approved", "rejected"] {
        if !r[list].is_array() {
            r[list] = json!([]);
        }
    }
    let rejected = r["rejected"].as_array_mut().expect("an array");
    rejected.retain(|k| k.as_str() != Some(tail.as_str()));
    let approved = r["approved"].as_array_mut().expect("an array");
    if !approved.iter().any(|k| k.as_str() == Some(tail.as_str())) {
        approved.push(json!(tail));
    }
}

/// Marks the hook commands Quark owns in a harness's settings.
const QUARK_HOOK_MARK: &str = "# QUARK WORKER HOOK";

/// The command a hook runs for `event`: POST to the worker's hook URL when
/// the harness runs as a Quark worker, nothing otherwise. The harness's
/// output and the hook payload are not used, and a failure never fails the hook.
fn hook_command(event: &str) -> String {
    format!(
        "if [ -n \"$QUARK_WORKER_TOKEN\" ] && [ -n \"$QUARK_HOOK_URL\" ]; then printf 'Authorization: Bearer %s\n' \"$QUARK_WORKER_TOKEN\" | curl -fsS -m 5 -H @- -X POST -d '' \"$QUARK_HOOK_URL/{event}\" >/dev/null 2>&1; elif [ -n \"$QUARK_HOOK_URL\" ]; then curl -fsS -m 5 -X POST -d '' \"$QUARK_HOOK_URL/{event}\" >/dev/null 2>&1 </dev/null; fi; exit 0 {QUARK_HOOK_MARK}"
    )
}

/// Add a Quark hook for each event the manifest maps to Bob's settings
/// (`~/.bob/settings/settings.json`: Bob keeps one login and one settings
/// file, so a worker reads the person's). The hook does nothing outside a
/// Quark worker. Other hooks are left as they are, and an outdated Quark
/// hook is replaced.
fn install_bob_hooks(h: &quark_core::harness::Hooks, home: &Path) -> std::io::Result<()> {
    install_settings_hooks(h, &home.join(".bob").join("settings").join("settings.json"))
}

/// Add or refresh a Quark hook for each of the manifest's hook events in a
/// Claude Code-style settings file, leaving other hooks alone.
fn install_settings_hooks(h: &quark_core::harness::Hooks, path: &Path) -> std::io::Result<()> {
    edit_json(path, |v| {
        if !v["hooks"].is_object() {
            v["hooks"] = json!({});
        }
        for event in h.events.keys() {
            let list = &mut v["hooks"][event.as_str()];
            if !list.is_array() {
                *list = json!([]);
            }
            let list = list.as_array_mut().expect("an array");
            let ours = |g: &Value| {
                g["hooks"].as_array().is_some_and(|hs| {
                    hs.iter().any(|h| {
                        h["command"]
                            .as_str()
                            .is_some_and(|c| c.contains(QUARK_HOOK_MARK))
                    })
                })
            };
            let entry = json!({"hooks": [{
                "type": "command",
                "command": hook_command(event),
                "timeout": 10,
            }]});
            match list.iter().position(ours) {
                Some(i) => list[i] = entry,
                None => list.push(entry),
            }
        }
    })
}

/// Give the Bob worker in `folder` Quark's tools, as a workspace plugin of
/// Quark's own: Bob has no flag for an MCP server, its global `mcp.json`
/// would show the server in the person's own Bob too, and the workspace's
/// `mcp.json` may be the repository's. The folder ignores itself, so it
/// never shows in `git status` or a commit, and it holds no address: Bob
/// reads it from the worker's environment, so it stays right when the
/// worktree is used again.
fn install_bob_tools(folder: &Path) -> std::io::Result<()> {
    let dir = folder.join(".bob").join("plugins").join("quark-worker");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(".gitignore"), "*\n")?;
    let plugin = json!({
        "name": "quark-worker",
        "version": "1.0.0",
        "description": "Quark's tools for this worker",
    });
    let mcp = json!({"mcpServers": {"quark": {
        "type": "streamable-http",
        "url": format!("${{env:{MCP_ENV}}}"),
        "headers": {"Authorization": "Bearer ${env:QUARK_WORKER_TOKEN}"},
        "alwaysAllow": WORKER_TOOLS,
    }}});
    edit_json(&dir.join("plugin.json"), |v| *v = plugin)?;
    edit_json(&dir.join("mcp.json"), |v| *v = mcp)
}

/// The agent a Kiro worker runs as, in Kiro's user agents.
pub(crate) const KIRO_AGENT: &str = "quark-worker";

/// Kiro's agent file for workers under `home` (or the `KIRO_HOME` in `env`).
fn kiro_agent_file(env: &BTreeMap<String, String>, home: Option<&Path>) -> Option<PathBuf> {
    let kiro = match env.get("KIRO_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home?.join(".kiro"),
    };
    Some(kiro.join("agents").join(format!("{KIRO_AGENT}.json")))
}

/// Write the agent Kiro workers run as ([`KIRO_AGENT`]): Kiro's default
/// behaviour, with the person's own MCP servers, steering and AGENTS.md, plus
/// Quark's tools and a hook for each event the manifest maps. When the person
/// chose a default agent of their own, a worker keeps that one's settings.
/// The addresses come from the worker's environment, so every worker shares
/// the file and it does nothing until Quark names it with `--agent`.
fn install_kiro_agent(h: &quark_core::harness::Hooks, file: &Path) -> std::io::Result<()> {
    let agents = file.parent().unwrap_or(file);
    let read = |p: PathBuf| -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
    };
    let chosen = agents
        .parent()
        .and_then(|kiro| read(kiro.join("settings").join("cli.json")))
        .and_then(|v| Some(v["chat.defaultAgent"].as_str()?.to_string()))
        .filter(|name| !name.contains(['/', '\\']) && name != KIRO_AGENT)
        .and_then(|name| read(agents.join(format!("{name}.json"))))
        .filter(Value::is_object);
    let mut agent = chosen.unwrap_or_else(|| json!({ "tools": "*", "includeMcpJson": true }));
    agent["name"] = json!(KIRO_AGENT);
    agent["description"] =
        json!("Workers Quark starts. Quark writes this file; edits here are replaced.");
    if !agent["mcpServers"].is_object() {
        agent["mcpServers"] = json!({});
    }
    agent["mcpServers"]["quark"] = json!({ "url": format!("${{{MCP_ENV}}}"), "headers": {"Authorization": "Bearer ${QUARK_WORKER_TOKEN}"} });
    if let Some(tools) = agent["tools"].as_array_mut() {
        if !tools.iter().any(|t| t == "*" || t == "@quark") {
            tools.push(json!("@quark"));
        }
    }
    if !agent["permissions"].is_object() {
        agent["permissions"] = json!({});
    }
    if !agent["permissions"]["rules"].is_array() {
        agent["permissions"]["rules"] = json!([]);
    }
    let rules = agent["permissions"]["rules"]
        .as_array_mut()
        .expect("an array");
    rules.push(json!({ "capability": "mcp", "match": ["quark/*"], "effect": "allow" }));
    if !agent["hooks"].is_object() {
        agent["hooks"] = json!({});
    }
    for event in h.events.keys() {
        // Kiro's agent files spell `UserPromptSubmit` `userPromptSubmit`.
        let mut key = event.clone();
        key[..1].make_ascii_lowercase();
        let list = &mut agent["hooks"][key.as_str()];
        if !list.is_array() {
            *list = json!([]);
        }
        let hook = json!({ "command": hook_command(event) });
        list.as_array_mut().expect("an array").push(hook);
    }
    edit_json(file, |v| *v = agent)
}

/// agy's global hooks file under `home`.
fn agy_hooks_file(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("hooks.json")
}

/// The command an agy hook runs for `event`: POST to the worker's hook URL
/// when agy runs as a Quark worker, nothing otherwise. agy reads a hook's
/// output as JSON, so it prints an empty object either way; agy's payload
/// is not used, and a failure never fails the hook.
fn agy_hook_command(event: &str) -> String {
    format!(
        "if [ -n \"$QUARK_WORKER_TOKEN\" ] && [ -n \"$QUARK_HOOK_URL\" ]; then printf 'Authorization: Bearer %s\n' \"$QUARK_WORKER_TOKEN\" | curl -fsS -m 5 -H @- -X POST -d '' \"$QUARK_HOOK_URL/{event}\" >/dev/null 2>&1; elif [ -n \"$QUARK_HOOK_URL\" ]; then curl -fsS -m 5 -X POST -d '' \"$QUARK_HOOK_URL/{event}\" >/dev/null 2>&1 </dev/null; fi; echo '{{}}' {QUARK_HOOK_MARK}"
    )
}

/// Set Quark's named hook ([`AGY_HOOK`]) in agy's global hooks file, one
/// handler per event the manifest maps. agy's hooks file is an object of
/// named hooks, so the person's own hooks sit beside it untouched.
fn install_agy_hooks(h: &quark_core::harness::Hooks, home: &Path) -> std::io::Result<()> {
    edit_json(&agy_hooks_file(home), |v| {
        let mut hook = serde_json::Map::new();
        for event in h.events.keys() {
            hook.insert(
                event.clone(),
                json!([{ "type": "command", "command": agy_hook_command(event), "timeout": 10 }]),
            );
        }
        v[AGY_HOOK] = Value::Object(hook);
    })
}

/// What a person should fix before `m` can work unattended under `home`,
/// one sentence each; empty when nothing is known to be missing.
pub fn launch_warnings(m: &HarnessManifest, home: Option<&Path>) -> Vec<String> {
    if m.hooks.as_ref().is_none_or(|h| h.install != BOB) {
        return Vec::new();
    }
    let Some(home) = home else {
        return Vec::new();
    };
    let path = home.join(".bob").join("settings").join("settings.json");
    let v: Value = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            return vec![format!(
                "could not read {} ({e}), so IBM Bob may stop to ask before writing its status file outside the worktree",
                path.display()
            )]
        }
    };
    let opted: Vec<&str> = v["approval"]["permissionOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| o["enableOutsideWorkspace"] == true)
        .filter_map(|o| o["groupId"].as_str())
        .collect();
    let missing: Vec<&str> = BOB_GROUPS
        .into_iter()
        .filter(|g| !opted.contains(g))
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "IBM Bob will stop to ask before touching files outside the worktree: add an \
         approval.permissionOptions entry {{\"groupId\": <group>, \"enableOutsideWorkspace\": true}} \
         for {} in {}",
        missing.join(", "),
        path.display()
    )]
}

/// Whether the harness's hooks reach quarkd. `Some(true)` when the launch
/// itself carries them (an argument for `QUARK_HOOK_URL`, as Claude Code's
/// `--settings`) or the harness's settings file names the variable in a hook
/// command. `None` when Quark cannot tell (no `[hooks]` section, or an
/// installer whose settings it does not read).
///
/// `Some(false)` matters: waiting for a busy signal that never comes would
/// always time out and paste the brief again into an agent already working
/// on it. So Claude Code with its hooks turned off, by the person or by
/// their organization, counts as `false`.
pub fn hooks_reach_quark(
    m: &HarnessManifest,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
) -> Option<bool> {
    let install = m.hooks.as_ref()?.install.as_str();
    let path = match install {
        CLAUDE => match env.get(CONFIG_ENV).filter(|d| !d.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("settings.json"),
            None => home?.join(".claude").join("settings.json"),
        },
        BOB => home?.join(".bob").join("settings").join("settings.json"),
        AGY => agy_hooks_file(home?),
        KIRO => kiro_agent_file(env, home)?,
        _ => return None,
    };
    let text = std::fs::read_to_string(path).unwrap_or_default();
    if install == CLAUDE {
        let set = |text: &str, key: &str| {
            serde_json::from_str::<Value>(text).is_ok_and(|v| v[key] == json!(true))
        };
        let managed = CLAUDE_MANAGED
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .any(|t| set(&t, "disableAllHooks") || set(&t, "allowManagedHooksOnly"));
        if managed || set(&text, "disableAllHooks") {
            return Some(false);
        }
    }
    let launched = env.get(HOOK_ENV).is_some_and(|u| !u.is_empty())
        && m.launch
            .optional
            .iter()
            .flatten()
            .any(|a| a.contains(HOOK_ENV));
    Some(launched || text.contains(HOOK_ENV))
}

/// Where an organization's Claude Code settings are, on macOS and Linux.
const CLAUDE_MANAGED: [&str; 2] = [
    "/Library/Application Support/ClaudeCode/managed-settings.json",
    "/etc/claude-code/managed-settings.json",
];

/// Read `path` as text, re-reading a few times over about a second when
/// what came back does not parse as JSON: several programs share files
/// like `~/.claude.json`, and one read in the middle of another's write
/// looks corrupt when the file is whole a moment later. `None` when the
/// file is missing (or vanishes while re-reading); any other read error
/// is returned at once.
fn read_json_retry(path: &Path) -> std::io::Result<Option<String>> {
    const ATTEMPTS: usize = 5;
    const BETWEEN: std::time::Duration = std::time::Duration::from_millis(250);
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                if s.trim().is_empty() || serde_json::from_str::<Value>(&s).is_ok() {
                    return Ok(Some(s));
                }
                last = Some(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(BETWEEN);
        }
    }
    Ok(last)
}

/// Apply `edit` to the JSON object at `path` (an empty object when the file
/// is missing), writing it back atomically only when it changed. A file
/// that is not a JSON object is left alone with an error.
fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) -> std::io::Result<()> {
    let old = read_json_retry(path)?;
    let mut v: Value = match &old {
        Some(s) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        })?,
        _ => json!({}),
    };
    if !v.is_object() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a JSON object", path.display()),
        ));
    }
    let before = v.clone();
    edit(&mut v);
    if old.is_some() && v == before {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("quark-{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)? + "\n")?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;

    fn read(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn worker_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            (MCP_ENV.to_string(), "http://q/mcp/t1/g1".to_string()),
            (HOOK_ENV.to_string(), "http://q/hooks/t1/g1".to_string()),
        ])
    }

    #[test]
    fn claude_codes_hooks_reach_quark_unless_they_are_turned_off() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // They ride on the command line, so nothing needs installing.
        assert_eq!(
            hooks_reach_quark(claude, &worker_env(), Some(home)),
            Some(true)
        );
        assert_eq!(
            hooks_reach_quark(claude, &BTreeMap::new(), Some(home)),
            Some(false)
        );
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"disableAllHooks":true}"#,
        )
        .unwrap();
        assert_eq!(
            hooks_reach_quark(claude, &worker_env(), Some(home)),
            Some(false)
        );
    }

    #[test]
    fn a_bob_worker_gets_quarks_tools_git_does_not_see() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let home = tempfile::tempdir().unwrap();
        let wt = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(wt.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        // Not a worker: nothing goes in the folder.
        prepare_folder(bob, wt.path(), &BTreeMap::new(), Some(home.path())).unwrap();
        assert!(!wt.path().join(".bob").exists());

        prepare_folder(bob, wt.path(), &worker_env(), Some(home.path())).unwrap();
        prepare_folder(bob, wt.path(), &worker_env(), Some(home.path())).unwrap();
        let mcp = read(&wt.path().join(".bob/plugins/quark-worker/mcp.json"));
        assert_eq!(mcp["mcpServers"]["quark"]["url"], "${env:QUARK_MCP_URL}");
        assert_eq!(git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn a_kiro_worker_runs_as_quarks_agent_over_the_persons_default() {
        let reg = ManifestRegistry::builtin();
        let kiro = reg.get("kiro").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let wt = home.join("wt");
        let file = home.join(".kiro/agents/quark-worker.json");
        prepare_folder(kiro, &wt, &BTreeMap::new(), Some(home)).unwrap();
        assert!(!file.exists());
        assert_eq!(
            hooks_reach_quark(kiro, &worker_env(), Some(home)),
            Some(false)
        );

        prepare_folder(kiro, &wt, &worker_env(), Some(home)).unwrap();
        let v = read(&file);
        assert_eq!(v["tools"], "*");
        assert_eq!(v["includeMcpJson"], true);
        assert_eq!(v["mcpServers"]["quark"]["url"], "${QUARK_MCP_URL}");
        assert!(v["hooks"]["userPromptSubmit"][0]["command"]
            .as_str()
            .unwrap()
            .contains("$QUARK_HOOK_URL/UserPromptSubmit"));
        assert!(v["hooks"]["stop"].is_array());
        assert_eq!(
            hooks_reach_quark(kiro, &worker_env(), Some(home)),
            Some(true)
        );

        // A default agent the person chose keeps its settings.
        std::fs::create_dir_all(home.join(".kiro/settings")).unwrap();
        std::fs::write(
            home.join(".kiro/settings/cli.json"),
            r#"{"chat.defaultAgent":"mine"}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".kiro/agents/mine.json"),
            r#"{"name":"mine","prompt":"Be brief.","tools":["read"],"mcpServers":{"db":{"url":"http://db"}},"hooks":{"stop":[{"command":"say done"}]}}"#,
        )
        .unwrap();
        for _ in 0..2 {
            prepare_folder(kiro, &wt, &worker_env(), Some(home)).unwrap();
        }
        let v = read(&file);
        assert_eq!(v["name"], "quark-worker");
        assert_eq!(v["prompt"], "Be brief.");
        assert_eq!(v["tools"], json!(["read", "@quark"]));
        assert_eq!(v["mcpServers"]["db"]["url"], "http://db");
        assert_eq!(v["hooks"]["stop"].as_array().unwrap().len(), 2);
        assert_eq!(read(&home.join(".kiro/agents/mine.json"))["name"], "mine");
    }

    #[test]
    fn hooks_reach_quark_only_when_a_hook_names_its_url() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let none = BTreeMap::new();
        assert_eq!(hooks_reach_quark(bob, &none, Some(home)), Some(false));
        let settings = home.join(".bob/settings/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"other"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(hooks_reach_quark(bob, &none, Some(home)), Some(false));
        std::fs::write(
            &settings,
            r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"command":"curl -X POST $QUARK_HOOK_URL/UserPromptSubmit"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(hooks_reach_quark(bob, &none, Some(home)), Some(true));

        // Claude Code reads the account's config directory first.
        let account = home.join("account");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::write(
            account.join("settings.json"),
            r#"{"hooks":{"x":"$QUARK_HOOK_URL"}}"#,
        )
        .unwrap();
        let env = BTreeMap::from([(
            CONFIG_ENV.to_string(),
            account.to_string_lossy().into_owned(),
        )]);
        assert_eq!(hooks_reach_quark(claude, &env, Some(home)), Some(true));
        assert_eq!(hooks_reach_quark(claude, &none, Some(home)), Some(false));

        // Installers Quark does not read, and no hooks at all: unknown.
        assert_eq!(
            hooks_reach_quark(reg.get("codex").unwrap(), &none, Some(home)),
            None
        );
    }

    #[test]
    fn installs_bob_hooks_once_and_keeps_the_rest() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let settings = home.join(".bob/settings/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            r#"{"ui":{"theme":"dark"},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"theirs"}]}]}}"#,
        )
        .unwrap();
        let none = BTreeMap::new();
        assert_eq!(hooks_reach_quark(bob, &none, Some(home)), Some(false));
        let folder = home.join("ws");
        prepare_folder(bob, &folder, &none, Some(home)).unwrap();
        prepare_folder(bob, &folder, &none, Some(home)).unwrap();
        let v = read(&settings);
        assert_eq!(v["ui"]["theme"], "dark");
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "theirs");
        for event in bob.hooks.as_ref().unwrap().events.keys() {
            let list = v["hooks"][event.as_str()].as_array().unwrap();
            let ours: Vec<_> = list
                .iter()
                .filter_map(|g| g["hooks"][0]["command"].as_str())
                .filter(|c| c.contains(QUARK_HOOK_MARK))
                .collect();
            assert_eq!(ours.len(), 1, "{event}");
            assert!(ours[0].contains(&format!("$QUARK_HOOK_URL/{event}")));
        }
        assert_eq!(hooks_reach_quark(bob, &none, Some(home)), Some(true));
        assert!(!folder.exists());
    }

    #[test]
    fn the_bob_hook_posts_only_inside_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("curl");
        std::fs::write(&curl, "#!/bin/sh\necho \"$@\" >> \"$0.args\"\nexit 7\n").unwrap();
        std::fs::set_permissions(&curl, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let run = |url: Option<&str>| {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(hook_command("Stop")).env("PATH", &path);
            c.env_remove("QUARK_HOOK_URL");
            if let Some(u) = url {
                c.env("QUARK_HOOK_URL", u);
            }
            c.output().unwrap()
        };
        let out = run(None);
        assert!(out.status.success() && out.stdout.is_empty());
        assert!(!dir.path().join("curl.args").exists());
        // A failing POST still succeeds, silently.
        let out = run(Some("http://127.0.0.1:9/worker/hooks/t/g"));
        assert!(out.status.success() && out.stdout.is_empty());
        let args = std::fs::read_to_string(dir.path().join("curl.args")).unwrap();
        assert!(args.contains("http://127.0.0.1:9/worker/hooks/t/g/Stop"));
    }

    #[test]
    fn installs_agy_hooks_beside_the_persons_own() {
        let reg = ManifestRegistry::builtin();
        let agy = reg.get("antigravity").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let none = BTreeMap::new();
        assert_eq!(hooks_reach_quark(agy, &none, Some(home)), Some(false));
        let file = home.join(".gemini/config/hooks.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"{"lint":{"PostToolUse":[{"matcher":"*","hooks":[{"command":"x"}]}]}}"#,
        )
        .unwrap();
        let folder = home.join("ws");
        prepare_folder(agy, &folder, &none, Some(home)).unwrap();
        prepare_folder(agy, &folder, &none, Some(home)).unwrap();
        let v = read(&file);
        assert_eq!(v["lint"]["PostToolUse"][0]["hooks"][0]["command"], "x");
        for event in ["PreInvocation", "Stop"] {
            let list = v[AGY_HOOK][event].as_array().unwrap();
            assert_eq!(list.len(), 1, "{event}");
            let cmd = list[0]["command"].as_str().unwrap();
            assert!(cmd.contains(&format!("$QUARK_HOOK_URL/{event}")), "{cmd}");
        }
        assert_eq!(hooks_reach_quark(agy, &none, Some(home)), Some(true));
        assert!(!folder.exists());
    }

    #[test]
    fn the_agy_hook_always_prints_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("curl");
        std::fs::write(&curl, "#!/bin/sh\necho \"$@\" >> \"$0.args\"\nexit 7\n").unwrap();
        std::fs::set_permissions(&curl, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let run = |url: Option<&str>| {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(agy_hook_command("Stop")).env("PATH", &path);
            c.env_remove("QUARK_HOOK_URL");
            if let Some(u) = url {
                c.env("QUARK_HOOK_URL", u);
            }
            c.output().unwrap()
        };
        let out = run(None);
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
        assert!(!dir.path().join("curl.args").exists());
        let out = run(Some("http://127.0.0.1:9/worker/hooks/t/g"));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
        let args = std::fs::read_to_string(dir.path().join("curl.args")).unwrap();
        assert!(args.contains("http://127.0.0.1:9/worker/hooks/t/g/Stop"));
    }

    #[test]
    fn hook_authorization_goes_through_stdin_not_argv() {
        // The token must reach curl as a header read from stdin (`-H @-`),
        // never as an expanded argument, which would put it in curl's argv.
        for cmd in [hook_command("Stop"), agy_hook_command("Stop")] {
            assert!(cmd.contains("-H @-"), "{cmd}");
            assert!(!cmd.contains("$auth"), "{cmd}");
            assert!(cmd.contains("printf 'Authorization: Bearer %s"), "{cmd}");
            assert!(cmd.contains("\"$QUARK_WORKER_TOKEN\""), "{cmd}");
        }
    }

    #[test]
    fn a_codex_launch_writes_its_placeholder_chatgpt_login() {
        use base64::Engine as _;
        let reg = ManifestRegistry::builtin();
        let codex = reg.get("codex").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        // Nothing to write without one.
        prepare_folder(codex, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        assert!(!home.join(".codex/auth.json").exists());
        let login = json!({"OPENAI_API_KEY": null, "last_refresh": "2020-01-01T00:00:00Z",
            "tokens": {"access_token": "a.b.c", "id_token": "a.b.c", "refresh_token": "r", "account_id": "acc-1"}});
        let env = BTreeMap::from([(
            CODEX_LOGIN_ENV.to_string(),
            base64::engine::general_purpose::STANDARD.encode(login.to_string()),
        )]);
        // A worker host: the default directory, made current.
        prepare_folder(codex, &folder, &env, Some(&home)).unwrap();
        let written = read(&home.join(".codex/auth.json"));
        assert_eq!(written["tokens"], login["tokens"]);
        assert_ne!(written["last_refresh"], "2020-01-01T00:00:00Z");
        // The account's own directory where the launch names one.
        let mut env = env;
        let own = dir.path().join("own");
        env.insert("CODEX_HOME".into(), own.display().to_string());
        prepare_folder(codex, &folder, &env, Some(&home)).unwrap();
        assert_eq!(
            read(&own.join("auth.json"))["tokens"]["account_id"],
            "acc-1"
        );
        // Anything else is refused, not written.
        env.insert(CODEX_LOGIN_ENV.into(), "not base64!".into());
        assert!(prepare_folder(codex, &folder, &env, Some(&home)).is_err());
    }

    #[test]
    fn a_kiro_launch_signs_in_with_its_placeholder_login() {
        use base64::Engine as _;
        let reg = ManifestRegistry::builtin();
        let kiro = reg.get("kiro").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        let no_bins = dir.path().join("bin");
        std::fs::create_dir_all(&no_bins).unwrap();
        let login = json!({
            "token": {"access_token": "placeholder", "refresh_token": "r", "region": "us-east-1",
                "start_url": "https://view.awsapps.com/start", "oauth_flow": "DeviceCode"},
            "registration": {"client_id": "c", "client_secret": "s", "region": "us-east-1"},
        });
        let mut env = BTreeMap::from([
            (
                KIRO_LOGIN_ENV.to_string(),
                base64::engine::general_purpose::STANDARD.encode(login.to_string()),
            ),
            ("PATH".to_string(), no_bins.display().to_string()),
        ]);
        // No store, and no Kiro to make one: refused, not made up.
        assert!(prepare_folder(kiro, &folder, &env, Some(&home)).is_err());
        // The store Kiro makes on first run, with a login of its own.
        let store = kiro_store(&env, &home);
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch(
            "CREATE TABLE auth_kv (key TEXT PRIMARY KEY, value TEXT); \
             CREATE TABLE state (key TEXT PRIMARY KEY, value BLOB); \
             INSERT INTO auth_kv VALUES ('kirocli:odic:token', '{}');",
        )
        .unwrap();
        prepare_folder(kiro, &folder, &env, Some(&home)).unwrap();
        prepare_folder(kiro, &folder, &env, Some(&home)).unwrap();
        let row = |key: &str| -> Value {
            let v: String = db
                .query_row("SELECT value FROM auth_kv WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .unwrap();
            serde_json::from_str(&v).unwrap()
        };
        let token = row(KIRO_TOKEN_KEY);
        assert_eq!(token["access_token"], "placeholder");
        assert!(token["expires_at"].as_str().unwrap() > "2035");
        assert_eq!(row(KIRO_REGISTRATION_KEY)["client_id"], "c");
        let rows: i64 = db
            .query_row("SELECT count(*) FROM auth_kv", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        // Anything else is refused, not written.
        env.insert(KIRO_LOGIN_ENV.into(), "not base64!".into());
        assert!(prepare_folder(kiro, &folder, &env, Some(&home)).is_err());
    }

    #[test]
    fn a_locked_kiro_store_is_a_busy_error_not_a_bad_login() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        let login = json!({
            "token": {"access_token": "placeholder", "refresh_token": "r"},
            "registration": {"client_id": "c", "client_secret": "s"},
        });
        let mut env = BTreeMap::from([(
            KIRO_LOGIN_ENV.to_string(),
            base64::engine::general_purpose::STANDARD.encode(login.to_string()),
        )]);
        env.insert(
            "XDG_DATA_HOME".into(),
            dir.path().join("xdg").display().to_string(),
        );
        let store = kiro_store(&env, &home);
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch(
            "CREATE TABLE auth_kv (key TEXT PRIMARY KEY, value TEXT); \
             CREATE TABLE state (key TEXT PRIMARY KEY, value BLOB);",
        )
        .unwrap();
        // Another process holds the store's write lock; the prepare's
        // `busy_timeout` expires and the failure must say the file is
        // busy, so a launch retries it instead of failing the task.
        let holder = rusqlite::Connection::open(&store).unwrap();
        holder
            .execute_batch("BEGIN EXCLUSIVE; INSERT INTO auth_kv VALUES ('hold', '1');")
            .unwrap();
        let err = write_kiro_login_wait(&env, Some(&home), std::time::Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ResourceBusy, "{err}");
    }

    #[test]
    fn a_state_file_half_written_then_completed_is_not_corrupt() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // Another program is writing ~/.claude.json: this read sees
        // half a file, the next one the whole of it.
        std::fs::write(home.join(".claude.json"), "{\"projects\":").unwrap();
        let writer_home = home.clone();
        let done = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::write(writer_home.join(".claude.json"), "{\"theme\":\"dark\"}\n").unwrap();
        });
        prepare_folder(claude, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        done.join().unwrap();
        let state = read(&home.join(".claude.json"));
        assert_eq!(state["theme"], "dark");
        assert_eq!(
            state["projects"][folder.display().to_string().as_str()]["hasTrustDialogAccepted"],
            true
        );
    }

    #[test]
    fn a_token_skips_claudes_first_run_screens() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        prepare_folder(claude, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        assert_eq!(
            read(&home.join(".claude.json"))["hasCompletedOnboarding"],
            Value::Null
        );
        let env = BTreeMap::from([(
            format!("QUARK_SECRET_{TOKEN_ENV}"),
            "quark/accounts/a/host-token".to_string(),
        )]);
        prepare_folder(claude, &folder, &env, Some(&home)).unwrap();
        assert_eq!(
            read(&home.join(".claude.json"))["hasCompletedOnboarding"],
            true
        );
    }

    #[test]
    fn an_api_key_is_approved_and_skips_the_first_run_screens() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let key = "sk-ant-api03-0123456789abcdefghijKLMNOPQRSTUVWXYZ";
        let tail = &key[key.len() - 20..];
        // A person once said no to it; Quark's launch says yes.
        std::fs::write(
            home.join(".claude.json"),
            format!(
                r#"{{"customApiKeyResponses":{{"approved":["other"],"rejected":["{tail}"]}}}}"#
            ),
        )
        .unwrap();
        let env = BTreeMap::from([(API_KEY_ENV.to_string(), key.to_string())]);
        prepare_folder(claude, &folder, &env, Some(&home)).unwrap();
        prepare_folder(claude, &folder, &env, Some(&home)).unwrap();
        let state = read(&home.join(".claude.json"));
        assert_eq!(state["hasCompletedOnboarding"], true);
        assert_eq!(
            state["customApiKeyResponses"],
            json!({"approved": ["other", tail], "rejected": []})
        );
    }

    #[test]
    fn a_saved_login_skips_claudes_first_run_screens() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
        prepare_folder(claude, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        let state = read(&home.join(".claude.json"));
        assert_eq!(state["hasCompletedOnboarding"], true);
        assert_eq!(state["customApiKeyResponses"], Value::Null);
    }

    #[test]
    fn trusts_the_folder_in_the_accounts_config() {
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        let account = dir.path().join("account");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::write(
            account.join(".claude.json"),
            r#"{"theme":"dark","projects":{"/other":{"allowedTools":[]}}}"#,
        )
        .unwrap();
        let env = BTreeMap::from([(
            CONFIG_ENV.to_string(),
            account.to_string_lossy().into_owned(),
        )]);
        prepare_folder(claude, &folder, &env, None).unwrap();
        let state = read(&account.join(".claude.json"));
        assert_eq!(state["theme"], "dark");
        assert_eq!(state["projects"]["/other"]["allowedTools"], json!([]));
        let key = folder.to_string_lossy();
        assert_eq!(
            state["projects"][key.as_ref()]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(
            read(&account.join("settings.json"))["skipDangerousModePermissionPrompt"],
            true
        );

        // The default account lives under the home directory.
        let home = dir.path().join("home");
        prepare_folder(claude, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        assert_eq!(
            read(&home.join(".claude.json"))["projects"][key.as_ref()]["hasTrustDialogAccepted"],
            true
        );
        assert!(home.join(".claude/settings.json").is_file());
        assert!(!folder.join(".claude").exists());
    }

    #[test]
    fn a_given_consent_is_written_where_the_harness_reads_it() {
        let reg = ManifestRegistry::builtin();
        let mut bob = (*reg.get("bob").unwrap().clone()).clone();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ws");
        let home = dir.path().join("home");
        let settings = home.join(".bob/settings/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, r#"{"approval":{"forbiddenApprovalGroups":[]}}"#).unwrap();
        // Not given: Quark writes nothing, so Bob asks.
        prepare_folder(&bob, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        assert_eq!(read(&settings)["licenseConsent"], Value::Null);
        bob.launch.consents[0].given = true;
        prepare_folder(&bob, &folder, &BTreeMap::new(), Some(&home)).unwrap();
        let v = read(&settings);
        assert_eq!(v["licenseConsent"], true);
        assert_eq!(v["approval"]["forbiddenApprovalGroups"], json!([]));
    }

    #[test]
    fn bob_needs_the_outside_workspace_opt_in() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let w = launch_warnings(bob, Some(dir.path()));
        assert!(w[0].starts_with("could not read"), "{w:?}");
        let settings = dir.path().join(".bob/settings/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            r#"{"approval":{"permissionOptions":[{"groupId":"read","enableOutsideWorkspace":true},{"groupId":"edit","enableOutsideWorkspace":false}]}}"#,
        )
        .unwrap();
        let w = launch_warnings(bob, Some(dir.path()));
        assert!(w[0].contains("for write, edit in "), "{w:?}");
        std::fs::write(
            &settings,
            r#"{"approval":{"permissionOptions":[{"groupId":"read","enableOutsideWorkspace":true},{"groupId":"write","enableOutsideWorkspace":true},{"groupId":"edit","enableOutsideWorkspace":true}]}}"#,
        )
        .unwrap();
        assert!(launch_warnings(bob, Some(dir.path())).is_empty());
        assert!(launch_warnings(reg.get("kiro").unwrap(), Some(dir.path())).is_empty());
    }

    #[test]
    fn other_harnesses_are_left_alone() {
        let reg = ManifestRegistry::builtin();
        let dir = tempfile::tempdir().unwrap();
        prepare_folder(
            reg.get("codex").unwrap(),
            dir.path(),
            &BTreeMap::new(),
            Some(dir.path()),
        )
        .unwrap();
        assert!(!dir.path().join(".claude.json").exists());
    }

    // --- Hook commands against a real local server -------------------------
    // Every real hook command -- the ones in the Claude Code and Codex
    // manifests and `hook_command` / `agy_hook_command` -- run under sh,
    // dash and bash, with a stand-in `curl` that records its arguments and
    // stdin and then forwards to the real curl. The server must get exactly
    // one Authorization header, and no recorded argument may hold the
    // token. The stand-in handles both stdin forms (`-H @-` and
    // `--config -`): it saves stdin to a file and hands the real curl that
    // file in place of the `-`/`@-`, since its own `cat` has read stdin
    // to EOF.

    const TEST_TOKEN: &str = "test-token-0123456789abcdef";

    fn real_curl() -> PathBuf {
        for p in ["/usr/bin/curl", "/bin/curl"] {
            if Path::new(p).is_file() {
                return PathBuf::from(p);
            }
        }
        PathBuf::from("curl")
    }

    fn fake_curl(dir: &Path) {
        let real = real_curl().display().to_string();
        let script = format!(
            "#!/bin/sh\n\
             use_stdin=0; prev=\"\"\n\
             for a in \"$@\"; do if {{ [ \"$prev\" = \"-H\" ] && [ \"$a\" = \"@-\" ]; }} || {{ [ \"$prev\" = \"--config\" ] && [ \"$a\" = \"-\" ]; }}; then use_stdin=1; fi; prev=\"$a\"; done\n\
             : > \"$CURL_LOG.args\"\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$CURL_LOG.args\"; done\n\
             if [ \"$use_stdin\" = 1 ]; then cat > \"$CURL_LOG.stdin\"; fi\n\
             {{ printf 'ARGS\\n'; cat \"$CURL_LOG.args\"; if [ \"$use_stdin\" = 1 ]; then printf 'STDIN\\n'; cat \"$CURL_LOG.stdin\"; fi; }} >> \"$CURL_LOG\"\n\
             if [ \"$use_stdin\" = 1 ]; then\n\
               set --; prev=\"\"\n\
               while IFS= read -r a; do\n\
                 if [ \"$prev\" = \"-H\" ] && [ \"$a\" = \"@-\" ]; then a=\"@$CURL_LOG.stdin\"; fi\n\
                 if [ \"$prev\" = \"--config\" ] && [ \"$a\" = \"-\" ]; then a=\"$CURL_LOG.stdin\"; fi\n\
                 set -- \"$@\" \"$a\"; prev=\"$a\"\n\
               done < \"$CURL_LOG.args\"\n\
               exec {real} \"$@\"\n\
             else\n\
               exec {real} \"$@\" </dev/null\n\
             fi\n"
        );
        let curl = dir.join("curl");
        std::fs::write(&curl, script).unwrap();
        std::fs::set_permissions(&curl, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }

    /// A one-shot HTTP server recording each request's headers.
    fn header_server(want: usize) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            for _ in 0..want {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match s.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                seen2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (port, seen)
    }

    fn shells() -> Vec<&'static str> {
        ["sh", "dash", "bash"]
            .into_iter()
            .filter(|s| {
                std::process::Command::new(s)
                    .arg("-c")
                    .arg("true")
                    .status()
                    .is_ok()
            })
            .collect()
    }

    fn run_hook(shell: &str, command: &str, dir: &Path, port: u16, token: Option<&str>) -> String {
        fake_curl(dir);
        let log = dir.join(format!("curl-{shell}.log"));
        std::fs::remove_file(&log).ok();
        let mut c = std::process::Command::new(shell);
        c.arg("-c")
            .arg(command)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .env("CURL_LOG", &log)
            .env(
                "QUARK_HOOK_URL",
                format!("http://127.0.0.1:{port}/hooks/t1/g1"),
            )
            .env_remove("QUARK_WORKER_TOKEN")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(t) = token {
            c.env("QUARK_WORKER_TOKEN", t);
        }
        let mut child = c.spawn().unwrap();
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"{\"session_id\":\"x\"}")
            .ok();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{shell} {command}: {:?}", out);
        let recorded = std::fs::read_to_string(&log).unwrap_or_default();
        // Only the ARGS section is a process's command line; the STDIN
        // section is where the token belongs.
        let args_section = recorded.split("STDIN").next().unwrap_or("");
        for line in args_section.lines() {
            assert!(
                !line.contains(TEST_TOKEN),
                "{shell} leaked token in argv: {line}"
            );
        }
        if token.is_some() {
            let stdin = recorded.split_once("STDIN").map(|(_, s)| s).unwrap_or("");
            assert!(
                stdin
                    .lines()
                    .any(|l| l.trim() == format!("Authorization: Bearer {TEST_TOKEN}")),
                "{shell}: stdin missing the header: {recorded}"
            );
        }
        recorded
    }

    #[test]
    fn claude_pretooluse_refuses_quark_tools_from_a_subagent_only() {
        if shells().is_empty() {
            return; // no shell on this host
        }
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        let settings = claude
            .launch
            .optional
            .iter()
            .find_map(|group| {
                group
                    .iter()
                    .position(|a| a == "--settings")
                    .map(|i| group[i + 1].split("{if:").next().unwrap().to_string())
            })
            .expect("Claude Code gets --settings");
        let v: Value = serde_json::from_str(&settings).unwrap();
        let guard = v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string();
        let matcher = v["hooks"]["PreToolUse"][0]["matcher"].as_str().unwrap();
        assert_eq!(matcher, "^mcp__quark__(?!recall$).+$");
        // The matcher is a JavaScript regular expression applied to the
        // real tool name (Claude Code hooks reference, "Matcher patterns":
        // a value with characters outside the exact-match set is tested
        // with RegExp.prototype.test). Encode that pattern here and check
        // it against every tool quarkd really offers: only `recall` may
        // slip past, so a new closed tool cannot be forgotten.
        let matcher_fires = |name: &str| {
            name.strip_prefix("mcp__quark__")
                .is_some_and(|rest| !rest.is_empty() && rest != "recall")
        };
        for tool in WORKER_TOOLS {
            assert_eq!(
                matcher_fires(&format!("mcp__quark__{tool}")),
                *tool != "recall",
                "matcher {matcher} and {tool}"
            );
        }
        assert!(!matcher_fires("mcp__other__done"));
        let run = |input: &str, token: bool| {
            let mut c = std::process::Command::new("sh");
            c.arg("-c")
                .arg(&guard)
                .env_remove("QUARK_WORKER_TOKEN")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped());
            if token {
                c.env("QUARK_WORKER_TOKEN", TEST_TOKEN);
            }
            let mut child = c.spawn().unwrap();
            use std::io::Write as _;
            child.stdin.take().unwrap().write_all(input.as_bytes()).ok();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let deny = run(
            r#"{"agent_id":"a1","agent_type":"Explore","tool_name":"mcp__quark__done"}"#,
            true,
        );
        assert!(deny.contains(r#""permissionDecision":"deny""#), "{deny}");
        assert!(deny.contains("Return your result"), "{deny}");
        // Every closed tool is denied from a subagent, and a closed
        // tool's name (or `recall`'s) inside the arguments cannot change
        // that: the matcher, not the script, exempts `recall`.
        for tool in WORKER_TOOLS {
            if *tool == "recall" {
                continue;
            }
            let out = run(
                &format!(r#"{{"agent_id":"a1","tool_name":"mcp__quark__{tool}"}}"#),
                true,
            );
            assert!(
                out.contains(r#""permissionDecision":"deny""#),
                "{tool}: {out}"
            );
            for value in WORKER_TOOLS {
                let out = run(
                    &format!(
                        r#"{{"agent_id":"a1","tool_name":"mcp__quark__done","tool_input":{{"summary":"mcp__quark__{value}"}}}}"#
                    ),
                    true,
                );
                assert!(
                    out.contains(r#""permissionDecision":"deny""#),
                    "{tool} with {value} in its arguments: {out}"
                );
            }
        }
        // The main session's own call is allowed, even when its
        // arguments merely mention `agent_id` as a value.
        assert!(run(r#"{"tool_name":"mcp__quark__done"}"#, true).is_empty());
        assert!(run(
            r#"{"tool_name":"mcp__quark__report","tool_input":{"note":"agent_id"}}"#,
            true
        )
        .is_empty());
        // `recall` from a subagent stays allowed because the matcher
        // never fires for it (checked against every tool above); the
        // script is only ever run for closed tools.
        // A foreign server's tool is likewise left to the matcher
        // (checked above), and without the worker token the script
        // makes no decision at all.
        assert!(run(r#"{"agent_id":"a1","tool_name":"mcp__quark__done"}"#, false).is_empty());
    }

    #[test]
    fn hook_commands_send_the_token_only_on_curls_stdin() {
        if shells().is_empty() || real_curl() == Path::new("curl") {
            return; // no shell or curl on this host
        }
        let dir = tempfile::tempdir().unwrap();
        let mut commands: Vec<(String, bool)> = Vec::new(); // (command, agy?)
        let reg = ManifestRegistry::builtin();
        let claude = reg.get("claude-code").unwrap();
        for group in &claude.launch.optional {
            if let Some(i) = group.iter().position(|a| a == "--settings") {
                let raw = &group[i + 1];
                let raw = raw.split("{if:").next().unwrap();
                let v: Value = serde_json::from_str(raw).unwrap();
                for event in &["UserPromptSubmit", "Stop"] {
                    for h in v["hooks"][event].as_array().unwrap() {
                        commands.push((h["hooks"][0]["command"].as_str().unwrap().into(), false));
                    }
                }
            }
        }
        assert_eq!(commands.len(), 2);
        let codex = reg.get("codex").unwrap();
        for group in &codex.launch.optional {
            if let Some(i) = group.iter().position(|a| a == "-c") {
                if group[i + 1].starts_with("notify=") {
                    let raw = group[i + 1].split("{if:").next().unwrap().to_string();
                    let v: toml::Value = toml::from_str(&raw).unwrap();
                    let notify = v["notify"].as_array().unwrap();
                    commands.push((notify[2].as_str().unwrap().into(), false));
                }
            }
        }
        assert_eq!(commands.len(), 3);
        commands.push((hook_command("Stop"), false));
        commands.push((agy_hook_command("Stop"), true));
        for (command, agy) in &commands {
            for shell in shells() {
                let (port, seen) = header_server(1);
                run_hook(shell, command, dir.path(), port, Some(TEST_TOKEN));
                let seen = seen.lock().unwrap();
                let auths: Vec<String> = seen[0]
                    .lines()
                    .filter(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .map(str::to_string)
                    .collect();
                assert_eq!(
                    auths,
                    vec![format!("Authorization: Bearer {TEST_TOKEN}")],
                    "{shell} {command} seen: {}",
                    seen[0]
                );
                assert!(seen[0].contains("/hooks/t1/g1/"), "{}", seen[0]);
                drop(seen);
                // No token (launched before the update): no header, still 0.
                let (port, seen) = header_server(1);
                run_hook(shell, command, dir.path(), port, None);
                let seen = seen.lock().unwrap();
                assert!(
                    !seen[0]
                        .lines()
                        .any(|l| l.to_ascii_lowercase().starts_with("authorization:")),
                    "{shell} {command}: {seen:?}"
                );
                assert!(seen[0].contains("/hooks/t1/g1/"));
            }
            if *agy {
                let (port, _seen) = header_server(1);
                let mut c = std::process::Command::new("sh");
                c.arg("-c")
                    .arg(command)
                    .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                    .env("CURL_LOG", dir.path().join("agy.log"))
                    .env(
                        "QUARK_HOOK_URL",
                        format!("http://127.0.0.1:{port}/hooks/t1/g1"),
                    )
                    .env("QUARK_WORKER_TOKEN", TEST_TOKEN)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped());
                let out = c.output().unwrap();
                assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
            }
        }
    }
}
