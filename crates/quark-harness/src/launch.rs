//! Building a harness's launch command from its manifest.

use std::path::{Path, PathBuf};

use quark_core::harness::HarnessManifest;
use serde_json::json;

/// Quark's worker extension for Pi: the worker tools, and a signal at the
/// start and end of each turn. It reads its URLs from the environment.
const PI_WORKER: &str = include_str!("pi_worker.ts");
const PI_WORKER_FILE: &str = "quark-worker.ts";

/// The files `argv` names under `dir` (the launch's `{worker_dir}`), to
/// write before the agent starts: they carry Quark's worker tools (the MCP
/// server at `mcp`) to a harness that takes no MCP server on its command
/// line. Pi gets an extension; the Antigravity CLI, which expands no
/// variables in its config, a folder to add whose `.agents/` names the
/// server.
pub fn worker_files(argv: &[String], dir: &Path, mcp: &str) -> Vec<(PathBuf, String)> {
    let extension = dir.join(PI_WORKER_FILE);
    let mut files = Vec::new();
    if argv.iter().any(|a| Path::new(a) == extension) {
        files.push((extension, PI_WORKER.to_string()));
    }
    if argv.iter().any(|a| Path::new(a) == dir) {
        // Each tool eager: agy then declares it to the model as a tool of
        // its own instead of only listing its name.
        let tools: serde_json::Map<_, _> = crate::prepare::WORKER_TOOLS
            .iter()
            .map(|t| (t.to_string(), json!({ "eager": true })))
            .collect();
        let config = json!({"mcpServers": {"quark": {"url": mcp, "headers": {"Authorization": "Bearer ${env:QUARK_WORKER_TOKEN}"}, "tools": tools}}});
        files.push((
            dir.join(".agents").join("mcp_config.json"),
            format!("{config:#}\n"),
        ));
    }
    files
}

/// Take `--agent quark-worker` off a Kiro command line, for a machine whose
/// Kiro has no such agent.
pub fn drop_kiro_agent(argv: &mut Vec<String>) {
    if let Some(i) = argv
        .windows(2)
        .position(|w| w[0] == "--agent" && w[1] == crate::prepare::KIRO_AGENT)
    {
        argv.drain(i..i + 2);
    }
}

/// Values for the launch placeholders. An unset value drops every argument
/// and optional flag that names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchVars {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    pub prompt_file: Option<String>,
    pub cwd: Option<String>,
    /// The folder [`worker_files`] go in for this launch, set for a worker
    /// that gets Quark's tools.
    pub worker_dir: Option<String>,
    /// The id the agent's new conversation gets (`launch.session_id`).
    pub agent_session: Option<String>,
    /// The launch environment, for `{env:NAME}`.
    pub env: std::collections::BTreeMap<String, String>,
}

impl LaunchVars {
    fn get(&self, name: &str) -> Option<&str> {
        match name {
            "model" => self.model.as_deref(),
            "effort" => self.effort.as_deref(),
            "prompt" => self.prompt.as_deref(),
            "prompt_file" => self.prompt_file.as_deref(),
            "cwd" => self.cwd.as_deref(),
            "worker_dir" => self.worker_dir.as_deref(),
            "agent_session" => self.agent_session.as_deref(),
            _ => self
                .env
                .get(name.strip_prefix("env:")?)
                .map(String::as_str)
                .filter(|v| !v.is_empty()),
        }
    }

