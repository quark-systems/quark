//! Checking a model against a harness's own catalog (`models.list`), for
//! harnesses such as Kiro that silently start their default model on an id
//! they do not know.

use std::time::Duration;

use quark_core::harness::HarnessManifest;
use serde_json::Value;

/// How long the catalog command may take.
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// What the catalog says about one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    /// Listed, or the harness has no catalog command.
    Listed,
    /// The catalog was read and does not list it; the ids it does list.
    Unlisted(Vec<String>),
    /// The catalog could not be read, so nothing is known.
    Unreadable(String),
}

/// Look `model` up in `m`'s catalog, reading it as the environment
/// `env` selects (the worker's own home, when its assignment sets
/// one): a catalog run in another home lists another account's
/// models and would refuse a model the worker would find.
pub async fn check(
    m: &HarnessManifest,
    model: &str,
    timeout: Duration,
    env: &[(String, String)],
) -> Listing {
    match list(m, timeout, env).await {
        None => Listing::Listed,
        Some(Err(why)) => Listing::Unreadable(why),
        Some(Ok(ids)) if ids.iter().any(|i| i == model) => Listing::Listed,
        Some(Ok(ids)) => Listing::Unlisted(ids),
    }
}

/// The model ids `m`'s catalog command prints: `None` when the harness has
/// no catalog command, `Err` with the reason when it could not be read.
pub async fn list(
    m: &HarnessManifest,
    timeout: Duration,
    env: &[(String, String)],
) -> Option<Result<Vec<String>, String>> {
    if m.models.list.is_empty() {
        return None;
    }
    Some(
        run(&m.models.list, env, timeout)
            .await
            .and_then(|out| ids(&out).ok_or_else(|| unreadable(&m.models.list))),
    )
}

/// What a model picker offers from `m`'s own catalog, read as an account
/// whose environment is `env`: the ids and the default the catalog names.
/// `None` when the harness has neither a `catalog` nor a `list` command.
pub async fn offered(
    m: &HarnessManifest,
    env: &[(String, String)],
    timeout: Duration,
) -> Option<Result<Offered, String>> {
    let (cmd, format) = if m.models.catalog.is_empty() {
        (&m.models.list, None)
    } else {
        (&m.models.catalog, m.models.catalog_format.as_deref())
    };
    if cmd.is_empty() {
        return None;
    }
    Some(
        run(cmd, env, timeout)
            .await
            .and_then(|out| parse(&out, format).ok_or_else(|| unreadable(cmd))),
    )
}

/// Models a catalog offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Offered {
    pub ids: Vec<String>,
    pub default: Option<String>,
}

