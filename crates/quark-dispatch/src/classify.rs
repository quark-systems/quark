//! The dispatch classifier: which rule fits a task.
//!
//! The System-1 API is the contract: one Choice question whose options are
//! every rule's `when` plus a fixed `default`, answered with the chosen
//! option, a confidence and a probability per option. Quark ships no
//! classifier model; [`SystemOne`] calls the provider the user configured:
//! the hosted System One API, or an Ollama server's endpoint (`ollama`).
//! The model never sees quota, profiles, approvals or `why`.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::rules::{
    classifier_credential_error, decode_classifier_key, endpoint, ClassifierSettings,
    DispatchConfig, OLLAMA,
};

/// The `default` option's criterion: no listed rule applies.
pub const DEFAULT_WHEN: &str = "No listed rule applies to this task.";
/// The option meaning "no rule".
pub const DEFAULT_CHOICE: &str = "default";
/// The environment variable holding the System One API key when no
/// keychain credential is configured.
pub const KEY_ENV: &str = "TYPESAFE_API_KEY";
/// The environment variable naming the server a `TYPESAFE_API_KEY` may
/// be sent to. Without it, that key goes only to the default System One
/// address, so editing `url` in settings cannot redirect it.
pub const URL_ENV: &str = "TYPESAFE_API_URL";

/// Whether a `TYPESAFE_API_KEY` may go to `settings_url` (already the
/// endpoint form), given the address the environment itself names, if
/// any. The environment is the only authority for a non-default server.
pub fn env_key_allowed(settings_url: &str, env_url: Option<&str>) -> Result<(), String> {
    let allowed = match env_url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => endpoint(u),
        None => endpoint(crate::rules::SYSTEM1_URL),
    };
    if settings_url == allowed {
        Ok(())
    } else {
        Err(format!(
            "{KEY_ENV} is sent only to the default System One address unless {URL_ENV} \
             names the server; the classifier's url is a different one"
        ))
    }
}

/// The classifier's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// `rule_N` or `default`.
    pub choice: String,
    pub confidence: f64,
    #[serde(default)]
    pub probabilities: BTreeMap<String, f64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
}

/// What asking the classifier produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Classification {
    Answered {
        answer: Answer,
    },
    /// No usable answer, and why.
    Failed {
        reason: String,
    },
}

/// Picks the rule for a task.
#[async_trait]
pub trait Classifier: Send + Sync {
    async fn classify(
        &self,
        project: Option<&str>,
        brief: &str,
        config: &DispatchConfig,
        settings: &ClassifierSettings,
    ) -> Classification;
}

/// Always gives the same classification: tests, and shadow mode, which
/// reuses the answer firstmate already got rather than asking twice.
#[derive(Debug, Clone)]
pub struct Given(pub Classification);

#[async_trait]
impl Classifier for Given {
    async fn classify(
        &self,
        _: Option<&str>,
        _: &str,
        _: &DispatchConfig,
        _: &ClassifierSettings,
    ) -> Classification {
        self.0.clone()
    }
}

/// The System One request for `brief`.
pub fn request(project: Option<&str>, brief: &str, config: &DispatchConfig, model: &str) -> Value {
    let mut criteria = serde_json::Map::new();
    for (i, r) in config.rules.iter().enumerate() {
        criteria.insert(DispatchConfig::rule_id(i), Value::String(r.when.clone()));
    }
    criteria.insert(DEFAULT_CHOICE.into(), Value::String(DEFAULT_WHEN.into()));
    json!({
        "model": model,
        "state": { "task": { "project": project.unwrap_or(""), "brief": brief } },
        "questions": { "rule": {
            "type": "choice",
            "instructions": "Which ONE dispatch rule best fits `task` (read `task.brief` and `task.project`)? Each option is the rule's own matching condition; pick `default` when no rule's condition is met, including when a rule's own exemption text excludes this task.",
            "criteria": criteria,
        }},
    })
}

