//! A Project's dispatch rules, in the shape quarkd compiles `dispatch.yaml`
//! to (firstmate's `config/crew-dispatch.json`).
//!
//! ```json
//! {
//!   "classifier": { "provider": "system1", "confidence_floor": 0.6 },
//!   "default_select": "quota-balanced",
//!   "rules": [
//!     { "when": "A trivial edit.", "select": "ordered",
//!       "use": [{ "harness": "claude", "model": "claude-sonnet-5", "effort": "low" }] }
//!   ],
//!   "default": { "harness": "claude", "effort": "medium" }
//! }
//! ```
//!
//! `use` and `default` take one profile or a list. A profile's `pool` is
//! Quark's own (the account pool it runs under); firstmate never sees it.

use serde::{Deserialize, Deserializer, Serialize};

/// The default classifier confidence floor.
pub const DEFAULT_CONFIDENCE_FLOOR: f64 = 0.6;
/// The default classifier timeout.
pub const DEFAULT_TIMEOUT_MS: u64 = 5000;
/// The default timeout for an Ollama classifier, which loads its model on
/// the first call after it idles and can take longer than the hosted API.
pub const OLLAMA_TIMEOUT_MS: u64 = 15_000;
/// The default System One model.
pub const DEFAULT_CLASSIFIER_MODEL: &str = "jev-latest";
/// The provider for the hosted System One API.
pub const SYSTEM1: &str = "system1";
/// The provider for an Ollama server's System One endpoint.
pub const OLLAMA: &str = "ollama";
/// The hosted System One server.
pub const SYSTEM1_URL: &str = "https://api.typesafe.ai";
/// A local Ollama server.
pub const OLLAMA_URL: &str = "http://localhost:11434";
/// The System One endpoint's path on either server.
pub const SYSTEM_ONE_PATH: &str = "/v1/systemone";

/// The only secret-store namespace a classifier credential may name on
/// Linux: `quark/classifier`, or `quark/classifier/<name>`. Every other
/// `quark/...` name belongs to Quark itself (accounts, Projects, hosts),
/// and a classifier must never be able to send one of those to a server.
pub const CLASSIFIER_NAMESPACE: &str = "quark/classifier";

/// Why a `keychain:<service>` classifier credential may not be used, or
/// `None` when it may. Exact, case-sensitive path rules: a service in the
/// classifier namespace is `quark/classifier` itself or a name under it,
/// with no empty, `.` or `..` segment and no spaces. On macOS a service
/// the user made themselves (any first segment other than Quark's own
/// `quark`, case-insensitively) keeps working through `security`; on
/// Linux, where the credential is read from Quark's own secret store,
/// only the classifier namespace may be named. The input is never echoed:
/// it may be a key pasted inline.
pub fn classifier_credential_error(credential: &str, on_macos: bool) -> Option<String> {
    if classifier_credential_shape_error(credential).is_some() {
        return classifier_credential_shape_error(credential);
    }
    let service = credential.strip_prefix("keychain:").unwrap();
    // `binding` stays reserved: an earlier build kept a saved key's
    // binding at `<service>/binding`, so no credential may name one
    // of those, even though bindings now ride in the key's own value.
    if service.rsplit('/').next() == Some("binding") {
        return Some(
            "classifier credential may not name a binding entry (a name ending in /binding)".into(),
        );
    }
    if service == CLASSIFIER_NAMESPACE
        || service
            .strip_prefix(CLASSIFIER_NAMESPACE)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return None;
    }
    let first = service.split('/').next().unwrap_or("");
    if first.eq_ignore_ascii_case("quark") {
        return Some(
            "classifier credential may name only quark/classifier or a name under it; \
             other quark/ names hold Quark's own secrets"
                .into(),
        );
    }
    if on_macos {
        return None;
    }
    Some(
        "on Linux a classifier credential may name only quark/classifier or a name under \
         it, because it is read from Quark's own secret store"
            .into(),
    )
}

/// Why a credential is not even a well-formed `keychain:<service>`
/// reference (no prefix, bad characters, empty/`.`/`..` segments), or
/// `None` when it is. Save-time and runtime checks both want this; the
/// namespace rule below is save-time only, so a refused credential in
/// an already-written config still loads and fails at the read instead.
pub fn classifier_credential_shape_error(credential: &str) -> Option<String> {
    let service = credential.strip_prefix("keychain:").unwrap_or("");
    let shaped = !service.is_empty()
        && service.starts_with(|c: char| c.is_ascii_alphanumeric())
        && service
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/@-".contains(c))
        && service
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
    if shaped {
        None
    } else {
        Some(
            "credential must be a keychain reference such as keychain:quark/classifier, \
             never an inline key"
                .into(),
        )
    }
}