    /// The value of placeholder `name`; `cwd_toml` is the working
    /// directory as a TOML string, for a config override on the command line
    /// (Codex's `-c projects={ {cwd_toml} = … }`).
    fn value(&self, name: &str) -> Option<std::borrow::Cow<'_, str>> {
        // `{if:NAME}`: nothing, when placeholder NAME has a value. It keeps an
        // optional group to launches where NAME is set without putting its
        // value on the command line (a key account's secret reference).
        // `{ifnot:NAME}` is the other way round: nothing when NAME has no
        // value, so a group only survives a launch that does not set it
        // (OpenCode's plain `--model`, when no effort asks for a variant).
        if let Some(cond) = name.strip_prefix("if:") {
            return self.value(cond).map(|_| "".into());
        }
        if let Some(cond) = name.strip_prefix("ifnot:") {
            return if self.value(cond).is_some() {
                None
            } else {
                Some("".into())
            };
        }
        if name == "cwd_toml" {
            // A JSON string is a valid TOML basic string.
            let cwd = self.cwd.as_deref()?;
            return Some(serde_json::Value::from(cwd).to_string().into());
        }
        self.get(name).map(Into::into)
    }

    /// `arg` with every `{name}` replaced, or `None` when a placeholder has
    /// no value. Unknown placeholders count as unset. A brace that does not
    /// open a placeholder name (letters, digits, `_`, `:`) is kept as it
    /// is, so an argument can hold a TOML inline table.
    fn fill(&self, arg: &str) -> Option<String> {
        let mut out = String::with_capacity(arg.len());
        let mut rest = arg;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let name_len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
                .unwrap_or(after.len());
            if name_len == 0 || rest[..start].ends_with('$') || !after[name_len..].starts_with('}')
            {
                // `${VAR}` is left for the harness to expand from the
                // environment, so a secret never reaches the command line.
                out.push('{');
                rest = after;
                continue;
            }
            out.push_str(&self.value(&after[..name_len])?);
            rest = &after[name_len + 1..];
        }
        out.push_str(rest);
        Some(out)
    }
}

fn holds_prompt(arg: &str) -> bool {
    arg.contains("{prompt}") || arg.contains("{prompt_file}")
}

/// Whether the argument at `at` may be the value of the flag before it
/// (`--prompt {prompt}`). A switch there (`-y {prompt}`) looks the same.
fn follows_flag(template: &[String], at: usize) -> bool {
    at > 1 && template[at - 1].starts_with('-') && !template[at].starts_with('-')
}

/// Where optional groups go in `template`: before the first prompt argument
/// and the flag it may be the value of, or at the end.
fn optional_at(template: &[String]) -> usize {
    match template.iter().position(|a| holds_prompt(a)) {
        Some(at) if follows_flag(template, at) => at - 1,
        Some(at) => at,
        None => template.len(),
    }
}

/// The argv for `m`: `launch.argv` with placeholders filled, and each
/// `launch.optional` group whose placeholders all have values inserted
/// before the first prompt argument (and the flag it is the value of), or
/// at the end.
pub fn argv(m: &HarnessManifest, vars: &LaunchVars) -> Vec<String> {
    fill_argv(m, &m.launch.argv, vars)
}

/// The argv that continues the agent's latest conversation in its working
/// directory, or `None` when `m` cannot. `launch.resume_argv` is filled
/// like [`argv`] in its place, for a harness whose resume is a subcommand
/// that comes before the prompt (`codex resume --last <prompt>`); else
/// `launch.resume` is appended to [`argv`].
pub fn resume_argv(m: &HarnessManifest, vars: &LaunchVars) -> Option<Vec<String>> {
    if !m.launch.resume_argv.is_empty() {
        return Some(fill_argv(m, &m.launch.resume_argv, vars));
    }
    if m.launch.resume.is_empty() {
        return None;
    }
    let mut out = argv(m, vars);
    // The resume flags must come before a `--` put in front of a
    // dash-leading brief: after `--` they would be message text, not
    // options, and the conversation would not be resumed. (No built-in
    // manifest combines `dash_prompt = "separator"` with `resume`, but
    // a person's own may.)
    if let Some(at) = out.iter().position(|a| a == "--") {
        out.splice(at..at, m.launch.resume.iter().cloned());
    } else {
        out.extend(m.launch.resume.iter().cloned());
    }
    Some(out)
}