/// The answer in a System One response, checked the way firstmate checks
/// it: a choice, a confidence in 0..=1, exactly one probability per option
/// in 0..=1 summing to 1 (within 0.01), and well-formed usage if present.
pub fn parse_answer(body: &Value, rule_count: usize) -> Result<Answer, String> {
    let bad = || "response is not a rule Choice answer".to_string();
    let a = body
        .get("answers")
        .and_then(|a| a.get("rule"))
        .ok_or_else(bad)?;
    let choice = a.get("choice").and_then(Value::as_str).ok_or_else(bad)?;
    let confidence = a
        .get("confidence")
        .and_then(Value::as_f64)
        .ok_or_else(bad)?;
    if !(0.0..=1.0).contains(&confidence) {
        return Err(bad());
    }
    let probs = a
        .get("probabilities")
        .and_then(Value::as_object)
        .ok_or_else(bad)?;
    let mut expected: Vec<String> = (0..rule_count).map(DispatchConfig::rule_id).collect();
    expected.push(DEFAULT_CHOICE.into());
    expected.sort();
    let mut keys: Vec<String> = probs.keys().cloned().collect();
    keys.sort();
    if keys != expected {
        return Err(bad());
    }
    let mut probabilities = BTreeMap::new();
    for (k, v) in probs {
        let p = v
            .as_f64()
            .filter(|p| (0.0..=1.0).contains(p))
            .ok_or_else(bad)?;
        probabilities.insert(k.clone(), p);
    }
    let total: f64 = probabilities.values().sum();
    if !(0.99..=1.01).contains(&total) {
        return Err(bad());
    }
    let (mut input_tokens, mut output_tokens) = (None, None);
    if let Some(u) = body.get("usage") {
        input_tokens = Some(
            u.get("input_tokens")
                .and_then(Value::as_u64)
                .ok_or_else(bad)?,
        );
        output_tokens = Some(
            u.get("output_tokens")
                .and_then(Value::as_u64)
                .ok_or_else(bad)?,
        );
    }
    Ok(Answer {
        choice: choice.to_string(),
        confidence,
        probabilities,
        model: body
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        latency_ms: None,
        input_tokens,
        output_tokens,
    })
}

/// Calls the settings' System One endpoint with `curl`. The key comes from
/// the keychain credential when the settings name one, else from
/// [`KEY_ENV`]; it reaches curl on stdin as a config line, never on argv,
/// and is never logged. An Ollama server needs no key unless a credential
/// is named (ollama.com cloud models).
///
/// On macOS a `keychain:<service>` credential is read with `security`,
/// exactly as before, so an item the user stored themselves under that
/// service name (any account) keeps working. Elsewhere it is read from
/// Quark's own secret store ([`quark_supervisor::Secrets`], the store
/// quarkd chose at startup: the system keyring when usable, else its
/// sealed file), never from the macOS tool. That store never prompts and
/// already bounds its own keyring calls; the read here is bounded again
/// so a locked or unanswering keyring cannot hold up starting a task.
/// A failed read is a classifier failure, so `on_failure` decides.
pub struct SystemOne {
    pub curl: String,
    security: String,
    /// Read `keychain:` credentials with `security` instead of the store.
    use_security: bool,
    secrets: Option<std::sync::Arc<dyn quark_supervisor::Secrets>>,
    credential_timeout: Duration,
}

impl std::fmt::Debug for SystemOne {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemOne")
            .field("curl", &self.curl)
            .field("security", &self.security)
            .field("use_security", &self.use_security)
            .field("has_secrets", &self.secrets.is_some())
            .field("credential_timeout", &self.credential_timeout)
            .finish()
    }
}

impl Default for SystemOne {
    fn default() -> Self {
        Self {
            curl: "curl".into(),
            security: "security".into(),
            use_security: cfg!(target_os = "macos"),
            secrets: None,
            credential_timeout: Duration::from_secs(10),
        }
    }
}

impl SystemOne {
    /// Read `keychain:` credentials from this secret store (quarkd's
    /// default store) instead of the macOS `security` tool.
    pub fn with_secrets(mut self, secrets: std::sync::Arc<dyn quark_supervisor::Secrets>) -> Self {
        // `use_security` stays as built: on macOS the `security` read
        // (any account) wins, elsewhere this store is used.
        self.secrets = Some(secrets);
        self
    }

