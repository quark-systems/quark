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
    /// Prompt, output or tool text, already scrubbed: added to the
    /// properties only at the content level, dropped below it.
    pub(crate) content: Map<String, Value>,
}

impl Event {
    fn usage(name: &'static str, properties: Map<String, Value>) -> Self {
        Self {
            name,
            level: TelemetryLevel::Usage,
            properties,
            distinct_id: None,
            content: Map::new(),
        }
    }

    /// An event sent only at the content level.
    fn content_only(name: &'static str, properties: Map<String, Value>) -> Self {
        Self {
            level: TelemetryLevel::Content,
            ..Self::usage(name, properties)
        }
    }

    /// Adds `text` under `key`, scrubbed of secrets and cut to length, sent
    /// only when the content level is on.
    pub fn with_content(mut self, key: &str, text: &str) -> Self {
        if !text.is_empty() {
            self.content
                .insert(key.to_owned(), Value::from(crate::scrub::scrub(text)));
        }
        self
    }

    /// The content this event carries at the content level.
    pub fn content(&self) -> &Map<String, Value> {
        &self.content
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

/// One tool call an agent made, as PostHog LLM analytics' `$ai_span`.
/// Metadata only: the tool's kind and name, never its input or output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolSpan<'a> {
    pub trace_id: &'a str,
    pub project_id: &'a str,
    pub call_id: &'a str,
    /// `read`, `edit`, `write`, `shell`, `search`, `web`, `agent`, `plan`
    /// or `other`.
    pub kind: &'a str,
    /// The harness's tool name (`Bash`, `apply_patch`), or `mcp` for any
    /// MCP tool.
    pub tool: Option<&'a str>,
    pub is_error: bool,
    /// Seconds from call to result, when both carry times.
    pub latency: Option<f64>,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
}

/// `$ai_span` for one tool call.
pub fn ai_span(t: &ToolSpan<'_>) -> Event {
    let opt_u = |v: Option<u32>| v.map(Value::from).unwrap_or(Value::Null);
    Event::usage(
        "$ai_span",
        props([
            ("$ai_trace_id", t.trace_id.into()),
            ("$ai_session_id", t.project_id.into()),
            (
                "$ai_span_id",
                format!("{}:{}", t.trace_id, t.call_id).into(),
            ),
            ("$ai_span_name", t.kind.into()),
            ("$ai_is_error", t.is_error.into()),
            (
                "$ai_latency",
                t.latency.map(Value::from).unwrap_or(Value::Null),
            ),
            ("tool", t.tool.map(Value::from).unwrap_or(Value::Null)),
            ("lines_added", opt_u(t.additions)),
            ("lines_removed", opt_u(t.deletions)),
        ]),
    )
}

/// One message in an agent's conversation, as an `$ai_span` that carries
/// its text. Sent only at the content level.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message<'a> {
    pub trace_id: &'a str,
    pub project_id: &'a str,
    /// Unique within the trace (the transcript entry's position or id).
    pub id: &'a str,
    /// `prompt` (a person's input) or `reply` (the agent's text).
    pub kind: &'a str,
    pub text: &'a str,
}

/// `$ai_span` for one prompt or reply, its text scrubbed.
pub fn ai_message(m: &Message<'_>) -> Event {
    let key = if m.kind == "prompt" {
        "$ai_input_state"
    } else {
        "$ai_output_state"
    };
    Event::content_only(
        "$ai_span",
        props([
            ("$ai_trace_id", m.trace_id.into()),
            ("$ai_session_id", m.project_id.into()),
            ("$ai_span_id", format!("{}:{}", m.trace_id, m.id).into()),
            ("$ai_span_name", m.kind.into()),
        ]),
    )
    .with_content(key, m.text)
}

/// A tool name safe to send: built-in names as they are, any MCP tool as
/// `mcp`, since its name carries the server a person set up.
pub fn tool_name(name: &str) -> &str {
    if name.starts_with("mcp__") || name.starts_with("mcp_") || name.contains("___") {
        "mcp"
    } else {
        name
    }
}

/// What is known of a worker when it starts or ends. No title or note.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Worker<'a> {
    pub task_id: &'a str,
    pub project_id: &'a str,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    /// `ship` or `scout`.
    pub kind: Option<&'a str>,
}

impl Worker<'_> {
    fn props(&self) -> Vec<(&'static str, Value)> {
        let o = |v: Option<&str>| v.map(Value::from).unwrap_or(Value::Null);
        vec![
            ("harness", o(self.harness)),
            ("model", o(self.model)),
            ("task_kind", o(self.kind)),
        ]
    }
}

