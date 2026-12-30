//! The MCP tool set a worker calls: `report`, `ask`, `learned`,
//! `pull_request`, `done`.
//!
//! [`McpServer::handle`] answers one JSON-RPC message for one worker and is
//! transport-free; [`crate::http`] serves it as MCP streamable HTTP (JSON
//! responses only, no server-sent stream, since the server never initiates).

use std::sync::Arc;

use quark_core::worker::{Transport, WorkerMessage, WorkerProtocol};
use quark_core::CoreError;
use serde_json::{json, Value};

use crate::artifacts::{ArtifactRequest, ArtifactSource};
use crate::recorder::{Access, Recorder, WorkerIdentity};

/// Protocol versions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC error codes.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
}

const INSTRUCTIONS: &str = "Tell the coordinator about your work with these tools \
instead of writing status into chat. Use `report` when your state changes \
(working, blocked, paused), `ask` for a question only a person can answer, \
`learned` for a durable fact worth keeping in Project memory, `pull_request` as soon as \
you open a pull request or start working on an existing one, and `done` once the \
deliverable is ready. If you opened more than one pull request, such as a stack, list \
every one in `done`'s `pull_requests`, the bottom one first. Work you leave undone (a bug you found, a follow-up, a \
cleanup) is not a `learned` fact: list it under `Follow-ups:` in your `done` \
summary and the coordinator files it as an issue. `recall` reads what the Project has learned (its memory); \
it is separate from any Beads database the repo keeps, which you use as the \
repo's own instructions say. `artifact` publishes a file or text to the Project's library when the \
output is easier to look at than to read (a plan, a review, a comparison, a report, a page, a \
screenshot); publish again with the same slug to update it; `artifacts` and \
`read_artifact` list and read what is there. If a call says this worker was \
replaced, stop.";

/// Serves the worker tools over JSON-RPC.
#[derive(Clone)]
pub struct McpServer {
    recorder: Arc<Recorder>,
}

impl McpServer {
    pub fn new(recorder: Arc<Recorder>) -> Self {
        Self { recorder }
    }

    /// Answers one JSON-RPC message from `who`. Returns `None` for a
    /// notification, which gets no response.
    pub async fn handle(&self, who: &WorkerIdentity, message: Value) -> Option<Value> {
        let Some(obj) = message.as_object() else {
            return Some(error(
                Value::Null,
                codes::INVALID_REQUEST,
                "expected one JSON-RPC object",
            ));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response from the client; this server sends no requests.
            return id.map(|id| error(id, codes::INVALID_REQUEST, "missing method"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let id = id?; // Notifications (`notifications/initialized`, ...) need no answer.
        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools_for(who) })),
            "tools/call" => self.call(who, &params).await,
            other => Err((codes::METHOD_NOT_FOUND, format!("unknown method {other}"))),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => error(id, code, &msg),
        })
    }

    async fn call(&self, who: &WorkerIdentity, params: &Value) -> Result<Value, (i64, String)> {
        if let Err(e) = self.recorder.authorize(who, Access::Report).await {
            return Ok(tool_result(true, &e.to_string()));
        }
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or((codes::INVALID_PARAMS, "missing tool name".to_string()))?;
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        if name == "recall" {
            return self.recall(who, &args).await;
        }
        if ["artifact", "artifacts", "read_artifact", "resolve_comment"].contains(&name) {
            return self.library(name, who, &args).await;
        }
        let message = match tool_message(name, &args) {
            Ok(m) => m,
            Err(ToolError::Unknown) => {
                return Err((codes::INVALID_PARAMS, format!("unknown tool {name}")))
            }
            Err(ToolError::Arguments(msg)) => return Ok(tool_result(true, &msg)),
        };
        match self
            .recorder
            .receive(who.envelope(Transport::Mcp, message))
            .await
        {
            Ok(_) => Ok(tool_result(false, "Recorded.")),
            Err(CoreError::Backend(msg)) => Err((
                codes::INTERNAL_ERROR,
                format!("not recorded, try again: {msg}"),
            )),
            Err(e) => Ok(tool_result(true, &e.to_string())),
        }
    }
}