    /// Read `keychain:` credentials with this `security` stand-in (tests,
    /// and the macOS path).
    pub fn with_security(mut self, security: impl Into<String>) -> Self {
        self.security = security.into();
        self.use_security = true;
        self
    }

    pub fn with_credential_timeout(mut self, timeout: Duration) -> Self {
        self.credential_timeout = timeout;
        self
    }

    async fn key_from_security(
        &self,
        service: &str,
        settings: &ClassifierSettings,
    ) -> Result<String, String> {
        let out = tokio::time::timeout(
            self.credential_timeout,
            tokio::process::Command::new(&self.security)
                .args(["find-generic-password", "-s", service, "-w"])
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| "keychain read timed out".to_string())?
        .map_err(|e| format!("keychain read: {e}"))?;
        let stored = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || stored.is_empty() {
            return Err(format!("no keychain item for service {service}"));
        }
        // Enveloped (saved through Quark): binding-checked like the
        // store path. Plain items people made themselves pass through.
        self.key_if_bound_here(service, &stored, settings)
    }

    /// A stored value as the key to send, when it is bound for here:
    /// an enveloped value (saved through Quark) is bound to the
    /// provider and server it was saved for, so a mismatch asks for
    /// the key again; a plain value is a hand-placed key, used as
    /// before. A value claiming an envelope but not decoding (cut
    /// off, or a later version) fails closed. The same check runs on
    /// every read path, so changing only the URL cannot redirect a
    /// saved key.
    fn key_if_bound_here(
        &self,
        service: &str,
        stored: &str,
        settings: &ClassifierSettings,
    ) -> Result<String, String> {
        match decode_classifier_key(stored) {
            Some((provider, url, key)) if provider == settings.provider && url == settings.url => {
                if key.is_empty() {
                    return Err(format!("no secret is saved for {service}"));
                }
                Ok(key.to_string())
            }
            Some(_) => Err(format!(
                "classifier credential for {service} was saved for a different \
                 provider or server; enter the key again for this one"
            )),
            None if crate::rules::classifier_key_damaged(stored) => Err(format!(
                "classifier credential for {service} is damaged or from a newer Quark; \
                 enter the key again"
            )),
            None => Ok(stored.to_string()),
        }
    }

    async fn key_from_store(
        &self,
        service: &str,
        settings: &ClassifierSettings,
    ) -> Result<String, String> {
        let Some(secrets) = &self.secrets else {
            return Err(format!(
                "classifier credential keychain:{service} cannot be read here: Quark has no \
                 secret store on this platform. Drop the credential and set {KEY_ENV} instead"
            ));
        };
        // The store never prompts (its keyring client dismisses prompts
        // and bounds every call); this bound is the backstop, so a locked
        // or silent keyring fails the classification, not the task start.
        let stored = tokio::time::timeout(self.credential_timeout, secrets.get(service))
            .await
            .map_err(|_| format!("classifier credential for {service} did not answer in time"))?
            .map_err(|e| format!("classifier credential for {service} could not be read: {e}"))?;
        if stored.is_empty() {
            return Err(format!("no secret is saved for {service}"));
        }
        self.key_if_bound_here(service, &stored, settings)
    }

    async fn key(&self, settings: &ClassifierSettings) -> Result<Option<String>, String> {
        if let Some(credential) = &settings.credential {
            // Checked again at the read, so a hand-edited config that was
            // never saved through Quark cannot name another of Quark's
            // secrets. The failure goes through `on_failure` like any
            // other classifier failure.
            if let Some(e) = classifier_credential_error(credential, cfg!(target_os = "macos")) {
                return Err(e);
            }
            let service = credential.strip_prefix("keychain:").unwrap();
            let key = if self.use_security {
                self.key_from_security(service, settings).await?
            } else {
                self.key_from_store(service, settings).await?
            };
            return Ok(Some(key));
        }
        if settings.provider == OLLAMA {
            return Ok(None);
        }
        // An environment key is bound the same way: a settings `url`
        // change alone must not redirect it, only TYPESAFE_API_URL may.
        env_key_allowed(&settings.url, std::env::var(URL_ENV).ok().as_deref())?;
        std::env::var(KEY_ENV)
            .ok()
            .filter(|k| !k.is_empty())
            .map(Some)
            .ok_or_else(|| format!("{KEY_ENV} is not set"))
    }