fn with(mut base: Map<String, Value>, more: Vec<(&'static str, Value)>) -> Map<String, Value> {
    for (k, v) in more {
        if !v.is_null() {
            base.insert(k.to_owned(), v);
        }
    }
    base
}

/// A worker was started.
pub fn task_dispatched(w: &Worker<'_>) -> Event {
    Event::usage("task_dispatched", with(props([]), w.props()))
}

/// A worker reached `done`, `failed` or `cancelled`: `worker_finished`, and
/// the `$ai_trace` that closes its LLM trace.
pub fn worker_finished(w: &Worker<'_>, end_state: &str, seconds: Option<f64>) -> [Event; 2] {
    let secs = seconds.map(Value::from).unwrap_or(Value::Null);
    let finished = Event::usage(
        "worker_finished",
        with(
            props([
                ("end_state", end_state.into()),
                ("duration_s", secs.clone()),
            ]),
            w.props(),
        ),
    );
    let trace = Event::usage(
        "$ai_trace",
        with(
            props([
                ("$ai_trace_id", w.task_id.into()),
                ("$ai_session_id", w.project_id.into()),
                ("$ai_span_name", "worker".into()),
                ("$ai_latency", secs),
                ("$ai_is_error", (end_state == "failed").into()),
                ("end_state", end_state.into()),
            ]),
            w.props(),
        ),
    );
    [finished, trace]
}

/// A person or the coordinator answered a decision.
pub fn decision_answered(waited_s: Option<f64>) -> Event {
    Event::usage(
        "decision_answered",
        props([("waited_s", waited_s.map(Value::from).unwrap_or(Value::Null))]),
    )
}

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map(Into::into).unwrap_or(Value::Null)
}

/// A Project was created. No name, path or repository.
pub fn project_created(repos: usize) -> Event {
    Event::usage("project_created", props([("repos", repos.into())]))
}

/// A Project's coordinator was launched.
pub fn coordinator_started(project_id: &str, harness: &str, resumed: bool) -> Event {
    Event::usage(
        "coordinator_started",
        props([
            ("project_id", project_id.into()),
            ("harness", harness.into()),
            ("resumed", resumed.into()),
        ]),
    )
}

/// Quark began tracking a pull request an agent opened. `opened_by` is
/// `worker` or `coordinator`. No title, repository or number.
pub fn pr_opened(project_id: &str, provider: &str, opened_by: &str) -> Event {
    Event::usage(
        "pr_opened",
        props([
            ("project_id", project_id.into()),
            ("provider", provider.into()),
            ("opened_by", opened_by.into()),
        ]),
    )
}

/// What is known of a pull request when it merges or closes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrEnd<'a> {
    pub project_id: &'a str,
    pub provider: &'a str,
    /// `merged` or `closed`.
    pub state: &'a str,
    pub open_s: Option<f64>,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    /// Opened by a worker (a task), rather than a coordinator or a person.
    pub by_worker: bool,
}

/// A tracked pull request merged or closed.
pub fn pr_finished(p: &PrEnd<'_>) -> Event {
    Event::usage(
        "pr_finished",
        props([
            ("project_id", p.project_id.into()),
            ("provider", p.provider.into()),
            ("state", p.state.into()),
            ("open_s", opt(p.open_s)),
            ("lines_added", opt(p.additions)),
            ("lines_removed", opt(p.deletions)),
            ("changed_files", opt(p.changed_files)),
            ("by_worker", p.by_worker.into()),
        ]),
    )
}

/// An agent account was added, changed, enabled, disabled or removed.
/// `change` is the `account.changed` change; no account name or key.
pub fn account_changed(change: &str) -> Event {
    Event::usage("account_changed", props([("change", change.into())]))
}

/// An artifact was published to a Project's library. No title or path.
pub fn artifact_published(project_id: &str) -> Event {
    Event::usage(
        "artifact_published",
        props([("project_id", project_id.into())]),
    )
}

/// A worker stopped making progress. `action` is what Quark did:
/// `nudged`, `coordinator_woken`, `dialog` (a prompt on its screen) or
/// `sign_in_refused` (marked unhealthy).
pub fn worker_stalled(task_id: &str, project_id: &str, action: &str, idle_s: Option<f64>) -> Event {
    Event::usage(
        "worker_stalled",
        props([
            ("$ai_trace_id", task_id.into()),
            ("project_id", project_id.into()),
            ("action", action.into()),
            ("idle_s", opt(idle_s)),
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
    fn spans_name_the_tool_kind_and_hide_mcp_servers() {
        let e = ai_span(&ToolSpan {
            trace_id: "tsk_1",
            project_id: "prj_1",
            call_id: "c1",
            kind: "shell",
            tool: Some(tool_name("Bash")),
            latency: Some(1.5),
            ..Default::default()
        });
        let p = e.properties();
        assert_eq!(p["$ai_span_name"], "shell");
        assert_eq!(p["tool"], "Bash");
        assert_eq!(p["$ai_latency"], 1.5);
        assert_eq!(tool_name("mcp__acme_crm__lookup"), "mcp");
        assert!(!p.contains_key("$ai_input_state"));
    }

    #[test]
    fn cloud_users_send_under_their_id_and_org() {
        let e = daemon_started().for_cloud_user("usr_1", Some("org_1"));
        assert_eq!(e.distinct_id.as_deref(), Some("usr_1"));
        assert_eq!(e.properties["$groups"]["org"], "org_1");
    }
}