/// The envelope a classifier key saved through Quark is kept in: one
/// store value carrying the provider and server it was saved for, so
/// the key and its binding are written (and replaced) by a single
/// `set` and can never be observed apart. A stored value without this
/// prefix is a hand-placed key, used as before.
pub const CLASSIFIER_KEY_ENVELOPE: &str = "quark-classifier-key-v1";

/// One store value for a key saved for `provider` at `url` (already in
/// endpoint form). The key itself may contain `|`; only the first
/// three separators are structural.
pub fn encode_classifier_key(provider: &str, url: &str, key: &str) -> String {
    format!("{CLASSIFIER_KEY_ENVELOPE}|{provider}|{url}|{key}")
}

/// The `(provider, url, key)` of an enveloped value, or `None` for a
/// hand-placed plain key.
pub fn decode_classifier_key(stored: &str) -> Option<(&str, &str, &str)> {
    let mut parts = stored.splitn(4, '|');
    if parts.next()? != CLASSIFIER_KEY_ENVELOPE {
        return None;
    }
    Some((parts.next()?, parts.next()?, parts.next()?))
}

/// Whether `stored` claims to be a saved classifier key (it carries an
/// envelope prefix) but does not decode: cut off, or written by a
/// later version. Such a value must fail closed, never fall through
/// as a hand-placed key.
pub fn classifier_key_damaged(stored: &str) -> bool {
    stored.starts_with("quark-classifier-key-") && decode_classifier_key(stored).is_none()
}

/// How a candidate list is resolved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Select {
    /// The first eligible candidate in listed order.
    Ordered,
    /// The eligible candidate with the highest spend priority.
    #[default]
    QuotaBalanced,
}

/// A quota floor: `scope` of `provider` must have at least `min_percent`
/// left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Floor {
    pub scope: String,
    pub min_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// One candidate agent: a harness with its model and effort, the account
/// pool it runs under, and its quota declarations.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Account pool; absent runs under the harness's default account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Quota provider family, when the harness alone does not name one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<Floor>,
    /// `budget`: priced by budget, with no quota to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<String>,
}

impl Profile {
    pub fn new(harness: impl Into<String>) -> Self {
        Self {
            harness: harness.into(),
            ..Self::default()
        }
    }

    pub fn is_budget(&self) -> bool {
        self.pricing.as_deref() == Some("budget")
    }

    /// `harness:model`, as a person reads it.
    pub fn label(&self) -> String {
        format!("{}:{}", self.harness, self.model.as_deref().unwrap_or("-"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The condition a task must meet, in plain words.
    pub when: String,
    #[serde(rename = "use", deserialize_with = "one_or_many")]
    pub profiles: Vec<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Select>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// `captain` (any person): the rule needs a person's approval before
    /// dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<Floor>,
}

/// What to do when the classifier gives no usable answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnFailure {
    /// Report it; the coordinator picks.
    #[default]
    Coordinator,
    /// Select from the default profiles.
    Default,
}

/// The `classifier` block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifierBlock {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `keychain:<service>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// The server, e.g. `http://mac.lan:11434`; the provider's own when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_floor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<OnFailure>,
}

/// A Project's dispatch rules.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DispatchConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier: Option<ClassifierBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_select: Option<Select>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub default: Vec<Profile>,
}

impl DispatchConfig {
    /// Load a written config at runtime. A credential naming a forbidden
    /// service still loads: [`SystemOne`] refuses it at the read, so the
    /// classification fails and `on_failure` decides while the other
    /// rules stay usable. Saving goes through [`Self::parse_for_save`].
    pub fn parse(json: &str) -> Result<Self, String> {
        let c: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        c.check()?;
        Ok(c)
    }

    /// Parse a config being written, refusing a credential outside the
    /// classifier namespace.
    pub fn parse_for_save(json: &str) -> Result<Self, String> {
        let c = Self::parse(json)?;
        c.check_for_save()?;
        Ok(c)
    }