impl McpServer {
    /// The Project's memories, read only. The answer records a
    /// `memory.read` event, never a worker message.
    async fn recall(&self, who: &WorkerIdentity, args: &Value) -> Result<Value, (i64, String)> {
        let arg = |field: &str| {
            args.get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        match self
            .recorder
            .recall(who, "mcp", arg("key"), arg("query"))
            .await
        {
            Ok(text) => Ok(tool_result(false, &text)),
            Err(CoreError::Backend(msg)) => Err((
                codes::INTERNAL_ERROR,
                format!("could not read the Project's memory, try again: {msg}"),
            )),
            Err(e) => Ok(tool_result(true, &e.to_string())),
        }
    }
}

impl McpServer {
    /// The library tools. Nothing is recorded as a worker message: the
    /// library emits its own events.
    async fn library(
        &self,
        name: &str,
        who: &WorkerIdentity,
        args: &Value,
    ) -> Result<Value, (i64, String)> {
        let arg = |field: &str| {
            args.get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let missing = |what: &str| Ok(tool_result(true, what));
        let answer = match name {
            "artifact" => {
                let source =
                    match (arg("path"), args.get("content").and_then(Value::as_str)) {
                        (Some(path), _) => ArtifactSource::Path(path),
                        (None, Some(content)) => match arg("name") {
                            Some(name) => ArtifactSource::Text {
                                name,
                                content: content.to_string(),
                            },
                            None => return missing(
                                "`name` is required with `content`: its file name, such as plan.md",
                            ),
                        },
                        (None, None) => {
                            return missing(
                                "give `path`, a file relative to your working directory, or \
                             `content` with `name`",
                            )
                        }
                    };
                let req = ArtifactRequest {
                    source,
                    title: arg("title"),
                    kind: arg("kind"),
                    slug: arg("slug"),
                    note: arg("note"),
                    summary: arg("summary"),
                };
                self.recorder.artifact(who, req).await
            }
            "artifacts" => self.recorder.artifacts(who, arg("q"), arg("kind")).await,
            "read_artifact" => {
                let Some(id) = arg("id") else {
                    return missing("`id` is required: the artifact's slug or id");
                };
                let version = args.get("version").and_then(Value::as_i64);
                self.recorder.read_artifact(who, &id, version).await
            }
            _ => {
                let Some(id) = arg("id") else {
                    return missing("`id` is required: the comment id (cmt_…) from the message");
                };
                self.recorder.resolve_comment(who, &id, arg("note")).await
            }
        };
        match answer {
            Ok(text) => Ok(tool_result(false, &text)),
            Err(CoreError::Backend(msg)) => Err((
                codes::INTERNAL_ERROR,
                format!("{name} failed, try again: {msg}"),
            )),
            Err(e) => Ok(tool_result(true, &e.to_string())),
        }
    }
}

enum ToolError {
    Unknown,
    Arguments(String),
}

/// Builds the message a tool call carries.
fn tool_message(name: &str, args: &Value) -> Result<WorkerMessage, ToolError> {
    let text = |field: &str| -> Result<String, ToolError> {
        match args.get(field) {
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
            _ => Err(ToolError::Arguments(format!(
                "`{field}` is required and must be non-empty text"
            ))),
        }
    };
    let optional = |field: &str| -> Option<String> {
        args.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Ok(match name {
        "report" => WorkerMessage::Report {
            state: text("state")?,
            note: optional("note").unwrap_or_default(),
            key: None,
            pull_requests: Vec::new(),
        },
        "pull_request" => {
            let url = text("url")?;
            let prs = crate::file::pull_requests_named(&url, None);
            if prs.is_empty() {
                return Err(ToolError::Arguments(
                    "`url` must be a pull request's URL, such as https://github.com/o/r/pull/12"
                        .into(),
                ));
            }
            WorkerMessage::PullRequest {
                note: optional("note").unwrap_or_else(|| format!("pull request {}", prs[0])),
                pull_requests: prs,
            }
        }
        "ask" => WorkerMessage::Ask {
            key: optional("key").unwrap_or_else(|| "default".into()),
            question: text("question")?,
        },
        "learned" => WorkerMessage::Learned {
            fact: text("fact")?,
        },
        "done" => {
            let mut prs: Vec<String> = Vec::new();
            let listed = args
                .get("pull_requests")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            for pr in optional("pull_request").into_iter().chain(listed) {
                if !prs.contains(&pr) {
                    prs.push(pr);
                }
            }
            let mut prs = prs.into_iter();
            WorkerMessage::Done {
                summary: text("summary")?,
                pull_request: prs.next(),
                more_pull_requests: prs.collect(),
            }
        }
        "review" => WorkerMessage::Review {
            summary: text("summary")?,
            findings: match args.get("findings") {
                None | Some(Value::Null) => Vec::new(),
                Some(f) => serde_json::from_value(f.clone())
                    .map_err(|e| ToolError::Arguments(format!("`findings`: {e}")))?,
            },
            features: match args.get("features") {
                None | Some(Value::Null) => Vec::new(),
                Some(f) => serde_json::from_value(f.clone())
                    .map_err(|e| ToolError::Arguments(format!("`features`: {e}")))?,
            },
        },
        _ => return Err(ToolError::Unknown),
    })
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|v| PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "quark", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

/// The tools `who` is offered: a review task reports a review, and nothing
/// that is another worker's to say.
fn tools_for(who: &WorkerIdentity) -> Value {
    if !who.task.is_review() {
        return tools();
    }
    let recall = tools()
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == "recall").cloned());
    json!([review_tool(), recall])
}

fn review_tool() -> Value {
    json!({
        "name": "review",
        "description": "Report what you found, once, when you are done. Quark posts it on the pull request and sends what must be fixed to the change's author.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "summary": { "type": "string", "description": "Your judgment of the change in one to three sentences" },
                "findings": {
                    "type": "array",
                    "description": "What you found, most serious first; empty when there is nothing",
                    "items": {
                        "type": "object",
                        "properties": {
                            "severity": { "type": "string", "enum": ["blocking", "suggestion"], "description": "`blocking` when it must be fixed before the change merges" },
                            "path": { "type": "string", "description": "The file, relative to the repo's root" },
                            "line": { "type": "integer", "description": "The line in the file as the change leaves it" },
                            "message": { "type": "string", "description": "What is wrong, when it goes wrong, and what would fix it" }
                        },
                        "required": ["severity", "message"]
                    }
                },
                "features": {
                    "type": "array",
                    "description": "Only when you were asked to verify the running app: each feature you tried",
                    "items": {
                        "type": "object",
                        "properties": {
                            "feature": { "type": "string", "description": "Its name in the driver's feature map" },
                            "result": { "type": "string", "enum": ["passed", "failed", "skipped"], "description": "`skipped` when it could not be tried here" },
                            "note": { "type": "string", "description": "What you did and what came of it" },
                            "evidence": { "type": "array", "items": { "type": "string" }, "description": "Files in your worktree that show it" }
                        },
                        "required": ["feature", "result"]
                    }
                }
            },
            "required": ["summary"]
        }
    })
}