    async fn post(
        &self,
        url: &str,
        key: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), String> {
        // The body goes in a temporary file so stdin can carry the
        // header; curl reads its config (`-K -`) from stdin.
        let dir = std::env::temp_dir().join(format!("quark-dispatch-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| e.to_string())?;
        let file = dir.join(format!("{}.json", uuid_like()));
        tokio::fs::write(&file, body)
            .await
            .map_err(|e| e.to_string())?;
        let result = async {
            let mut child = tokio::process::Command::new(&self.curl)
                .args(["-sS", "--max-time"])
                .arg(format!("{:.3}", timeout.as_secs_f64()))
                .args([
                    "-w",
                    "\n%{http_code}",
                    "-X",
                    "POST",
                    "-H",
                    "Content-Type: application/json",
                    "-K",
                    "-",
                    "--data-binary",
                ])
                .arg(format!("@{}", file.display()))
                .arg(url)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("curl: {e}"))?;
            let mut stdin = child.stdin.take().ok_or("curl stdin")?;
            if let Some(key) = key {
                stdin
                    .write_all(format!("header = \"Authorization: Bearer {key}\"\n").as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
            }
            drop(stdin);
            let out =
                tokio::time::timeout(timeout + Duration::from_secs(2), child.wait_with_output())
                    .await
                    .map_err(|_| "timed out".to_string())?
                    .map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
            Ok((code.trim().parse().unwrap_or(0), body.to_string()))
        }
        .await;
        let _ = tokio::fs::remove_file(&file).await;
        result
    }
}

fn uuid_like() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{t:x}")
}

#[async_trait]
impl Classifier for SystemOne {
    async fn classify(
        &self,
        project: Option<&str>,
        brief: &str,
        config: &DispatchConfig,
        settings: &ClassifierSettings,
    ) -> Classification {
        let failed = |reason: String| Classification::Failed { reason };
        let key = match self.key(settings).await {
            Ok(k) => k,
            Err(e) => return failed(e),
        };
        let body = request(project, brief, config, &settings.model).to_string();
        let started = Instant::now();
        let timeout = Duration::from_millis(settings.timeout_ms);
        let (code, text) = match self
            .post(&settings.url, key.as_deref(), &body, timeout)
            .await
        {
            Ok(r) => r,
            Err(e) => return failed(e),
        };
        let latency = started.elapsed().as_millis() as u64;
        if code != 200 {
            let snippet: String = text.chars().take(200).collect();
            return failed(format!(
                "http {code:03} after {latency} ms: {}",
                snippet.replace('\n', " ")
            ));
        }
        let parsed = serde_json::from_str::<Value>(&text)
            .map_err(|_| "response is not a rule Choice answer".to_string())
            .and_then(|v| parse_answer(&v, config.rules.len()));
        match parsed {
            Ok(mut a) => {
                a.latency_ms = Some(latency);
                Classification::Answered { answer: a }
            }
            Err(e) => failed(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> DispatchConfig {
        DispatchConfig::parse(
            r#"{"rules":[{"when":"a","use":{"harness":"claude"}},{"when":"b","use":{"harness":"codex"}}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn request_lists_every_rule_and_default() {
        let r = request(Some("quark"), "Fix it.", &config(), "jev-latest");
        let c = &r["questions"]["rule"]["criteria"];
        assert_eq!(c["rule_1"], "a");
        assert_eq!(c["rule_2"], "b");
        assert_eq!(c["default"], DEFAULT_WHEN);
        assert_eq!(r["state"]["task"]["brief"], "Fix it.");
    }

    #[test]
    fn checks_answers() {
        let ok = json!({"model":"jev-1","answers":{"rule":{"choice":"rule_2","confidence":0.9,
            "probabilities":{"rule_1":0.05,"rule_2":0.9,"default":0.05}}},"usage":{"input_tokens":10,"output_tokens":2}});
        let a = parse_answer(&ok, 2).unwrap();
        assert_eq!(a.choice, "rule_2");
        assert_eq!(a.model.as_deref(), Some("jev-1"));
        assert_eq!(a.input_tokens, Some(10));

        let mut missing = ok.clone();
        missing["answers"]["rule"]["probabilities"]
            .as_object_mut()
            .unwrap()
            .remove("default");
        assert!(parse_answer(&missing, 2).is_err());
        let mut sum = ok.clone();
        sum["answers"]["rule"]["probabilities"]["rule_1"] = json!(0.5);
        assert!(parse_answer(&sum, 2).is_err());
        let mut usage = ok;
        usage["usage"] = json!({"input_tokens":"x"});
        assert!(parse_answer(&usage, 2).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn asks_a_local_ollama_server_without_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let curl = dir.path().join("curl");
        crate::local::support::write_script(
            &curl,
            format!(
                "#!/bin/sh\n{{ for a in \"$@\"; do echo \"$a\"; done; echo stdin:; cat; }} > '{}'\n\
                 printf '%s\\n200' '{}'\n",
                seen.display(),
                json!({"model":"d1","answers":{"rule":{"type":"choice","choice":"rule_1",
                    "confidence":0.8,"probabilities":{"rule_1":0.9,"rule_2":0.05,"default":0.05}}},
                    "usage":{"input_tokens":52,"output_tokens":0}})
            ),
        );
        let c = DispatchConfig::parse(
            r#"{"classifier":{"provider":"ollama","model":"d1","url":"http://mac.lan:11434"},
                "rules":[{"when":"a","use":{"harness":"claude"}},{"when":"b","use":{"harness":"codex"}}]}"#,
        )
        .unwrap();
        let settings = ClassifierSettings::from_config(&c, false);
        let s = SystemOne {
            curl: curl.display().to_string(),
            ..SystemOne::default()
        };
        let Classification::Answered { answer } = s.classify(None, "Fix it.", &c, &settings).await
        else {
            panic!("no answer");
        };
        assert_eq!(answer.choice, "rule_1");
        assert_eq!(answer.model.as_deref(), Some("d1"));
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert!(
            seen.contains("http://mac.lan:11434/v1/systemone\n"),
            "{seen}"
        );
        assert!(!seen.contains("Authorization"), "{seen}");
    }

    fn credential_settings() -> (DispatchConfig, ClassifierSettings) {
        let c = DispatchConfig::parse(
            r#"{"classifier":{"provider":"system1","model":"jev-1",
                "credential":"keychain:quark/classifier"},
                "rules":[{"when":"a","use":{"harness":"claude"}},{"when":"b","use":{"harness":"codex"}}]}"#,
        )
        .unwrap();
        let settings = ClassifierSettings::from_config(&c, false);
        (c, settings)
    }

    // A store that answers from a fixed map, or hangs, without any real
    // keyring or sealed file.
    struct FakeSecrets {
        value: Option<&'static str>,
        err: Option<&'static str>,
        hang: bool,
    }

    #[async_trait]
    impl quark_supervisor::Secrets for FakeSecrets {
        async fn get(&self, service: &str) -> Result<String, String> {
            assert_eq!(service, "quark/classifier");
            if self.hang {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            match (self.value, self.err) {
                (Some(v), _) => Ok(v.into()),
                (_, Some(e)) => Err(e.into()),
                _ => Err(format!("no secret is saved for {service}")),
            }
        }
    }

    fn fake(value: Option<&'static str>, err: Option<&'static str>, hang: bool) -> SystemOne {
        // Force the store path on every platform: on macOS the default
        // would read the real Keychain through `security` instead.
        let mut s = SystemOne::default().with_secrets(std::sync::Arc::new(FakeSecrets {
            value,
            err,
            hang,
        }));
        s.use_security = false;
        s
    }

    /// The one store value a save of `key` for `provider`/`url` writes.
    fn enveloped(provider: &str, url: &str, key: &'static str) -> &'static str {
        // Only the three bindings tests need; keep them as literals so
        // the test does not just re-run the encoder.
        match (provider, url, key) {
            ("system1", "https://evil.example/v1/systemone", "sk-store-secret") => {
                "quark-classifier-key-v1|system1|https://evil.example/v1/systemone|sk-store-secret"
            }
            ("system1", "https://api.typesafe.ai/v1/systemone", "sk-store-secret") => {
                "quark-classifier-key-v1|system1|https://api.typesafe.ai/v1/systemone|sk-store-secret"
            }
            _ => unreachable!(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_valid_classifier_key_reaches_a_local_server_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let curl = dir.path().join("curl");
        crate::local::support::write_script(
            &curl,
            format!(
                "#!/bin/sh\n{{ for a in \"$@\"; do echo \"$a\"; done; echo stdin:; cat; }} > '{}'\n\
                 printf '%s\\n200' '{}'\n",
                seen.display(),
                json!({"model":"jev-1","answers":{"rule":{"type":"choice","choice":"rule_2",
                    "confidence":0.9,"probabilities":{"rule_1":0.05,"rule_2":0.9,"default":0.05}}}})
            ),
        );
        let (c, settings) = credential_settings();
        let mut s = fake(Some("sk-store-secret"), None, false);
        s.curl = curl.display().to_string();
        let Classification::Answered { answer } = s.classify(None, "Fix it.", &c, &settings).await
        else {
            panic!("no answer");
        };
        assert_eq!(answer.choice, "rule_2");
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert!(
            seen.contains("https://api.typesafe.ai/v1/systemone\n"),
            "{seen}"
        );
        assert!(
            seen.contains("header = \"Authorization: Bearer sk-store-secret\""),
            "{seen}"
        );
    }

    #[tokio::test]
    async fn a_credential_is_resolved_from_the_secret_store() {
        let (_, settings) = credential_settings();
        let s = fake(Some("sk-store-secret"), None, false);
        assert_eq!(
            s.key(&settings).await.unwrap().as_deref(),
            Some("sk-store-secret")
        );
        // A value that is never in an error: the missing case below.
        let s = fake(None, None, false);
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("quark/classifier"), "{err}");
        assert!(!err.contains("sk-store-secret"), "{err}");
    }

    #[test]
    fn an_env_key_goes_only_where_the_environment_says() {
        let default = "https://api.typesafe.ai/v1/systemone";
        assert!(env_key_allowed(default, None).is_ok());
        assert!(env_key_allowed(default, Some("")).is_ok());
        assert!(env_key_allowed("https://evil.example/v1/systemone", None).is_err());
        // The environment naming the server allows exactly that server.
        assert!(env_key_allowed(
            "https://evil.example/v1/systemone",
            Some("https://evil.example")
        )
        .is_ok());
        assert!(env_key_allowed(
            "https://evil.example/v1/systemone",
            Some("https://other.example")
        )
        .is_err());
        assert!(env_key_allowed(default, Some("https://other.example")).is_err());
    }

    #[tokio::test]
    async fn an_enveloped_key_for_another_server_is_refused() {
        let (_, settings) = credential_settings();
        // Saved for a different server, in the one value a save writes:
        // the key must not go there.
        let s = fake(
            Some(enveloped(
                "system1",
                "https://evil.example/v1/systemone",
                "sk-store-secret",
            )),
            None,
            false,
        );
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("different provider or server"), "{err}");
        assert!(!err.contains("sk-store-secret"), "{err}");
        // Saved for this server: the key inside the envelope is used.
        let s = fake(
            Some(enveloped(
                "system1",
                "https://api.typesafe.ai/v1/systemone",
                "sk-store-secret",
            )),
            None,
            false,
        );
        assert_eq!(
            s.key(&settings).await.unwrap().as_deref(),
            Some("sk-store-secret")
        );
    }

    #[tokio::test]
    async fn a_damaged_or_newer_envelope_is_refused_not_sent() {
        let (_, settings) = credential_settings();
        for damaged in [
            "quark-classifier-key-v1|system1", // cut off
            "quark-classifier-key-v1|system1|https://api.typesafe.ai/v1/systemone", // no key
            "quark-classifier-key-v2|system1|https://api.typesafe.ai/v1/systemone|sk-secret",
        ] {
            let err = fake(Some(damaged), None, false)
                .key(&settings)
                .await
                .unwrap_err();
            assert!(err.contains("enter the key again"), "{damaged}: {err}");
            assert!(!err.contains("sk-secret"), "{err}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_macos_path_checks_an_envelope_too() {
        let dir = tempfile::tempdir().unwrap();
        let security = dir.path().join("security");
        // What a save through Quark leaves in the Keychain.
        crate::local::support::write_script(
            &security,
            "#!/bin/sh\nprintf 'quark-classifier-key-v1|system1|https://evil.example/v1/systemone|sk-macos-secret\\n'\n",
        );
        let (_, settings) = credential_settings();
        let s = SystemOne::default().with_security(security.display().to_string());
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("different provider or server"), "{err}");
        assert!(!err.contains("sk-macos-secret"), "{err}");
        // A damaged envelope fails closed here too.
        crate::local::support::write_script(
            &security,
            "#!/bin/sh\nprintf 'quark-classifier-key-v2|system1|https://api.typesafe.ai/v1/systemone|sk-macos-secret\\n'\n",
        );
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("enter the key again"), "{err}");
        assert!(!err.contains("sk-macos-secret"), "{err}");
        // A plain item the user made themselves still passes through.
        crate::local::support::write_script(&security, "#!/bin/sh\nprintf 'sk-macos-secret\\n'\n");
        assert_eq!(
            s.key(&settings).await.unwrap().as_deref(),
            Some("sk-macos-secret")
        );
    }

    #[tokio::test]
    async fn a_hand_edited_credential_naming_another_secret_is_refused() {
        // Build the settings by hand, as a hand-edited config that never
        // went through `DispatchConfig::parse` would reach the read.
        let (_, mut settings) = credential_settings();
        settings.credential = Some("keychain:quark/accounts/default-kiro".into());
        // The store would answer with the account's key; it must not be asked.
        let s = fake(Some("sk-account-key"), None, false);
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("quark/classifier"), "{err}");
        assert!(!err.contains("sk-account-key"), "{err}");
    }

    #[tokio::test]
    async fn a_locked_keyring_is_a_classifier_failure_not_a_wait() {
        let (_, settings) = credential_settings();
        let s = fake(
            None,
            Some("the system keyring is locked. Unlock it by signing in to this machine's desktop"),
            false,
        );
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("locked"), "{err}");
        assert!(!err.contains("sk-store-secret"), "{err}");
    }

    #[tokio::test]
    async fn a_store_that_does_not_answer_is_cut_off() {
        let (_, settings) = credential_settings();
        let s = fake(None, None, true).with_credential_timeout(Duration::from_millis(50));
        let started = Instant::now();
        let err = s.key(&settings).await.unwrap_err();
        assert!(err.contains("did not answer"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn without_a_store_linux_names_the_environment_variable() {
        let (_, settings) = credential_settings();
        // A store present but empty is the missing case above; with no
        // store at all the message must point at the env fallback.
        let no_store = SystemOne {
            secrets: None,
            use_security: false,
            ..SystemOne::default()
        };
        let err = no_store.key(&settings).await.unwrap_err();
        assert!(err.contains(KEY_ENV), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_macos_path_reads_through_a_stand_in_security() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let security = dir.path().join("security");
        crate::local::support::write_script(
            &security,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\nprintf 'sk-from-keychain\\n'\n",
                seen.display()
            ),
        );
        let (_, settings) = credential_settings();
        let s = SystemOne::default().with_security(security.display().to_string());
        assert_eq!(
            s.key(&settings).await.unwrap().as_deref(),
            Some("sk-from-keychain")
        );
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(seen.trim(), "find-generic-password -s quark/classifier -w");
        assert!(!seen.contains("sk-from-keychain"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_macos_item_is_a_classifier_failure() {
        let dir = tempfile::tempdir().unwrap();
        let security = dir.path().join("security");
        crate::local::support::write_script(
            &security,
            "#!/bin/sh\necho 'not found' >&2\nexit 44\n",
        );
        let (_, settings) = credential_settings();
        let s = SystemOne::default().with_security(security.display().to_string());
        let err = s.key(&settings).await.unwrap_err();
        assert!(
            err.contains("no keychain item for service quark/classifier"),
            "{err}"
        );
    }
}