    /// [`Self::check`] plus the credential namespace rule.
    pub fn check_for_save(&self) -> Result<(), String> {
        if let Some(cred) = self
            .classifier
            .as_ref()
            .and_then(|c| c.credential.as_deref())
        {
            if let Some(e) = classifier_credential_error(cred, cfg!(target_os = "macos")) {
                return Err(e);
            }
        }
        Ok(())
    }

    /// What firstmate refuses from the file alone.
    pub fn check(&self) -> Result<(), String> {
        let profiles = self
            .rules
            .iter()
            .flat_map(|r| &r.profiles)
            .chain(&self.default);
        for p in profiles {
            if p.harness.trim().is_empty() {
                return Err("a profile has no harness".into());
            }
        }
        for (i, r) in self.rules.iter().enumerate() {
            if r.profiles.is_empty() {
                return Err(format!("rule {} has no profiles", i + 1));
            }
            if r.when.trim().is_empty() {
                return Err(format!("rule {} has no condition", i + 1));
            }
        }
        if let Some(c) = &self.classifier {
            if let Some(f) = c.confidence_floor {
                if !(0.0..=1.0).contains(&f) {
                    return Err(format!("classifier confidence_floor {f} is not 0 to 1"));
                }
            }
            if let Some(t) = c.timeout_ms {
                if !(1..=60_000).contains(&t) {
                    return Err(format!("classifier timeout_ms {t} is not 1 to 60000"));
                }
            }
            if let Some(cred) = &c.credential {
                if let Some(e) = classifier_credential_shape_error(cred) {
                    return Err(e);
                }
            }
            if let Some(u) = &c.url {
                if !(u.starts_with("http://") || u.starts_with("https://")) {
                    return Err(format!("classifier url {u:?} is not http(s)"));
                }
            }
            match c.provider.as_deref() {
                None | Some("none") | Some(SYSTEM1) | Some(OLLAMA) => {}
                Some(p) => return Err(format!("classifier provider {p:?}")),
            }
        }
        Ok(())
    }

    /// The id the classifier and the resolution use for rule `i` (0-based).
    pub fn rule_id(i: usize) -> String {
        format!("rule_{}", i + 1)
    }

    /// The rule named `rule_N`, if there is one.
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        let n: usize = id.strip_prefix("rule_")?.parse().ok()?;
        self.rules.get(n.checked_sub(1)?)
    }

    /// The resolution's id for a rule the coordinator names: `rule_N`, a
    /// rule's `name` (ignoring case), or `default`.
    pub fn find_rule(&self, name: &str) -> Option<String> {
        let name = name.trim();
        if name.eq_ignore_ascii_case(crate::classify::DEFAULT_CHOICE) {
            return Some(crate::classify::DEFAULT_CHOICE.into());
        }
        if self.rule(name).is_some() {
            return Some(name.to_string());
        }
        self.rules
            .iter()
            .position(|r| {
                r.name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(name))
            })
            .map(Self::rule_id)
    }

    /// The profiles of the rule the coordinator names (`rule_N`, a rule's
    /// name, or `default`), in the rule's own order.
    pub fn profiles_of(&self, name: &str) -> Option<&[Profile]> {
        let id = self.find_rule(name)?;
        if id == crate::classify::DEFAULT_CHOICE {
            return Some(&self.default);
        }
        self.rule(&id).map(|r| r.profiles.as_slice())
    }

    /// `rule_N (Name)` for a rule id, or the id alone when the rule has no
    /// name (or is `default`).
    pub fn rule_label(&self, id: &str) -> String {
        match self.rule(id).and_then(|r| r.name.as_deref()) {
            Some(n) => format!("{id} ({n})"),
            None => id.to_string(),
        }
    }

    /// The rules as the coordinator matches them: each rule's id, name and
    /// condition, then the default.
    pub fn menu(&self) -> String {
        let mut out: Vec<String> = self
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let name = r
                    .name
                    .as_deref()
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default();
                format!("{}{name}: {}", Self::rule_id(i), r.when.trim())
            })
            .collect();
        out.push(format!(
            "{}: {}",
            crate::classify::DEFAULT_CHOICE,
            crate::classify::DEFAULT_WHEN
        ));
        out.join("; ")
    }
}

/// The classifier settings in effect.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassifierSettings {
    /// Whether the classifier is asked at all.
    pub on: bool,
    /// `system1` or `ollama`.
    pub provider: String,
    /// The System One endpoint.
    pub url: String,
    pub model: String,
    pub credential: Option<String>,
    pub confidence_floor: f64,
    pub timeout_ms: u64,
    pub on_failure: OnFailure,
}