/// The tool definitions `tools/list` returns.
pub fn tools() -> Value {
    json!([
        {
            "name": "report",
            "description": "Report a change in your state. Use `working` when you start or resume, `blocked` when the coordinator must act before you can continue, `paused` for an external wait that will clear on its own (CI, a rate limit). Do not report routine progress.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": { "type": "string", "description": "working, blocked, paused, or another one-word state" },
                    "note": { "type": "string", "description": "One line on why, for the coordinator" }
                },
                "required": ["state"]
            }
        },
        {
            "name": "ask",
            "description": "Ask a question only a person can answer, such as a design choice. Keep working on anything the answer does not affect. Asking again with the same key replaces the question.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Short slug naming the decision, such as api-shape; defaults to `default`" },
                    "question": { "type": "string", "description": "The question with the options and your recommendation" }
                },
                "required": ["question"]
            }
        },
        {
            "name": "learned",
            "description": "Record a durable fact about the Project worth keeping for future workers, such as a build quirk. Not for task progress, and not for work still to do: a bug, follow-up, cleanup or unaddressed review comment goes under `Follow-ups:` in your `done` summary, where the coordinator files it as an issue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fact": { "type": "string", "description": "The fact, in one or two sentences" }
                },
                "required": ["fact"]
            }
        },
        {
            "name": "pull_request",
            "description": "Say which pull request this task owns, as soon as you open it or start working on an existing one (to fix, rebase or merge it). Quark tracks its checks, reviews and merge from then on. Call it once per pull request; `done` still names them all.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The pull request's URL, such as https://github.com/o/r/pull/12" },
                    "note": { "type": "string", "description": "One line on what it is, such as `opened, checks running` or `pushed the review fixes`" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "artifact",
            "description": "Publish to the Project's library, where the user opens it beside the conversation: a plan, a review of a change, a comparison, a report, a dashboard page, a diagram, a screenshot or a recording. Use it when the output is easier to look at than to read in chat. Give a file as `path`, or the text itself as `content` with `name`. To update one, publish again with the same `slug` (or title): it becomes a new version (within two minutes and with no `note`, it replaces your newest version instead). Never put secrets in one.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The file, relative to your working directory. It is copied now; later edits need another call." },
                    "content": { "type": "string", "description": "The text itself, when there is no file" },
                    "name": { "type": "string", "description": "With `content`: its file name, such as plan.md, compare.html, flow.mmd or rows.csv; the extension picks the kind" },
                    "title": { "type": "string", "description": "A few words naming it; defaults to its first heading or file name" },
                    "summary": { "type": "string", "description": "What it is, in one line" },
                    "kind": { "type": "string", "enum": ["doc", "page", "diagram", "image", "data", "file"], "description": "Defaults from the extension: .md doc, .html page (self-contained, no network), .svg/.mmd diagram, images, .csv data" },
                    "slug": { "type": "string", "description": "The artifact to add a version to, as an earlier answer named it" },
                    "note": { "type": "string", "description": "For a new version: what changed, in one line" }
                }
            }
        },
        {
            "name": "artifacts",
            "description": "The Project's library: each artifact's slug, title, kind, version, who made it and when. Read it before publishing, so an update goes to the same slug, and to find the plan or report your task builds on.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "q": { "type": "string", "description": "Words in the title, slug or summary" },
                    "kind": { "type": "string", "enum": ["doc", "page", "diagram", "image", "data", "file"] }
                }
            }
        },
        {
            "name": "read_artifact",
            "description": "One artifact's content as text, at its current version or an earlier one, with its versions' notes and open comments. Binary files (images, archives) show only their details.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The artifact's slug or id" },
                    "version": { "type": "integer", "description": "A version number; the current one when absent" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "resolve_comment",
            "description": "Mark a comment the user sent you about an artifact addressed, after you published the version that addresses it (or decided it needs no change). Say in `note` what you did; the user sees it on the comment.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The comment id (cmt_…) from the user's message" },
                    "note": { "type": "string", "description": "What you did about it, in one line" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "recall",
            "description": "Read the Project's memory: what earlier work in this Quark Project learned. With `key`, one memory's full text; with `query`, the memories closest to its words, best first; with neither, the list of keys. Read only. The repo's own Beads database, if it has one, is separate.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "A memory's key, as the list or the brief shows it" },
                    "query": { "type": "string", "description": "Words about what you want to know; each counts on its own, so name the things involved" }
                }
            }
        },
        {
            "name": "done",
            "description": "Say the deliverable is ready: a pull request, a ready branch or a written report.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "What changed and what a reviewer should know, then any work left undone under `Follow-ups:`, one line each" },
                    "pull_request": { "type": "string", "description": "The pull request URL, if there is one" },
                    "pull_requests": { "type": "array", "items": { "type": "string" }, "description": "Every pull request URL when you opened more than one, such as a stack: the bottom one (based on the default branch) first, then each one based on the one before" }
                },
                "required": ["summary"]
            }
        }
    ])
}