fn fill_argv(m: &HarnessManifest, template: &[String], vars: &LaunchVars) -> Vec<String> {
    let (head, tail) = template.split_at(optional_at(template));
    let optional = m.launch.optional.iter().filter_map(|group| {
        group
            .iter()
            .map(|a| vars.fill(a))
            .collect::<Option<Vec<_>>>()
    });
    let mut out: Vec<String> = head
        .iter()
        .filter_map(|a| vars.fill(a))
        .chain(optional.flatten())
        .chain(tail.iter().filter_map(|a| vars.fill(a)))
        .collect();
    // A brief that is a bare positional argument (`{prompt}` on its own) and
    // starts with a dash (`- fix this`, `--help`, `--` itself) would be read
    // as an option by the agent's parser. The manifest says how to keep it
    // one argument (`launch.dash_prompt`, defaulting to the neutral first
    // line `Task:` when a person's older manifest omits it): `"separator"`
    // puts `--` in front,
    // only for an agent whose parser was confirmed to honour `--` as
    // end-of-options; any other value is a neutral first line put above the
    // brief, for agents where `--` was not confirmed (or was shown not to
    // work). A brief embedded in a flag (`--prompt={prompt}`) is already one
    // argument, so it is untouched. A plain brief gets neither form, so its
    // command line is exactly what the manifest says. This covers first
    // launches, resumes and relaunches, which all go through here.
    //
    // The neutral first line applies even when a flag precedes the prompt:
    // the preceding flag may be a boolean switch (`grok --always-approve
    // {prompt}`), not one taking the brief as its value, and a prefixed
    // brief is a harmless value for either. Only the `--` separator needs
    // the preceding argument not to be a long flag, since a separator
    // between a value-taking flag and its value would break the flag.
    if let Some(prompt) = vars.prompt.as_deref().filter(|p| p.starts_with('-')) {
        if let Some(at) = template.iter().position(|a| a == "{prompt}") {
            let separator_blocked = m.launch.dash_prompt.as_deref() == Some("separator")
                && at > 0
                && template[at - 1].starts_with("--");
            if !separator_blocked {
                // The last match: the brief itself may be `--`.
                if let Some(i) = out.iter().rposition(|a| a == prompt) {
                    match m.launch.dash_prompt.as_deref() {
                        Some("separator") => {
                            if i == 0 || out[i - 1] != "--" {
                                out.insert(i, "--".into());
                            }
                        }
                        Some(prefix) => {
                            out[i] = format!("{prefix}\n{prompt}");
                        }
                        // No choice in the manifest (a person's older
                        // one, before the field existed): the neutral
                        // first line, safe for any parser. Built-in
                        // manifests all set the field; a test enforces it.
                        None => {
                            out[i] = format!("Task:\n{prompt}");
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;

    fn vars(model: Option<&str>, effort: Option<&str>) -> LaunchVars {
        LaunchVars {
            model: model.map(Into::into),
            effort: effort.map(Into::into),
            prompt: Some("do it".into()),
            prompt_file: None,
            cwd: Some("/w/t1".into()),
            worker_dir: None,
            agent_session: None,
            env: Default::default(),
        }
    }

    #[test]
    fn env_placeholders_fill_from_the_launch_environment() {
        let reg = ManifestRegistry::builtin();
        let bob = reg.get("bob").unwrap();
        let mut v = vars(None, None);
        assert!(!argv(bob, &v).contains(&"--team-id".to_string()));
        v.env.insert("BOB_TEAM_ID".into(), "team-7".into());
        let a = argv(bob, &v);
        let at = a.iter().position(|x| x == "--team-id").unwrap();
        assert_eq!(a[at + 1], "team-7");
    }

    #[test]
    fn ifnot_drops_an_argument_when_the_placeholder_is_set() {
        let mut v = vars(Some("a/b"), None);
        assert_eq!(v.fill("{model}{ifnot:effort}").as_deref(), Some("a/b"));
        v.effort = Some("high".into());
        assert_eq!(v.fill("{model}{ifnot:effort}"), None);
    }

    #[test]
    fn a_condition_keeps_a_group_without_its_value() {
        let mut v = vars(None, None);
        assert_eq!(v.fill("-c x=1{if:env:SECRET}"), None);
        v.env
            .insert("SECRET".into(), "keychain:quark/accounts/a/key".into());
        assert_eq!(v.fill("-c x=1{if:env:SECRET}").as_deref(), Some("-c x=1"));
        assert_eq!(
            v.fill("p={ a = 1 }{if:env:SECRET}").as_deref(),
            Some("p={ a = 1 }")
        );
    }

    #[test]
    fn a_codex_key_account_names_a_provider_that_reads_its_key() {
        let reg = ManifestRegistry::builtin();
        let mut v = vars(None, None);
        v.env.insert(
            "QUARK_SECRET_OPENAI_API_KEY".into(),
            "keychain:quark/accounts/acc_1/key".into(),
        );
        let got = argv(reg.get("codex").unwrap(), &v);
        assert!(
            got.contains(&"model_provider=\"quark-openai-key\"".to_string()),
            "{got:?}"
        );
        let provider = got
            .iter()
            .find(|a| a.starts_with("model_providers.quark-openai-key="))
            .expect("the provider");
        assert!(
            provider.contains("env_key = \"OPENAI_API_KEY\""),
            "{provider}"
        );
        // The key's reference never reaches the command line.
        assert!(!got.iter().any(|a| a.contains("keychain:")), "{got:?}");
        // A login account names none.
        let plain = argv(reg.get("codex").unwrap(), &vars(None, None));
        assert!(
            !plain.iter().any(|a| a.contains("quark-openai-key")),
            "{plain:?}"
        );
    }

    #[test]
    fn optional_flags_sit_before_the_prompt() {
        let reg = ManifestRegistry::builtin();
        assert_eq!(
            argv(
                reg.get("codex").unwrap(),
                &vars(Some("gpt-5.6"), Some("high"))
            ),
            [
                "codex",
                "--dangerously-bypass-approvals-and-sandbox",
                // The worktree is trusted for the run (a TOML table, braces kept).
                "-c",
                r#"projects={ "/w/t1" = { trust_level = "trusted" } }"#,
                "--model",
                "gpt-5.6",
                "-c",
                "model_reasoning_effort=\"high\"",
                "do it"
            ]
        );
        assert_eq!(
            argv(reg.get("cursor-agent").unwrap(), &vars(None, None)),
            [
                "cursor-agent",
                "--trust",
                "--yolo",
                "--workspace",
                "/w/t1",
                "do it"
            ]
        );
    }

    /// OpenCode 2.6.7: only `mini` takes `--model`, and it reads the argument
    /// after `--prompt` as flags when it starts with a dash.
    #[test]
    fn opencode_takes_the_model_and_the_brief_in_one_argument() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("opencode").unwrap();
        let mut v = vars(Some("genesis/glimmer"), None);
        let brief = "- Fix the parser.\n\n--then \"this\" {too}";
        v.prompt = Some(brief.into());
        v.agent_session = Some("ses_1".into());
        let prompt = format!("--prompt={brief}");
        assert_eq!(
            argv(m, &v),
            [
                "opencode",
                "mini",
                "--standalone",
                "--model",
                "genesis/glimmer",
                "--session",
                "ses_1",
                prompt.as_str()
            ]
        );
        // With no model, OpenCode uses the one the user configured.
        v.model = None;
        v.agent_session = None;
        assert_eq!(
            argv(m, &v),
            ["opencode", "mini", "--standalone", prompt.as_str()]
        );
    }

    /// A brief starting with a dash reaches every agent that takes one as
    /// an argument as one argument, in the right place, in the form its
    /// manifest chose: after `--` for a confirmed separator, under a
    /// neutral first line for the others, or inside its
    /// `--flag={prompt}`. A brief not starting with a dash gets neither.
    #[test]
    fn a_dash_leading_brief_is_one_argument_for_every_manifest() {
        let prompts = [
            "- fix this",
            "--help",
            "--",
            "- fix this\n--then do that",
            "--help\nsecond line",
        ];
        let mut checked = 0;
        for m in crate::builtin() {
            for template in [&m.launch.argv, &m.launch.resume_argv] {
                let Some(at) = template.iter().position(|a| holds_prompt(a)) else {
                    continue;
                };
                checked += 1;
                for brief in prompts {
                    let mut v = vars(Some("p/model"), Some("high"));
                    v.prompt = Some(brief.into());
                    v.prompt_file = Some("PROMPT_FILE".into());
                    v.worker_dir = Some("/w/tools".into());
                    v.agent_session = Some("ses_1".into());
                    for a in m.launch.optional.iter().flatten() {
                        for rest in a.split("env:").skip(1) {
                            v.env
                                .insert(rest.split('}').next().unwrap().into(), "set".into());
                        }
                    }
                    let got = fill_argv(m, template, &v);
                    if template[at] == "{prompt}" {
                        // A bare prompt must have a confirmed choice in
                        // the manifest, never a guess in code.
                        let form = m.launch.dash_prompt.as_deref().unwrap_or_else(|| {
                            panic!("{}: bare {{prompt}} without dash_prompt", m.id)
                        });
                        if form == "separator" {
                            // The separator sits immediately before the
                            // brief, which is one argument, unchanged.
                            let i = got
                                .iter()
                                .rposition(|a| a == brief)
                                .unwrap_or_else(|| panic!("{}: {brief:?} not in {got:?}", m.id));
                            assert_eq!(got[i - 1], "--", "{}: {brief:?} in {got:?}", m.id);
                            // For the brief `--` itself the separator and
                            // the brief are two identical arguments.
                            let expected = if brief == "--" { 2 } else { 1 };
                            assert_eq!(got.iter().filter(|a| *a == brief).count(), expected);
                        } else {
                            // One argument, under the neutral first line,
                            // and no `--` was invented for this agent.
                            let expected = format!("{form}\n{brief}");
                            assert_eq!(
                                got.iter().filter(|a| **a == expected).count(),
                                1,
                                "{}: {brief:?} in {got:?}",
                                m.id
                            );
                            assert!(!got.iter().any(|a| a == "--"), "{}: {got:?}", m.id);
                        }
                    } else {
                        // Embedded in a flag (`--prompt={prompt}`) or the
                        // value of a flag: still exactly one argument
                        // carrying the brief verbatim.
                        let filled = v.fill(&template[at]).unwrap();
                        assert!(filled.contains(brief), "{}: {filled:?}", m.id);
                        assert_eq!(
                            got.iter().filter(|a| **a == filled).count(),
                            1,
                            "{}: {brief:?} in {got:?}",
                            m.id
                        );
                    }
                }
                // A plain brief is unchanged: no `--` is added.
                let mut v = vars(Some("p/model"), Some("high"));
                v.prompt = Some("do it".into());
                v.prompt_file = Some("PROMPT_FILE".into());
                v.worker_dir = Some("/w/tools".into());
                v.agent_session = Some("ses_1".into());
                for a in m.launch.optional.iter().flatten() {
                    for rest in a.split("env:").skip(1) {
                        v.env
                            .insert(rest.split('}').next().unwrap().into(), "set".into());
                    }
                }
                let got = fill_argv(m, template, &v);
                assert!(
                    !got.iter().any(|a| a == "--"),
                    "{}: plain brief got a separator: {got:?}",
                    m.id
                );
            }
        }
        assert!(checked >= 10, "only {checked} commands take the prompt");
    }

    /// Grok's prompt follows the boolean `--always-approve`: the prefix
    /// must still apply, through the public `argv()` path.
    #[test]
    fn grok_prefixes_a_dash_leading_brief_after_a_boolean_flag() {
        let reg = ManifestRegistry::builtin();
        let mut v = vars(None, None);
        v.prompt = Some("--help".into());
        assert_eq!(
            argv(reg.get("grok").unwrap(), &v).last().unwrap(),
            "Task:\n--help"
        );
    }

    /// A manifest without `dash_prompt` (a person's older one) still
    /// gets the neutral first line, and a separator manifest's resume
    /// flags go before the `--`, not after it where they would be
    /// message text.
    #[test]
    fn the_default_prefix_and_resume_before_the_separator() {
        let reg = ManifestRegistry::builtin();
        let mut m = (**reg.get("omp").unwrap()).clone();
        let mut v = vars(None, None);
        v.prompt = Some("- fix this".into());
        m.launch.dash_prompt = None;
        assert_eq!(argv(&m, &v).last().unwrap(), "Task:\n- fix this");
        m.launch.dash_prompt = Some("separator".into());
        m.launch.resume = vec!["--continue".into()];
        let got = resume_argv(&m, &v).unwrap();
        assert_eq!(
            got.windows(3)
                .find(|w| w[0] == "--continue")
                .map(|w| w.to_vec()),
            Some(vec!["--continue".into(), "--".into(), "- fix this".into()]),
            "{got:?}"
        );
        // A plain brief: the resume flag still goes last, as before.
        v.prompt = Some("do it".into());
        assert_eq!(
            resume_argv(&m, &v).unwrap().windows(2).last().unwrap(),
            ["do it", "--continue"]
        );
    }

    /// An effort is the model's variant, named after `#` in `--model`
    /// (OpenCode 2.6.7). With no effort the model goes out plain, and an
    /// effort without a model names nothing, so OpenCode keeps its own.
    #[test]
    fn opencode_names_an_effort_as_a_model_variant() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("opencode").unwrap();
        let mut v = vars(Some("genesis/glimmer"), Some("xhigh"));
        v.agent_session = Some("ses_1".into());
        assert_eq!(
            argv(m, &v),
            [
                "opencode",
                "mini",
                "--standalone",
                "--model",
                "genesis/glimmer#xhigh",
                "--session",
                "ses_1",
                "--prompt=do it"
            ]
        );
        v.effort = None;
        assert_eq!(
            argv(m, &v),
            [
                "opencode",
                "mini",
                "--standalone",
                "--model",
                "genesis/glimmer",
                "--session",
                "ses_1",
                "--prompt=do it"
            ]
        );
        v.model = None;
        v.effort = Some("xhigh".into());
        assert_eq!(
            argv(m, &v),
            [
                "opencode",
                "mini",
                "--standalone",
                "--session",
                "ses_1",
                "--prompt=do it"
            ]
        );
    }

    /// A resumed OpenCode worker is the same command with the id it already
    /// has and the model it was given; never `--continue`, which could pick
    /// up the user's own last session.
    #[test]
    fn opencode_resumes_by_its_exact_session_id() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("opencode").unwrap();
        assert!(m.launch.can_resume());
        let mut v = vars(Some("genesis/glimmer"), None);
        v.agent_session = Some("ses_42".into());
        assert_eq!(
            resume_argv(m, &v).unwrap(),
            [
                "opencode",
                "mini",
                "--standalone",
                "--model",
                "genesis/glimmer",
                "--session",
                "ses_42",
                "--prompt=do it"
            ]
        );
        // Without the id there is nothing exact to resume.
        v.agent_session = None;
        assert!(!resume_argv(m, &v)
            .unwrap()
            .iter()
            .any(|a| a == "--session" || a == "--continue"));
    }

    #[test]
    fn an_optional_group_never_splits_a_flag_from_the_prompt() {
        let reg = ManifestRegistry::builtin();
        let mut m = (**reg.get("opencode").unwrap()).clone();
        m.launch.argv = ["x", "--yes", "--prompt", "{prompt}"]
            .map(Into::into)
            .into();
        m.launch.optional = vec![vec!["--model".into(), "{model}".into()]];
        assert_eq!(
            argv(&m, &vars(Some("a/b"), None)),
            ["x", "--yes", "--model", "a/b", "--prompt", "do it"]
        );
        assert_eq!(
            argv(&m, &vars(None, None)),
            ["x", "--yes", "--prompt", "do it"]
        );
    }

    /// Fills every optional group of every built-in manifest and checks that
    /// a flag right before the prompt still is. It cannot tell a switch from
    /// a flag that takes the prompt, so it holds for both.
    #[test]
    fn no_builtin_manifest_splits_a_flag_from_the_prompt() {
        let mut checked = 0;
        for m in crate::builtin() {
            let mut v = vars(Some("p/model"), Some("high"));
            v.prompt = Some("PROMPT".into());
            v.prompt_file = Some("PROMPT_FILE".into());
            v.worker_dir = Some("/w/tools".into());
            v.agent_session = Some("ses_1".into());
            // Every `{env:NAME}` the groups name has a value.
            for a in m.launch.optional.iter().flatten() {
                for rest in a.split("env:").skip(1) {
                    let name = rest.split('}').next().unwrap();
                    v.env.insert(name.into(), "set".into());
                }
            }
            // A group guarded by `{ifnot:...}` fills only when that
            // placeholder is unset, so a group must fill with the effort
            // set or without it, not necessarily both.
            let mut v_plain = v.clone();
            v_plain.effort = None;
            let optional: Vec<Vec<String>> = (m.launch.optional.iter())
                .filter_map(|g| {
                    g.iter()
                        .map(|a| v.fill(a))
                        .collect::<Option<_>>()
                        .or_else(|| g.iter().map(|a| v_plain.fill(a)).collect())
                })
                .collect();
            assert_eq!(
                optional.len(),
                m.launch.optional.len(),
                "{}: a group fills in neither effort state",
                m.id
            );
            for template in [&m.launch.argv, &m.launch.resume_argv] {
                let Some(at) = template.iter().position(|a| holds_prompt(a)) else {
                    continue;
                };
                checked += 1;
                let got = fill_argv(m, template, &v);
                for raw in &m.launch.optional {
                    if let Some(g) = raw
                        .iter()
                        .map(|a| v.fill(a))
                        .collect::<Option<Vec<String>>>()
                    {
                        assert!(got.windows(g.len()).any(|w| w == g), "{}: {got:?}", m.id);
                    }
                }
                let prompt = v.fill(&template[at]).unwrap();
                let i = got.iter().position(|a| *a == prompt).unwrap();
                if follows_flag(template, at) {
                    assert_eq!(got[i - 1], template[at - 1], "{}: {got:?}", m.id);
                }
            }
        }
        assert!(checked >= 10, "only {checked} commands take the prompt");
    }

    #[test]
    fn pasted_prompts_append_flags_and_drop_unset_values() {
        let reg = ManifestRegistry::builtin();
        assert_eq!(
            argv(reg.get("kiro").unwrap(), &vars(None, Some("max"))),
            [
                "kiro-cli",
                "chat",
                "--v3",
                "--trust-all-tools",
                "--effort",
                "max"
            ]
        );
        let mut v = vars(None, None);
        v.prompt = None;
        assert_eq!(argv(reg.get("pi").unwrap(), &v), ["pi"]);
    }

    #[test]
    fn fills_placeholders_inside_arguments() {
        let v = vars(Some("m"), None);
        assert_eq!(v.fill("a={model}!").as_deref(), Some("a=m!"));
        assert_eq!(v.fill("{effort}"), None);
        assert_eq!(v.fill("{unknown}"), None);
        assert_eq!(v.fill("plain {").as_deref(), Some("plain {"));
    }
}