impl ClassifierSettings {
    /// The settings `config` asks for. Without a `classifier` block the
    /// classifier is on only when an API key is in the environment
    /// (`key_present`), as firstmate's opt-in gate has it.
    pub fn from_config(config: &DispatchConfig, key_present: bool) -> Self {
        let block = config.classifier.clone().unwrap_or_default();
        let on = match (&config.classifier, block.provider.as_deref()) {
            (None, _) => key_present,
            (Some(_), Some(SYSTEM1 | OLLAMA)) => true,
            (Some(_), _) => false,
        };
        let provider = match block.provider.as_deref() {
            Some(OLLAMA) => OLLAMA,
            _ => SYSTEM1,
        };
        let server = block.url.unwrap_or_else(|| {
            if provider == OLLAMA {
                OLLAMA_URL
            } else {
                SYSTEM1_URL
            }
            .into()
        });
        Self {
            on,
            provider: provider.into(),
            url: endpoint(&server),
            model: block
                .model
                .unwrap_or_else(|| DEFAULT_CLASSIFIER_MODEL.to_string()),
            credential: block.credential,
            confidence_floor: block.confidence_floor.unwrap_or(DEFAULT_CONFIDENCE_FLOOR),
            timeout_ms: block.timeout_ms.unwrap_or(if provider == OLLAMA {
                OLLAMA_TIMEOUT_MS
            } else {
                DEFAULT_TIMEOUT_MS
            }),
            on_failure: block.on_failure.unwrap_or_default(),
        }
    }
}