fn tool_result(is_error: bool, text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

/// A JSON-RPC error response.
pub fn error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::tests::setup;
    use quark_core::worker::WorkerEnvelope;
    use std::collections::BTreeMap;

    fn req(method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
    }

    #[tokio::test]
    async fn initialize_negotiates_a_version() {
        let (rec, _, _) = setup();
        let mcp = McpServer::new(rec);
        let who = WorkerIdentity::new("t1", "g2").with_token("tok-g2");
        let r = mcp
            .handle(
                &who,
                req("initialize", json!({ "protocolVersion": "2025-03-26" })),
            )
            .await
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "quark");
        let r = mcp
            .handle(
                &who,
                req("initialize", json!({ "protocolVersion": "1999-01-01" })),
            )
            .await
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
    }

    #[tokio::test]
    async fn notifications_get_no_answer() {
        let (rec, _, _) = setup();
        let mcp = McpServer::new(rec);
        let who = WorkerIdentity::new("t1", "g2").with_token("tok-g2");
        let n = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(mcp.handle(&who, n).await.is_none());
    }

    #[tokio::test]
    async fn lists_the_tools() {
        let (rec, _, _) = setup();
        let r = McpServer::new(rec)
            .handle(
                &WorkerIdentity::new("t1", "g2").with_token("tok-g2"),
                req("tools/list", json!({})),
            )
            .await
            .unwrap();
        let names: Vec<_> = r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "report",
                "ask",
                "learned",
                "pull_request",
                "artifact",
                "artifacts",
                "read_artifact",
                "resolve_comment",
                "recall",
                "done"
            ]
        );
    }

    #[tokio::test]
    async fn a_review_task_reports_a_review() {
        let (rec, log, tasks) = setup();
        tasks.bind(
            "review.t1.1",
            crate::recorder::Binding::live("p", "g1", None),
        );
        let mcp = McpServer::new(rec);
        let who = WorkerIdentity::new("review.t1.1", "g1");
        let r = mcp
            .handle(&who, req("tools/list", json!({})))
            .await
            .unwrap();
        let names: Vec<_> = r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["review", "recall"]);
        let call = |findings: Value| {
            let args = json!({ "summary": "One bug.", "findings": findings });
            req("tools/call", json!({ "name": "review", "arguments": args }))
        };
        let bad = mcp.handle(&who, call(json!([{ "severity": "bad", "message": "x" }])));
        assert_eq!(bad.await.unwrap()["result"]["isError"], true);
        let good = mcp.handle(
            &who,
            call(json!([{ "severity": "blocking", "path": "a.rs", "line": 3, "message": "x" }])),
        );
        assert_eq!(good.await.unwrap()["result"]["isError"], false);
        let events = quark_core::EventLog::read(&log, quark_core::Seq::ZERO, 10)
            .await
            .unwrap();
        let said: WorkerEnvelope = events[0].decode().unwrap();
        let WorkerMessage::Review { findings, .. } = said.message else {
            panic!("{said:?}")
        };
        assert_eq!((findings[0].line, findings.len()), (Some(3), 1));
    }

    #[test]
    fn an_artifact_may_be_text_with_no_path() {
        // A client that checks calls against the schema would otherwise refuse
        // `content` with `name`.
        let tools = tools();
        let artifact = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "artifact")
            .unwrap();
        assert!(artifact["inputSchema"].get("required").is_none());
    }

    #[tokio::test]
    async fn tool_calls_land_in_the_log() {
        let (rec, log, _) = setup();
        let mcp = McpServer::new(rec);
        let who = WorkerIdentity::new("t1", "g2").with_token("tok-g2");
        let calls = [
            json!({ "name": "report", "arguments": { "state": "blocked", "note": "need a token" } }),
            json!({ "name": "ask", "arguments": { "question": "REST or gRPC?" } }),
            json!({ "name": "learned", "arguments": { "fact": "run tests with --test-threads=1" } }),
            json!({ "name": "done", "arguments": { "summary": "added X", "pull_request": "https://github.com/o/r/pull/1" } }),
        ];
        for call in calls {
            let r = mcp.handle(&who, req("tools/call", call)).await.unwrap();
            assert_eq!(r["result"]["isError"], false, "{r}");
        }
        let messages: Vec<_> = log
            .events()
            .iter()
            .map(|e| e.decode::<WorkerEnvelope>().unwrap())
            .inspect(|e| assert_eq!(e.via, Transport::Mcp))
            .map(|e| e.message)
            .collect();
        assert_eq!(
            messages,
            [
                WorkerMessage::Report {
                    pull_requests: Vec::new(),
                    state: "blocked".into(),
                    note: "need a token".into(),
                    key: None,
                },
                WorkerMessage::Ask {
                    key: "default".into(),
                    question: "REST or gRPC?".into()
                },
                WorkerMessage::Learned {
                    fact: "run tests with --test-threads=1".into()
                },
                WorkerMessage::Done {
                    summary: "added X".into(),
                    pull_request: Some("https://github.com/o/r/pull/1".into()),
                    more_pull_requests: vec![],
                },
            ]
        );
    }

    #[tokio::test]
    async fn bad_arguments_and_old_workers_get_tool_errors() {
        let (rec, log, _) = setup();
        let mcp = McpServer::new(rec);
        let r = mcp
            .handle(
                &WorkerIdentity::new("t1", "g2").with_token("tok-g2"),
                req("tools/call", json!({ "name": "done", "arguments": {} })),
            )
            .await
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(log.events().is_empty());

        let r = mcp
            .handle(
                &WorkerIdentity::new("t1", "g1").with_token("tok-g1"),
                req(
                    "tools/call",
                    json!({ "name": "learned", "arguments": { "fact": "x" } }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("replaced"));
        assert_eq!(log.events().len(), 1);
        // Without its own token it is refused before recording.
        let r = mcp
            .handle(
                &WorkerIdentity::new("t1", "g1"),
                req(
                    "tools/call",
                    json!({ "name": "learned", "arguments": { "fact": "x" } }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(log.events().len(), 1);
    }

    #[tokio::test]
    async fn unknown_tools_and_methods_are_protocol_errors() {
        let (rec, _, _) = setup();
        let mcp = McpServer::new(rec);
        let who = WorkerIdentity::new("t1", "g2").with_token("tok-g2");
        let r = mcp
            .handle(&who, req("tools/call", json!({ "name": "deploy" })))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], codes::INVALID_PARAMS);
        let r = mcp
            .handle(&who, req("resources/list", json!({})))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], codes::METHOD_NOT_FOUND);
        let r = mcp.handle(&who, json!([1, 2])).await.unwrap();
        assert_eq!(r["error"]["code"], codes::INVALID_REQUEST);
    }

    struct Fixed(BTreeMap<String, String>);

    #[async_trait::async_trait]
    impl crate::memory::ProjectMemory for Fixed {
        async fn memories(
            &self,
            project: &quark_core::ProjectId,
        ) -> quark_core::Result<BTreeMap<String, String>> {
            assert_eq!(project.as_str(), "p");
            Ok(self.0.clone())
        }
    }

    struct Library(std::sync::Mutex<Vec<(String, String, crate::ArtifactRequest)>>);

    #[async_trait::async_trait]
    impl crate::ArtifactSink for Library {
        async fn publish(
            &self,
            project: &quark_core::ProjectId,
            task: &quark_core::TaskId,
            req: crate::ArtifactRequest,
        ) -> quark_core::Result<String> {
            if req.source == ArtifactSource::Path("missing.md".into()) {
                return Err(quark_core::CoreError::Invalid(
                    "missing.md: not found".into(),
                ));
            }
            self.0.lock().unwrap().push((
                project.as_str().to_string(),
                task.as_str().to_string(),
                req,
            ));
            Ok("Published doc \"Plan\" as plan version 1.".into())
        }

        async fn list(
            &self,
            _: &quark_core::ProjectId,
            _: &quark_core::TaskId,
            q: Option<String>,
            _: Option<String>,
        ) -> quark_core::Result<String> {
            Ok(format!("- plan, for {q:?}"))
        }

        async fn read(
            &self,
            _: &quark_core::ProjectId,
            _: &quark_core::TaskId,
            id: &str,
            version: Option<i64>,
        ) -> quark_core::Result<String> {
            Ok(format!("{id} at {version:?}"))
        }
    }

    #[tokio::test]
    async fn artifact_publishes_through_the_library_without_recording() {
        let (_, log, tasks) = setup();
        let library = Arc::new(Library(Default::default()));
        let rec = Arc::new(
            crate::Recorder::new(
                Arc::new(log.clone()),
                Arc::new(tasks),
                quark_core::HostId::from("h"),
            )
            .with_artifacts(library.clone()),
        );
        let mcp = McpServer::new(rec);
        let call = |who: &'static str, args: Value| {
            let mcp = mcp.clone();
            async move {
                mcp.handle(
                    &WorkerIdentity::new("t1", who).with_token("tok-g2"),
                    req(
                        "tools/call",
                        json!({ "name": "artifact", "arguments": args }),
                    ),
                )
                .await
                .unwrap()
            }
        };
        let r = call(
            "g2",
            json!({ "path": "docs/plan.md", "title": "Plan", "note": " " }),
        )
        .await;
        assert_eq!(r["result"]["isError"], false, "{r}");
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("plan version 1"));
        let got = library.0.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0.as_str(), got[0].1.as_str()), ("p", "t1"));
        assert_eq!(got[0].2.title.as_deref(), Some("Plan"));
        assert_eq!(got[0].2.note, None);
        // Text needs no file, only a name for it.
        let r = call("g2", json!({ "content": " # Notes\n", "name": "notes.md" })).await;
        assert_eq!(r["result"]["isError"], false, "{r}");
        assert_eq!(
            library.0.lock().unwrap().pop().unwrap().2.source,
            ArtifactSource::Text {
                name: "notes.md".into(),
                content: " # Notes\n".into()
            }
        );
        for (name, args, want) in [
            (
                "artifacts",
                json!({ "q": "plan" }),
                "- plan, for Some(\"plan\")",
            ),
            (
                "read_artifact",
                json!({ "id": "plan", "version": 2 }),
                "plan at Some(2)",
            ),
        ] {
            let r = mcp
                .handle(
                    &WorkerIdentity::new("t1", "g2").with_token("tok-g2"),
                    req("tools/call", json!({ "name": name, "arguments": args })),
                )
                .await
                .unwrap();
            assert_eq!(r["result"]["content"][0]["text"], want, "{r}");
        }
        // No path, a refused file, and a replaced worker are tool errors.
        for (who, args) in [
            ("g2", json!({})),
            ("g2", json!({ "content": "nameless" })),
            ("g2", json!({ "path": "missing.md" })),
            ("g1", json!({ "path": "docs/plan.md" })),
        ] {
            let r = call(who, args).await;
            assert_eq!(r["result"]["isError"], true, "{r}");
        }
        assert_eq!(library.0.lock().unwrap().len(), 1);
        assert!(log.events().is_empty());
    }

    #[tokio::test]
    async fn recall_reads_the_projects_memory_without_recording() {
        let (_, log, tasks) = setup();
        let rec = Arc::new(
            crate::Recorder::new(
                Arc::new(log.clone()),
                Arc::new(tasks),
                quark_core::HostId::from("h"),
            )
            .with_memory(Arc::new(Fixed(BTreeMap::from([(
                "gates".to_string(),
                "Run the gates on the committed head.".to_string(),
            )])))),
        );
        let mcp = McpServer::new(rec);
        let call = |who: &'static str, args: Value| {
            let mcp = mcp.clone();
            async move {
                mcp.handle(
                    &WorkerIdentity::new("t1", who).with_token("tok-g2"),
                    req("tools/call", json!({ "name": "recall", "arguments": args })),
                )
                .await
                .unwrap()
            }
        };
        let r = call("g2", json!({ "key": "gates" })).await;
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(
            r["result"]["content"][0]["text"],
            "Run the gates on the committed head."
        );
        let r = call("g2", json!({})).await;
        assert_eq!(
            r["result"]["content"][0]["text"],
            "- `gates`: Run the gates on the committed head.\n"
        );
        let r = call("g1", json!({ "key": "gates" })).await;
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unauthorized"));
        let kinds: Vec<_> = log
            .events()
            .iter()
            .map(|e| e.kind.as_str().to_string())
            .collect();
        assert_eq!(
            kinds,
            ["memory.read", "memory.read"],
            "a replaced worker reads nothing"
        );
    }
}