/// `out` read as `format` (`json` when unnamed).
pub fn parse(out: &str, format: Option<&str>) -> Option<Offered> {
    let ids = match format.unwrap_or("json") {
        "lines" => lines(out),
        "table" => table(out),
        _ => {
            let ids = ids(out)?;
            let default = serde_json::from_str::<Value>(out.trim())
                .ok()
                .and_then(|v| {
                    v.get("default_model")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            return Some(Offered { ids, default });
        }
    };
    (!ids.is_empty()).then_some(Offered { ids, default: None })
}

/// A model id as catalogs print them: lower case, digits and `._:/-@`.
fn is_id(word: &str) -> bool {
    let mut chars = word.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._:/-@".contains(c))
}

/// The first word of each line, where it is a model id (`opencode models`,
/// `agy models`). Headings and notes, which start with a capital or end in
/// a colon, are skipped.
fn lines(out: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for line in out.lines() {
        let Some(word) = line.split_whitespace().next() else {
            continue;
        };
        if is_id(word) && !word.ends_with(':') && !seen.iter().any(|s| s == word) {
            seen.push(word.to_string());
        }
    }
    seen
}

/// A table with a header line whose first two columns are the provider and
/// the model (`pi --list-models`), as `provider/model`.
fn table(out: &str) -> Vec<String> {
    let mut rows = out.lines().filter(|l| !l.trim().is_empty());
    let Some(head) = rows.next() else {
        return Vec::new();
    };
    if !head.to_ascii_lowercase().contains("model") {
        return Vec::new();
    }
    let mut seen = Vec::new();
    for row in rows {
        let mut words = row.split_whitespace();
        let (Some(provider), Some(model)) = (words.next(), words.next()) else {
            continue;
        };
        let id = format!("{provider}/{model}");
        if is_id(provider) && !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

fn unreadable(cmd: &[String]) -> String {
    format!("`{}` printed no models Quark can read", cmd.join(" "))
}

/// Run `cmd` with `env` added and give its stdout.
async fn run(
    cmd: &[String],
    env: &[(String, String)],
    timeout: Duration,
) -> Result<String, String> {
    let (exe, args) = cmd.split_first().ok_or("no command")?;
    let out = tokio::time::timeout(
        timeout,
        tokio::process::Command::new(exe)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(quark_core::probe_dir())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    match out {
        Err(_) => Err(format!(
            "`{}` did not answer within {}s",
            cmd.join(" "),
            timeout.as_secs()
        )),
        Ok(Err(e)) => Err(format!("{exe}: {e}")),
        Ok(Ok(o)) if !o.status.success() && o.stdout.is_empty() => {
            let err = String::from_utf8_lossy(&o.stderr);
            let first = err
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("no output");
            Err(format!(
                "`{}` failed ({}): {}",
                cmd.join(" "),
                o.status,
                first.chars().take(200).collect::<String>()
            ))
        }
        Ok(Ok(o)) => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
    }
}

/// The model ids in a catalog: `models` (or the top level) as a list of
/// objects with `model_id`, `selector`, `slug` or `id` (one marked
/// `visibility: "hide"` left out), or of strings. `None` when there are
/// none, which proves nothing.
pub fn ids(json: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(json.trim()).ok()?;
    let list = v.get("models").unwrap_or(&v).as_array()?;
    let ids: Vec<String> = list
        .iter()
        .filter(|m| m.get("visibility").and_then(Value::as_str) != Some("hide"))
        .filter_map(|m| {
            m.as_str()
                .or_else(|| m.get("model_id").and_then(Value::as_str))
                .or_else(|| m.get("selector").and_then(Value::as_str))
                .or_else(|| m.get("slug").and_then(Value::as_str))
                .or_else(|| m.get("id").and_then(Value::as_str))
                .map(str::to_string)
        })
        .collect();
    (!ids.is_empty()).then_some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManifestRegistry;

    #[test]
    fn reads_catalog_shapes() {
        assert_eq!(
            ids(r#"{"models":[{"model_id":"claude-sonnet-4.6","name":"x"},{"model_id":"auto"}]}"#),
            Some(vec!["claude-sonnet-4.6".into(), "auto".into()])
        );
        assert_eq!(
            ids(r#"["a", {"id": "b"}]"#),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(ids(r#"{"models":[]}"#), None);
        // Codex hides some; omp names provider/model as its selector.
        assert_eq!(
            ids(
                r#"{"models":[{"slug":"gpt-6.2-sol","visibility":"list"},{"slug":"gpt-reserve","visibility":"hide"}]}"#
            ),
            Some(vec!["gpt-6.2-sol".into()])
        );
        assert_eq!(
            ids(r#"{"models":[{"provider":"ollama","id":"qwen3","selector":"ollama/qwen3"}]}"#),
            Some(vec!["ollama/qwen3".into()])
        );
        assert_eq!(ids("not json"), None);
    }

    #[test]
    fn reads_offered_formats() {
        let kiro = parse(r#"{"models":[{"model_id":"auto"},{"model_id":"claude-sonnet-5.5"}],"default_model":"claude-sonnet-5.5"}"#, None).unwrap();
        assert_eq!(kiro.ids, ["auto", "claude-sonnet-5.5"]);
        assert_eq!(kiro.default.as_deref(), Some("claude-sonnet-5.5"));
        // agy: id<TAB>name; opencode: provider/model per line.
        let agy = parse(
            "gemini-4-neon-low\tGemini 4 Neon (low)\nclaude-opus-5-5-high\tClaude Opus 5.5\n",
            Some("lines"),
        )
        .unwrap();
        assert_eq!(agy.ids, ["gemini-4-neon-low", "claude-opus-5-5-high"]);
        let cursor = parse(
            "Available models\n\nauto - Auto\ngpt-6-sol - GPT 6 Sol\nTip: use --model\n",
            Some("lines"),
        )
        .unwrap();
        assert_eq!(cursor.ids, ["auto", "gpt-6-sol"]);
        let pi = parse("provider    model               context  max-out  thinking  images\nopenai      gpt-5.6-luna        400K     128K     yes       yes\nanthropic   claude-opus-5-5     1M       64K      yes       yes\n", Some("table")).unwrap();
        assert_eq!(pi.ids, ["openai/gpt-5.6-luna", "anthropic/claude-opus-5-5"]);
        assert_eq!(parse("", Some("lines")), None);
    }

    #[tokio::test]
    async fn offers_what_the_account_sees() {
        let reg = ManifestRegistry::builtin();
        let mut m = (**reg.get("opencode").unwrap()).clone();
        m.models.catalog = vec!["sh".into(), "-c".into(), r#"echo "$WHO/model-a""#.into()];
        m.models.catalog_format = Some("lines".into());
        let env = [("WHO".to_string(), "acme".to_string())];
        assert_eq!(
            offered(&m, &env, TIMEOUT).await.unwrap().unwrap().ids,
            ["acme/model-a"]
        );
        m.models.catalog = vec![
            "sh".into(),
            "-c".into(),
            "echo 'Authentication required' >&2; exit 1".into(),
        ];
        let err = offered(&m, &[], TIMEOUT).await.unwrap().unwrap_err();
        assert!(err.contains("Authentication required"), "{err}");
    }

    #[tokio::test]
    async fn checks_against_the_command() {
        let reg = ManifestRegistry::builtin();
        assert_eq!(
            check(reg.get("claude-code").unwrap(), "opus", TIMEOUT, &[]).await,
            Listing::Listed
        );
        let mut kiro = (**reg.get("kiro").unwrap()).clone();
        kiro.models.list = vec![
            "sh".into(),
            "-c".into(),
            r#"echo '{"models":[{"model_id":"auto"},{"model_id":"claude-sonnet-4.6"}]}'"#.into(),
        ];
        assert_eq!(check(&kiro, "auto", TIMEOUT, &[]).await, Listing::Listed);
        assert_eq!(
            check(&kiro, "gpt-9", TIMEOUT, &[]).await,
            Listing::Unlisted(vec!["auto".into(), "claude-sonnet-4.6".into()])
        );
        kiro.models.list = vec!["sh".into(), "-c".into(), "echo nope; exit 3".into()];
        assert!(matches!(
            check(&kiro, "auto", TIMEOUT, &[]).await,
            Listing::Unreadable(_)
        ));
        kiro.models.list = vec!["/no/such/kiro-cli".into()];
        assert!(matches!(
            check(&kiro, "auto", TIMEOUT, &[]).await,
            Listing::Unreadable(_)
        ));
        kiro.models.list = vec!["sleep".into(), "5".into()];
        assert!(matches!(
            check(&kiro, "auto", Duration::from_millis(100), &[]).await,
            Listing::Unreadable(_)
        ));
    }
}