/// The System One endpoint on `server`, which may already name it.
pub fn endpoint(server: &str) -> String {
    let server = server.trim_end_matches('/');
    if server.ends_with(SYSTEM_ONE_PATH) {
        server.to_string()
    } else {
        format!("{server}{SYSTEM_ONE_PATH}")
    }
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Profile>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(Profile),
        Many(Vec<Profile>),
    }
    Ok(match Option::<OneOrMany>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::One(p)) => vec![p],
        Some(OneOrMany::Many(ps)) => ps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_or_many() {
        let c = DispatchConfig::parse(
            r#"{"rules":[{"when":"x","use":{"harness":"claude"}},
                {"when":"y","use":[{"harness":"codex","model":"gpt-5.5"},{"harness":"claude","pricing":"budget"}],"select":"ordered"}],
               "default":{"harness":"claude","effort":"medium"}}"#,
        )
        .unwrap();
        assert_eq!(c.rules[0].profiles.len(), 1);
        assert_eq!(c.rules[1].profiles.len(), 2);
        assert_eq!(c.rules[1].select, Some(Select::Ordered));
        assert!(c.rules[1].profiles[1].is_budget());
        assert_eq!(c.default[0].effort.as_deref(), Some("medium"));
        assert_eq!(c.rule("rule_2").unwrap().when, "y");
        assert!(c.rule("rule_3").is_none());
        assert!(c.rule("rule_0").is_none());
        assert!(c.rule("default").is_none());
    }

    #[test]
    fn classifier_credentials_stay_in_their_namespace() {
        let ok = [
            "keychain:quark/classifier",
            "keychain:quark/classifier/work",
        ];
        for c in ok {
            assert!(classifier_credential_error(c, false).is_none(), "{c}");
            assert!(classifier_credential_error(c, true).is_none(), "{c}");
        }
        // Quark's other names, look-alikes and case or path tricks: refused
        // on both platforms.
        for c in [
            "keychain:quark/accounts/default-kiro",
            "keychain:quark/projects/p1/github-token",
            "keychain:quark/projects/p1/secrets/sec_a00001",
            "keychain:quark/hosts/claude-token",
            "keychain:quark",
            "keychain:quark/classifier-x",
            "keychain:quark/classifier/../accounts/x",
            "keychain:quark/classifier/binding",
            "keychain:quark/classifier/work/binding",
            "keychain:quark/classifier/",
            "keychain:quark//classifier",
            "keychain:Quark/classifier",
            "keychain:quark/Classifer",
            "keychain:QUARK/accounts/x",
            "keychain:quark/classifier/ my key",
        ] {
            assert!(classifier_credential_error(c, false).is_some(), "{c}");
            assert!(classifier_credential_error(c, true).is_some(), "{c}");
        }
        // A user-made service keeps working on macOS only.
        assert!(classifier_credential_error("keychain:ai.typesafe_key@work-1", true).is_none());
        assert!(classifier_credential_error("keychain:ai.typesafe_key@work-1", false).is_some());
        assert!(classifier_credential_error("keychain:quarkx/key", true).is_none());
        // Shape errors never echo an inline key.
        for bad in ["sk-live-abc123", "keychain:", "keychain:/x"] {
            let e = classifier_credential_error(bad, false).unwrap();
            assert!(e.contains("never an inline key"), "{bad}: {e}");
            assert!(!e.contains("sk-live"), "{e}");
        }
        // A saved key and its binding are one value.
        let stored =
            encode_classifier_key("system1", "https://api.typesafe.ai/v1/systemone", "k|ey");
        assert_eq!(
            decode_classifier_key(&stored),
            Some(("system1", "https://api.typesafe.ai/v1/systemone", "k|ey"))
        );
        assert_eq!(decode_classifier_key("sk-plain"), None);
        assert_eq!(
            decode_classifier_key("quark-classifier-key-v1|system1"),
            None
        );
    }

    #[test]
    fn refuses_bad_files() {
        assert!(DispatchConfig::parse(r#"{"rules":[{"when":"x","use":[]}]}"#).is_err());
        assert!(DispatchConfig::parse(r#"{"classifier":{"api_key":"k"}}"#).is_err());
        assert!(DispatchConfig::parse(r#"{"classifier":{"credential":"sk-1"}}"#).is_err());
        // A forbidden namespace loads at runtime (the read refuses it and
        // on_failure decides) but is refused when being written.
        let forbidden = r#"{"classifier":{"provider":"system1","model":"m","credential":"keychain:quark/accounts/x"}}"#;
        assert!(DispatchConfig::parse(forbidden).is_ok());
        assert!(DispatchConfig::parse_for_save(forbidden).is_err());
        let ok = r#"{"classifier":{"provider":"system1","model":"m","credential":"keychain:quark/classifier"}}"#;
        assert!(DispatchConfig::parse(ok).is_ok());
        assert!(DispatchConfig::parse_for_save(ok).is_ok());
        assert!(DispatchConfig::parse(r#"{"classifier":{"confidence_floor":2}}"#).is_err());
    }

    #[test]
    fn classifier_gate() {
        let none = DispatchConfig::default();
        assert!(!ClassifierSettings::from_config(&none, false).on);
        assert!(ClassifierSettings::from_config(&none, true).on);
        let off = DispatchConfig::parse(r#"{"classifier":{"provider":"none"}}"#).unwrap();
        assert!(!ClassifierSettings::from_config(&off, true).on);
        let on = DispatchConfig::parse(
            r#"{"classifier":{"provider":"system1","confidence_floor":0.8,"on_failure":"default"}}"#,
        )
        .unwrap();
        let s = ClassifierSettings::from_config(&on, false);
        assert!(s.on);
        assert_eq!(s.confidence_floor, 0.8);
        assert_eq!(s.on_failure, OnFailure::Default);
        assert_eq!(s.model, DEFAULT_CLASSIFIER_MODEL);
        assert_eq!(s.provider, SYSTEM1);
        assert_eq!(s.url, "https://api.typesafe.ai/v1/systemone");
    }

    #[test]
    fn ollama_classifier() {
        let local =
            DispatchConfig::parse(r#"{"classifier":{"provider":"ollama","model":"d1"}}"#).unwrap();
        let s = ClassifierSettings::from_config(&local, false);
        assert!(s.on);
        assert_eq!(s.provider, OLLAMA);
        assert_eq!(s.model, "d1");
        assert_eq!(s.url, "http://localhost:11434/v1/systemone");
        for url in [
            "http://mac.lan:11434",
            "http://mac.lan:11434/",
            "http://mac.lan:11434/v1/systemone",
        ] {
            let c = DispatchConfig::parse(&format!(
                r#"{{"classifier":{{"provider":"ollama","model":"d1","url":"{url}"}}}}"#
            ))
            .unwrap();
            let s = ClassifierSettings::from_config(&c, false);
            assert_eq!(s.url, "http://mac.lan:11434/v1/systemone", "{url}");
        }
        assert!(
            DispatchConfig::parse(r#"{"classifier":{"provider":"ollama","url":"mac.lan"}}"#)
                .is_err()
        );
        assert!(DispatchConfig::parse(r#"{"classifier":{"provider":"llama"}}"#).is_err());
    }
}
