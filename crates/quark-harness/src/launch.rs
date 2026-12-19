//! Building a harness's launch command from its manifest.

use quark_core::harness::HarnessManifest;

/// Values for the launch placeholders. An unset value drops every argument
/// and optional flag that names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchVars {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    pub prompt_file: Option<String>,
    pub cwd: Option<String>,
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
        if let Some(cond) = name.strip_prefix("if:") {
            return self.value(cond).map(|_| "".into());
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
            if name_len == 0 || !after[name_len..].starts_with('}') {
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

/// The argv for `m`: `launch.argv` with placeholders filled, and each
/// `launch.optional` group whose placeholders all have values inserted
/// before the first prompt argument, or at the end.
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
    out.extend(m.launch.resume.iter().cloned());
    Some(out)
}

fn fill_argv(m: &HarnessManifest, template: &[String], vars: &LaunchVars) -> Vec<String> {
    let split = template
        .iter()
        .position(|a| holds_prompt(a))
        .unwrap_or(template.len());
    let (head, tail) = template.split_at(split);
    let optional = m.launch.optional.iter().filter_map(|group| {
        group
            .iter()
            .map(|a| vars.fill(a))
            .collect::<Option<Vec<_>>>()
    });
    head.iter()
        .filter_map(|a| vars.fill(a))
        .chain(optional.flatten())
        .chain(tail.iter().filter_map(|a| vars.fill(a)))
        .collect()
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
