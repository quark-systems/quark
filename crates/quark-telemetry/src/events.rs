//! Every event Quark sends, built only from typed values. A new event or
//! property goes here and in `docs/configuration/telemetry.md` in the same change.

use quark_systems::TelemetryLevel;
use serde_json::{Map, Value};

use crate::props;

/// One event, ready to capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub(crate) name: &'static str,
    /// The lowest level that sends it.
    pub(crate) level: TelemetryLevel,
    pub(crate) properties: Map<String, Value>,
    /// Sent under this id instead of the install's (a Quark Cloud user).
    pub(crate) distinct_id: Option<String>,
}

impl Event {
    fn usage(name: &'static str, properties: Map<String, Value>) -> Self {
        Self {
            name,
            level: TelemetryLevel::Usage,
            properties,
            distinct_id: None,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn properties(&self) -> &Map<String, Value> {
        &self.properties
    }

    /// Sends the event as a Quark Cloud user, grouped under their org.
    pub fn for_cloud_user(mut self, user_id: &str, org_id: Option<&str>) -> Self {
        self.distinct_id = Some(user_id.to_owned());
        if let Some(org) = org_id {
            self.properties
                .insert("$groups".into(), serde_json::json!({ "org": org }));
        }
        self
    }
}

/// quarkd started.
pub fn daemon_started() -> Event {
    Event::usage("daemon_started", props([]))
}

/// The telemetry level changed. Sent at the new level, so turning
/// telemetry off sends nothing.
pub fn telemetry_level_changed(from: TelemetryLevel, to: TelemetryLevel) -> Event {
    Event::usage(
        "telemetry_level_changed",
        props([("from", from.as_str().into()), ("to", to.as_str().into())]),
    )
}

/// One model's share of one agent turn, as PostHog LLM analytics'
/// `$ai_generation`. Metadata only: no prompt or output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Generation<'a> {
    /// The task's id, or `coordinator:<project id>` for a coordinator.
    pub trace_id: &'a str,
    pub project_id: &'a str,
    /// The turn's id within its log, so one turn's models group together.
    pub turn_id: &'a str,
    /// `worker` or `coordinator`.
    pub agent: &'a str,
    /// The harness's session-log format (`claude`, `codex`, `pi`, `kiro`,
    /// `bob`, `antigravity`).
    pub harness: &'a str,
    pub model: &'a str,
    /// Input tokens not read from or written to the prompt cache.
    pub input_fresh: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub calls: u32,
    /// What it cost in US dollars, when known.
    pub cost_usd: Option<f64>,
    pub credits: Option<f64>,
    pub credit_unit: Option<&'a str>,
    pub context_percent: Option<f64>,
    /// When the turn started (RFC 3339), as the log says.
    pub started_at: Option<&'a str>,
}

/// The model's maker, from its name, else the harness.
pub fn provider(model: &str, harness: &str) -> String {
    let m = model.to_ascii_lowercase();
    let has = |k: &str| m.contains(k);
    let p = if has("claude") || has("anthropic") {
        "anthropic"
    } else if has("gpt")
        || has("codex")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || has("openai")
    {
        "openai"
    } else if has("gemini") || has("gemma") {
        "google"
    } else if has("grok") {
        "xai"
    } else if has("kimi") || has("moonshot") {
        "moonshot"
    } else if has("llama") || has("muse") {
        "meta"
    } else if has("mistral") || has("codestral") || has("devstral") {
        "mistral"
    } else if has("qwen") {
        "alibaba"
    } else if has("deepseek") {
        "deepseek"
    } else {
        match harness {
            "kiro" => "aws",
            "bob" => "ibm",
            "" => "unknown",
            h => h,
        }
    };
    p.to_owned()
}

/// `$ai_generation` for one model's share of a turn.
pub fn ai_generation(g: &Generation<'_>) -> Event {
    let opt_f = |v: Option<f64>| v.map(Value::from).unwrap_or(Value::Null);
    Event::usage(
        "$ai_generation",
        props([
            ("$ai_trace_id", g.trace_id.into()),
            ("$ai_session_id", g.project_id.into()),
            (
                "$ai_span_id",
                format!("{}:{}:{}", g.trace_id, g.turn_id, g.model).into(),
            ),
            ("$ai_span_name", g.agent.into()),
            (
                "$ai_model",
                if g.model.is_empty() {
                    Value::Null
                } else {
                    g.model.into()
                },
            ),
            ("$ai_provider", provider(g.model, g.harness).into()),
            ("$ai_input_tokens", g.input_fresh.into()),
            ("$ai_output_tokens", g.output.into()),
            ("$ai_cache_read_input_tokens", g.cache_read.into()),
            ("$ai_cache_creation_input_tokens", g.cache_write.into()),
            ("$ai_total_cost_usd", opt_f(g.cost_usd)),
            ("harness", g.harness.into()),
            ("agent", g.agent.into()),
            ("calls", g.calls.into()),
            ("credits", opt_f(g.credits)),
            (
                "credit_unit",
                g.credit_unit.map(Value::from).unwrap_or(Value::Null),
            ),
            ("context_percent", opt_f(g.context_percent)),
            (
                "turn_started_at",
                g.started_at.map(Value::from).unwrap_or(Value::Null),
            ),
        ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generations_carry_tokens_and_cost_but_no_content() {
        let e = ai_generation(&Generation {
            trace_id: "tsk_1",
            project_id: "prj_1",
            turn_id: "t9",
            agent: "worker",
            harness: "claude",
            model: "claude-opus-5-5",
            input_fresh: 100,
            output: 50,
            cache_read: 1000,
            cache_write: 10,
            calls: 2,
            cost_usd: Some(0.25),
            ..Default::default()
        });
        assert_eq!(e.name(), "$ai_generation");
        assert_eq!(e.level, TelemetryLevel::Usage);
        let p = e.properties();
        assert_eq!(p["$ai_provider"], "anthropic");
        assert_eq!(p["$ai_input_tokens"], 100);
        assert_eq!(p["$ai_cache_read_input_tokens"], 1000);
        assert_eq!(p["$ai_total_cost_usd"], 0.25);
        assert_eq!(p["$ai_span_id"], "tsk_1:t9:claude-opus-5-5");
        for k in [
            "$ai_input",
            "$ai_output_choices",
            "credits",
            "turn_started_at",
        ] {
            assert!(!p.contains_key(k), "{k}");
        }
    }

    #[test]
    fn providers_come_from_the_model_then_the_harness() {
        assert_eq!(provider("gpt-5-codex", "codex"), "openai");
        assert_eq!(provider("gemini-3-pro", "antigravity"), "google");
        assert_eq!(provider("", "kiro"), "aws");
        assert_eq!(provider("premium-ide", "bob"), "ibm");
    }

    #[test]
    fn cloud_users_send_under_their_id_and_org() {
        let e = daemon_started().for_cloud_user("usr_1", Some("org_1"));
        assert_eq!(e.distinct_id.as_deref(), Some("usr_1"));
        assert_eq!(e.properties["$groups"]["org"], "org_1");
    }
}
