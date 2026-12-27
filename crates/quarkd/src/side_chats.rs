//! Side chats: second conversations with a Project's coordinator that never
//! enter or interrupt the main one.
//!
//! Each side chat is its own harness session, run one turn at a time in
//! the harness's non-interactive mode (`claude -p`, `codex exec`,
//! `kiro-cli chat --no-interactive --v3`) and resumed by the harness's own
//! session id, in a directory of its own under `<home>/side-chats/`. Its
//! first turn is seeded, not forked: Project memory, the fleet, open
//! decisions, the coordinator's recent conversation and the anchor's
//! record. It reads and suggests only: its tools are read-only, and
//! anything it wants done comes back as a suggestion the person presses.
//!
//! It hands back to the coordinator through a brief ([`SideChats::draft_brief`],
//! [`SideChats::send_brief`]): Do this queues a coordinator message, For
//! context leaves an inbox note, Remember proposes a memory and Needs a
//! decision opens a decision. The coordinator sees a side chat only
//! through briefs, can ask it one question with `read_side_chat`
//! ([`SideChats::ask_for_coordinator`]), and reports what it did with
//! `side_chat_status` ([`SideChats::status`]), which shows on the
//! brief's trail.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quark_systems::{
    AgentConfig, AttachedBrief, BriefIntent, BriefState, DecisionBrief, DecisionOption,
    DecisionState, OutboxState, SendBrief, SideChat, SideChatAnchor, SideChatBrief, SideChatDetail,
    SideChatMessage, SideChatRole, SideChatSource, SideChatState, SideChatSuggestion,
    TranscriptRole, SIDE_CHAT_ACTIONS, SIDE_CHAT_ANCHORS,
};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

use crate::accounts::{Accounts, Holder};
use crate::harness::HarnessRegistry;
use crate::store::{BriefBody, MessageExtra, Store, StoreError, TranscriptSource};

/// Harnesses that can answer a side chat, in the order one is picked when
/// the coordinator's own cannot.
pub const HARNESSES: &[&str] = &["claude-code", "codex", "kiro"];
/// A side chat's title until its first answer names it.
pub const UNTITLED: &str = "New side chat";
/// The read-only tools a Kiro side chat may use without asking.
const KIRO_READ_TOOLS: &str = "read,grep,glob,web_search,web_fetch";
/// The Kiro agent a side chat runs as, from its own directory
/// (`<chat dir>/.kiro/agents/`), so `~/.kiro` is left alone.
pub const KIRO_AGENT: &str = "quark-side-chat";
const KIRO_AGENT_FILE: &str = ".kiro/agents/quark-side-chat.json";
/// Shell commands a side chat may run without asking: they read the
/// Project's repositories and pull requests and change nothing. Each is a
/// command prefix; anything else is refused, since a headless turn cannot
/// ask. [`SHELL_DENIED`] wins over these.
pub const SHELL_READS: &[&str] = &[
    "cd",
    "pwd",
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "grep",
    "egrep",
    "rg",
    "find",
    "tree",
    "stat",
    "file",
    "jq",
    "git log",
    "git show",
    "git diff",
    "git status",
    "git blame",
    "git grep",
    "git ls-files",
    "git ls-tree",
    "git rev-parse",
    "git cat-file",
    "git describe",
    "git shortlog",
    "gh pr view",
    "gh pr diff",
    "gh pr list",
    "gh pr checks",
    "gh pr status",
    "gh issue view",
    "gh issue list",
    "gh run view",
    "gh run list",
    "gh repo view",
    "gh release view",
    "gh release list",
];
/// Parts of a command that make an allowed read write or reach further:
/// file output (`--output`, redirects; Kiro's patterns cannot tell
/// `2>/dev/null` from `> file`, so every `>` is refused and the prompt says
/// so), a browser (`--web`), command substitution, `find` actions that run
/// or write (`-exec`, `-ok`, `-delete`, `-fprint`, `-fls`) and `rg --pre`,
/// which runs a program on each file.
pub const SHELL_DENIED: &[&str] = &[
    "*--output*",
    "*>*",
    "*--web*",
    "*$(*",
    "*`*",
    "* -exec*",
    "* -ok*",
    "* -delete*",
    "* -fprint*",
    "* -fls*",
    "*--pre *",
    "*--pre=*",
];
/// How long one answer may take.
const TURN_TIMEOUT: Duration = Duration::from_secs(300);
/// Longest question accepted, in bytes.
pub const MAX_TEXT: usize = 16 * 1024;
/// The coordinator's recent conversation in a seed: at most this many
/// messages, each cut to [`SEED_LINE`] characters.
const SEED_MESSAGES: usize = 12;
const SEED_LINE: usize = 600;
const META_OPEN: &str = "<quark-meta>";
const META_CLOSE: &str = "</quark-meta>";
const BRIEF_OPEN: &str = "<quark-brief>";
const BRIEF_CLOSE: &str = "</quark-brief>";

/// What every side chat turn is told, as its system prompt.
pub const SYSTEM: &str = "You are a side chat with the coordinator of a Quark Project: a second \
conversation the person opened to discuss something without interrupting the main coordinator. \
You never act. You read and advise only: never edit files, run commands that change anything, \
start or steer workers, answer decisions, merge, or send messages.\n\n\
Investigate before you answer: read files in the Project's workspace and its repositories, and run \
read-only commands there without asking: ls, cat, head, tail, wc, grep, rg, find, tree, jq; git log, \
show, diff, status, blame, grep, ls-files; gh pr view, diff, checks, list; gh issue view; gh run \
view. Your shell starts outside the workspace, so give paths in full or cd first, and run git \
inside a repository (cd <repo> && git log -5), never git -C. Run one simple command per call. \
Never add redirects such as 2>/dev/null or 2>&1, command substitution, or find -exec: they are \
refused. Use ls for a directory and your read tool for a file. When a command is refused, try a \
simpler allowed one instead; only after that fails too, say plainly what you could not check. \
Never guess at code you could have read.\n\n\
When something should be done, \
propose it as a suggestion; the person presses it. To get the main coordinator to act, suggest \
send_to_coordinator.\n\n\
Answer briefly and plainly. When a claim comes from something you read (a decision, worker, pull \
request, issue, artifact, memory, file or web page), cite it inline as [1], [2] by its place in \
your sources list.\n\n\
End every reply with exactly one line:\n\
<quark-meta>{\"title\":\"3 to 6 words naming this chat, in your first reply only\",\"sources\":[{\"kind\":\"decision|issue|worker|pull-request|artifact|memory|file|web\",\
\"id\":\"its id, path or URL\",\"title\":\"short title\",\"meta\":\"one fact, optional\"}],\
\"follow_ups\":[\"up to 3 short questions the person may ask next\"],\
\"suggestions\":[{\"action\":\"answer_decision|file_issue|remember|send_to_coordinator\",\
\"text\":\"the action in one sentence\",\"decision\":14,\"option\":\"option label\",\
\"title\":\"issue title\"}]}</quark-meta>\n\
Leave a list empty when there is nothing for it. Suggest only what the conversation supports.";

/// One turn for a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest {
    /// `claude-code`, `codex` or `kiro`.
    pub harness: String,
    pub bin: PathBuf,
    pub model: Option<String>,
    /// The chat's own directory.
    pub cwd: PathBuf,
    /// The Project's workspace, readable from the chat.
    pub workspace: Option<PathBuf>,
    pub prompt: String,
    /// The system prompt: [`SYSTEM`] for a side chat, another for a
    /// comment thread.
    pub system: String,
    /// The harness's id for the conversation, to resume it.
    pub session: Option<String>,
    pub env: Vec<(String, String)>,
}

/// A harness's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskReply {
    pub text: String,
    /// The harness's id for the conversation, when it says.
    pub session: Option<String>,
}

/// Runs one side chat turn.
#[async_trait]
pub trait Asker: Send + Sync {
    async fn ask(&self, req: AskRequest) -> Result<AskReply, String>;

    /// [`Asker::ask`], calling `on_text` with the answer so far as the
    /// harness writes it. Askers that cannot stream answer all at once.
    async fn ask_streaming(
        &self,
        req: AskRequest,
        on_text: &(dyn for<'t> Fn(&'t str) + Send + Sync),
    ) -> Result<AskReply, String> {
        let _ = on_text;
        self.ask(req).await
    }
}

/// Runs the harness's command line.
pub struct CliAsker;

/// The command for `req`, and what goes on its standard input.
pub fn command_line(req: &AskRequest) -> (Vec<String>, Option<String>) {
    let bin = req.bin.to_string_lossy().into_owned();
    match req.harness.as_str() {
        "codex" => {
            let mut argv = vec![
                bin,
                "exec".into(),
                "--json".into(),
                "--skip-git-repo-check".into(),
                "--sandbox".into(),
                "read-only".into(),
            ];
            if let Some(w) = &req.workspace {
                argv.extend(["--cd".into(), w.to_string_lossy().into_owned()]);
            }
            if let Some(m) = &req.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            let prompt = format!("{}\n\n{}", req.system, req.prompt);
            match &req.session {
                Some(s) => {
                    argv.extend(["resume".into(), s.clone(), req.prompt.clone()]);
                    (argv, None)
                }
                None => {
                    argv.push("-".into());
                    (argv, Some(prompt))
                }
            }
        }
        "kiro" => {
            let mut argv = vec![
                bin,
                "chat".into(),
                "--no-interactive".into(),
                // A headless run that names no engine uses V2 unless the
                // person's settings say otherwise, and V2 cannot load a V3
                // agent: "Mode 'quark-side-chat' not found".
                "--v3".into(),
                // Read-only shell commands come from the agent's rules
                // ([`kiro_agent`]), written into the chat's directory.
                "--agent".into(),
                KIRO_AGENT.into(),
                // Trusted tools read any path, the workspace included; a
                // V2 name trusts every V3 tool of its kind (Kiro 3.3+).
                format!("--trust-tools={KIRO_READ_TOOLS}"),
            ];
            if let Some(m) = &req.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            let prompt = if req.session.is_some() {
                argv.push("--resume".into());
                req.prompt.clone()
            } else {
                format!("{}\n\n{}", req.system, req.prompt)
            };
            argv.push(prompt);
            (argv, None)
        }
        _ => {
            let mut argv = vec![
                bin,
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
                // The flag beats a `defaultMode` in the person's settings
                // (bypassPermissions would allow every command).
                "--permission-mode".into(),
                "default".into(),
                "--append-system-prompt".into(),
                req.system.clone(),
            ];
            // One rule per argument: rules hold spaces (`Bash(git log:*)`).
            argv.push("--allowedTools".into());
            argv.extend(claude_allowed());
            argv.push("--disallowedTools".into());
            argv.extend(claude_denied());
            if let Some(m) = &req.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            if let Some(w) = &req.workspace {
                argv.extend(["--add-dir".into(), w.to_string_lossy().into_owned()]);
            }
            if let Some(s) = &req.session {
                argv.extend(["--resume".into(), s.clone()]);
            }
            (argv, Some(req.prompt.clone()))
        }
    }
}

/// Claude's `--allowedTools`: the read tools and [`SHELL_READS`].
fn claude_allowed() -> Vec<String> {
    let mut out = vec![
        "Read".to_string(),
        "Grep".into(),
        "Glob".into(),
        "LS".into(),
    ];
    out.extend(["WebSearch".into(), "WebFetch".into()]);
    out.extend(SHELL_READS.iter().map(|c| format!("Bash({c}:*)")));
    out
}

/// Claude's `--disallowedTools`: every writing tool and [`SHELL_DENIED`].
/// Deny rules win over allow rules and over any permission mode.
fn claude_denied() -> Vec<String> {
    let mut out: Vec<String> = ["Edit", "MultiEdit", "Write", "NotebookEdit", "Task"]
        .iter()
        .map(|t| t.to_string())
        .collect();
    out.extend(SHELL_DENIED.iter().map(|p| format!("Bash({p})")));
    out
}

/// The Kiro agent a side chat runs as ([`KIRO_AGENT`]): every tool, with
/// permission rules that allow reads and [`SHELL_READS`] and deny writing.
/// A headless turn treats anything unmatched as denied.
pub fn kiro_agent() -> serde_json::Value {
    let mut shell: Vec<String> = Vec::new();
    for c in SHELL_READS {
        shell.push(c.to_string());
        shell.push(format!("{c} *"));
    }
    serde_json::json!({
        "name": KIRO_AGENT,
        "description": "A Quark side chat: reads and advises only. Quark writes this file; edits here are replaced.",
        "tools": "*",
        "includeMcpJson": false,
        "permissions": { "rules": [
            { "capability": "fs_write", "effect": "deny" },
            { "capability": "subagent", "effect": "deny" },
            { "capability": "shell", "match": SHELL_DENIED, "effect": "deny" },
            { "capability": "fs_read", "effect": "allow" },
            { "capability": "web_search", "effect": "allow" },
            { "capability": "web_fetch", "effect": "allow" },
            { "capability": "shell", "match": shell, "effect": "allow" },
        ]},
    })
}

/// Write [`kiro_agent`] into the chat's directory `cwd`.
fn install_kiro_agent(cwd: &Path) -> std::io::Result<()> {
    let path = cwd.join(KIRO_AGENT_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&kiro_agent()).expect("json");
    if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    std::fs::write(path, text)
}

/// `s` without terminal escape sequences.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The answer in a harness's output.
pub fn parse_output(harness: &str, stdout: &str) -> Result<AskReply, String> {
    match harness {
        "codex" => {
            let mut session = None;
            let mut texts = Vec::new();
            let mut error = None;
            for line in stdout.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                match v["type"].as_str() {
                    Some("thread.started") => {
                        session = v["thread_id"].as_str().map(String::from);
                    }
                    Some("item.completed") if v["item"]["type"] == "agent_message" => {
                        if let Some(t) = v["item"]["text"].as_str() {
                            texts.push(t.to_string());
                        }
                    }
                    Some("turn.failed") | Some("error") => {
                        error = v["error"]["message"]
                            .as_str()
                            .or(v["message"].as_str())
                            .map(String::from);
                    }
                    _ => {}
                }
            }
            match texts.pop() {
                Some(text) => Ok(AskReply { text, session }),
                None => Err(error.unwrap_or_else(|| "Codex gave no answer".into())),
            }
        }
        "kiro" => {
            let text = strip_ansi(stdout);
            // Kiro prints its prompt marker before the answer.
            let text = text
                .lines()
                .map(|l| l.strip_prefix("> ").unwrap_or(l))
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim();
            if text.is_empty() {
                return Err("Kiro gave no answer".into());
            }
            Ok(AskReply {
                text: text.to_string(),
                // Kiro resumes the last conversation in the chat's directory.
                session: Some("cwd".into()),
            })
        }
        _ => {
            // stream-json ends with a `result` record; plain json is one.
            let v = stdout
                .lines()
                .rev()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok())
                .find(|v| v["type"] == "result")
                .map(Ok)
                .unwrap_or_else(|| serde_json::from_str(stdout.trim()))
                .map_err(|e| format!("Claude Code's output did not parse: {e}"))?;
            let session = v["session_id"].as_str().map(String::from);
            if v["is_error"].as_bool() == Some(true) {
                return Err(v["result"]
                    .as_str()
                    .unwrap_or("Claude Code reported an error")
                    .to_string());
            }
            let text = v["result"]
                .as_str()
                .ok_or("Claude Code gave no answer")?
                .to_string();
            Ok(AskReply { text, session })
        }
    }
}

/// A reply's text as a harness writes it, one line of output at a time.
#[derive(Debug, Default)]
pub struct Partial {
    text: String,
}

impl Partial {
    /// Takes one line of `harness`'s output; true when the text changed.
    pub fn feed(&mut self, harness: &str, line: &str) -> bool {
        match harness {
            "codex" => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    return false;
                };
                // Codex writes whole messages; the latest is the answer.
                if v["type"] == "item.completed" && v["item"]["type"] == "agent_message" {
                    if let Some(t) = v["item"]["text"].as_str() {
                        self.text = t.to_string();
                        return true;
                    }
                }
                false
            }
            "kiro" => {
                let line = strip_ansi(line);
                let line = line.strip_prefix("> ").unwrap_or(&line);
                if self.text.is_empty() && line.trim().is_empty() {
                    return false;
                }
                if !self.text.is_empty() {
                    self.text.push('\n');
                }
                self.text.push_str(line);
                true
            }
            _ => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    return false;
                };
                if v["type"] != "stream_event" {
                    return false;
                }
                let e = &v["event"];
                match e["type"].as_str() {
                    // A message after a tool call replaces the one before.
                    Some("message_start") if !self.text.is_empty() => {
                        self.text.clear();
                        true
                    }
                    Some("content_block_delta") if e["delta"]["type"] == "text_delta" => {
                        match e["delta"]["text"].as_str() {
                            Some(t) if !t.is_empty() => {
                                self.text.push_str(t);
                                true
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                }
            }
        }
    }

    /// The text so far, as the person sees it: without the trailing
    /// `<quark-meta>` or `<quark-brief>` block, even half written.
    pub fn visible(&self) -> String {
        visible_text(&self.text)
    }
}

/// `text` up to a `<quark-…>` tag, or a tag still being written at its end.
pub fn visible_text(text: &str) -> String {
    const TAG: &str = "<quark-";
    let mut cut = text.find(TAG).unwrap_or(text.len());
    if let Some(i) = text[..cut].rfind('<') {
        if TAG.starts_with(&text[i..cut]) {
            cut = i;
        }
    }
    text[..cut].trim().to_string()
}

#[async_trait]
impl Asker for CliAsker {
    async fn ask(&self, req: AskRequest) -> Result<AskReply, String> {
        self.ask_streaming(req, &|_| {}).await
    }

    async fn ask_streaming(
        &self,
        req: AskRequest,
        on_text: &(dyn for<'t> Fn(&'t str) + Send + Sync),
    ) -> Result<AskReply, String> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        std::fs::create_dir_all(&req.cwd).map_err(|e| e.to_string())?;
        if req.harness == "kiro" {
            install_kiro_agent(&req.cwd).map_err(|e| e.to_string())?;
        }
        let (argv, stdin) = command_line(&req);
        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&req.cwd)
            .envs(req.env.iter().cloned())
            .stdin(if stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", argv[0]))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(text.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
        }
        let mut stderr = child.stderr.take();
        let err_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(e) = stderr.as_mut() {
                let _ = e.read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).into_owned()
        });
        let stdout = child.stdout.take().ok_or("no output pipe")?;
        let harness = req.harness.clone();
        let read = async {
            let mut lines = BufReader::new(stdout).lines();
            let mut all = String::new();
            let mut partial = Partial::default();
            while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
                if partial.feed(&harness, &line) {
                    on_text(&partial.visible());
                }
                all.push_str(&line);
                all.push('\n');
            }
            let status = child.wait().await.map_err(|e| e.to_string())?;
            Ok::<_, String>((all, status))
        };
        let (stdout, status) = tokio::time::timeout(TURN_TIMEOUT, read)
            .await
            .map_err(|_| format!("no answer within {}s", TURN_TIMEOUT.as_secs()))??;
        let reply = parse_output(&req.harness, &stdout);
        if status.success() || reply.is_ok() {
            return reply;
        }
        let err = err_task.await.unwrap_or_default();
        let err = err.trim();
        Err(match reply {
            Err(e) if err.is_empty() => e,
            _ => crate::store::side_chat_one_line(err),
        })
    }
}

/// What an answer says, apart from its text.
#[derive(Debug, Default, Deserialize)]
struct Meta {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    sources: Vec<SideChatSource>,
    #[serde(default)]
    follow_ups: Vec<String>,
    #[serde(default)]
    suggestions: Vec<SideChatSuggestion>,
}

/// The text between the last `open` and the `close` after it, and `text`
/// without it.
pub(crate) fn take_tagged(text: &str, open: &str, close: &str) -> (String, Option<String>) {
    let Some(start) = text.rfind(open) else {
        return (text.trim().to_string(), None);
    };
    let inner_start = start + open.len();
    let (inner, rest) = match text[inner_start..].find(close) {
        Some(end) => (
            &text[inner_start..inner_start + end],
            &text[inner_start + end + close.len()..],
        ),
        None => (&text[inner_start..], ""),
    };
    let body = format!("{}{}", &text[..start], rest);
    (body.trim().to_string(), Some(inner.trim().to_string()))
}

/// An answer's text and what it carries.
/// The title an answer gives its chat, when it gives one.
pub fn answer_title(text: &str) -> Option<String> {
    let (_, meta) = take_tagged(text, META_OPEN, META_CLOSE);
    let meta: Meta = serde_json::from_str(&meta?).ok()?;
    let t = meta.title?;
    let t = t.trim().trim_matches(['"', '.']).trim();
    (!t.is_empty()).then(|| clip(t, 60))
}

pub fn parse_answer(text: &str) -> (String, MessageExtra) {
    let (body, meta) = take_tagged(text, META_OPEN, META_CLOSE);
    let meta: Meta = meta
        .and_then(|m| serde_json::from_str(&m).ok())
        .unwrap_or_default();
    let extra = MessageExtra {
        sources: meta
            .sources
            .into_iter()
            .filter(|s| !s.title.trim().is_empty())
            .take(12)
            .collect(),
        follow_ups: meta
            .follow_ups
            .into_iter()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .take(3)
            .collect(),
        suggestions: meta
            .suggestions
            .into_iter()
            .filter(|s| SIDE_CHAT_ACTIONS.contains(&s.action.as_str()) && !s.text.trim().is_empty())
            .take(3)
            .collect(),
    };
    (body, extra)
}

/// A brief as the side chat drafted it.
#[derive(Debug, Default, Deserialize)]
struct Draft {
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    ask: String,
    #[serde(default)]
    because: Vec<String>,
    #[serde(default)]
    still_open: Vec<String>,
    #[serde(default)]
    options: Vec<DecisionOption>,
    #[serde(default)]
    sources: Vec<SideChatSource>,
}

/// The brief in a drafting turn's answer.
pub fn parse_brief(text: &str) -> Result<(BriefIntent, String, BriefBody), String> {
    let (rest, inner) = take_tagged(text, BRIEF_OPEN, BRIEF_CLOSE);
    let json = inner.unwrap_or(rest);
    let d: Draft = serde_json::from_str(json.trim())
        .map_err(|e| format!("the side chat's brief did not parse: {e}"))?;
    let ask = d.ask.trim().to_string();
    if ask.is_empty() {
        return Err("the side chat drafted a brief with no ask".into());
    }
    let clean = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .take(6)
            .collect()
    };
    let intent = d
        .intent
        .as_deref()
        .and_then(BriefIntent::parse)
        .unwrap_or(BriefIntent::Do);
    Ok((
        intent,
        ask,
        BriefBody {
            because: clean(d.because),
            still_open: clean(d.still_open),
            options: d.options,
            sources: d.sources,
        },
    ))
}

/// The prompt that asks for a brief; with `last`, only what changed since.
fn brief_prompt(last: Option<&SideChatBrief>) -> String {
    let mut p = String::from(
        "Draft a brief for the main coordinator from this conversation: what the person wants \
         and why, short enough to read at a glance. It is all the coordinator sees of this chat, \
         so state facts, not the discussion. Pick the intent: do (the coordinator should act), \
         context (worth knowing, no action), remember (a durable fact for Project memory) or \
         decide (the person must choose; give 2-4 options each with its consequence).\n",
    );
    if let Some(b) = last {
        p.push_str(&format!(
            "\nThe coordinator already has this brief (sent {}):\n{}\nInclude only what changed since.\n",
            b.sent_at.as_deref().unwrap_or("earlier"),
            brief_text_plain(b)
        ));
    }
    p.push_str(
        "\nReply with only:\n<quark-brief>{\"intent\":\"do|context|remember|decide\",\"ask\":\"one line\",\
         \"because\":[\"up to 4 facts\"],\"still_open\":[\"open questions\"],\
         \"options\":[{\"label\":\"...\",\"consequence\":\"...\"}],\
         \"sources\":[{\"kind\":\"...\",\"id\":\"...\",\"title\":\"...\"}]}</quark-brief>",
    );
    p
}

fn bullets(out: &mut String, head: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("\n{head}:"));
    for i in items {
        out.push_str(&format!("\n- {i}"));
    }
}

fn brief_text_plain(b: &SideChatBrief) -> String {
    let mut out = format!("Ask: {}", b.ask);
    bullets(&mut out, "Because", &b.because);
    bullets(&mut out, "Still open", &b.still_open);
    out
}

/// The coordinator message a Do this or For context brief goes as.
pub fn brief_message(chat: &SideChat, b: &SideChatBrief) -> String {
    let about = chat
        .anchor
        .as_ref()
        .map(|a| match &a.title {
            Some(t) => format!(" about {} {} ({})", a.kind, a.id, t),
            None => format!(" about {} {}", a.kind, a.id),
        })
        .unwrap_or_default();
    let kind = if b.update {
        "Update from"
    } else {
        "Brief from"
    };
    let mut out = format!(
        "{kind} side chat {} \"{}\"{about} [{}]\n{}",
        chat.id,
        chat.title,
        b.intent.word(),
        brief_text_plain(b)
    );
    if !b.sources.is_empty() {
        out.push_str("\nSources:");
        for s in &b.sources {
            match &s.id {
                Some(id) => out.push_str(&format!("\n- {} {} ({})", s.kind, id, s.title)),
                None => out.push_str(&format!("\n- {} ({})", s.kind, s.title)),
            }
        }
    }
    out.push_str(&format!(
        "\n(Ask it for more with read_side_chat id {}; report what you do about it with side_chat_status.)",
        chat.id
    ));
    out
}

/// Whether a coordinator message is one brief and nothing else: no typed text
/// before it, no other brief after it.
fn is_brief(text: &str) -> bool {
    let head =
        |l: &str| l.starts_with("Brief from side chat ") || l.starts_with("Update from side chat ");
    head(text) && text.lines().filter(|l| head(l)).count() == 1
}

/// `v` trimmed, without blank lines.
fn clean(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SideChatError {
    #[error("{0}")]
    Invalid(String),
    #[error("not found")]
    NotFound,
    /// Answering already.
    #[error("{0}")]
    Busy(String),
    /// No harness can answer.
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Store(StoreError),
}

impl From<StoreError> for SideChatError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => SideChatError::NotFound,
            e => SideChatError::Store(e),
        }
    }
}

pub(crate) type Res<T> = Result<T, SideChatError>;

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Res<T> {
    Ok(tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| SideChatError::Failed(e.to_string()))??)
}

/// The harness that answers and how to reach it.
struct Pick {
    harness: String,
    bin: PathBuf,
    model: Option<String>,
    env: Vec<(String, String)>,
}

/// The harness's smaller default model, for a side chat that names none.
fn default_model(harness: &str) -> Option<String> {
    match harness {
        "claude-code" => Some("sonnet".into()),
        _ => None,
    }
}

/// Every side chat's turns.
pub struct SideChats {
    pub(crate) store: Arc<Store>,
    harnesses: Option<Arc<HarnessRegistry>>,
    accounts: Option<Arc<Accounts>>,
    pub(crate) home: PathBuf,
    memory: crate::beads::WorkerMemory,
    pub(crate) beads: Option<Arc<crate::beads::Beads>>,
    triggers: Option<Arc<quark_triggers::Engine>>,
    asker: Arc<dyn Asker>,
    /// One turn at a time per chat: the person's and the coordinator's.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Comment threads running now: their spots, and how to stop them.
    pub(crate) threads: crate::comment_threads::Threads,
    /// The answer so far of each turn running now, by chat.
    live: Mutex<HashMap<String, Arc<tokio::sync::watch::Sender<String>>>>,
}

impl SideChats {
    pub fn new(store: Arc<Store>, home: PathBuf, asker: Arc<dyn Asker>) -> Self {
        let memory = crate::beads::WorkerMemory::new(
            std::env::var_os("QUARK_BD").map(PathBuf::from),
            home.clone(),
        )
        .with_store(store.clone());
        Self {
            store,
            harnesses: None,
            accounts: None,
            home,
            memory,
            beads: None,
            triggers: None,
            asker,
            turns: Mutex::new(HashMap::new()),
            threads: Default::default(),
            live: Mutex::new(HashMap::new()),
        }
    }

    /// Where harnesses and their accounts come from.
    pub fn with_harnesses(mut self, h: Arc<HarnessRegistry>, a: Arc<Accounts>) -> Self {
        self.harnesses = Some(h);
        self.accounts = Some(a);
        self
    }

    /// Issues, for an issue anchor's record.
    pub fn with_beads(mut self, b: Arc<crate::beads::Beads>) -> Self {
        self.beads = Some(b);
        self
    }

    /// The coordinator's inbox, for For context briefs.
    pub fn with_inbox(mut self, t: Option<Arc<quark_triggers::Engine>>) -> Self {
        self.triggers = t;
        self
    }

    /// Answers lost when quarkd stopped are marked failed.
    pub fn recover(&self) {
        if let Err(e) = self
            .store
            .fail_busy_side_chats("quarkd restarted before the answer came; ask again")
        {
            tracing::warn!(error = %e, "could not recover side chats");
        }
        if let Err(e) = self
            .store
            .fail_working_comments("quarkd restarted before the answer came; reply to try again")
        {
            tracing::warn!(error = %e, "could not recover comment threads");
        }
    }

    pub(crate) fn turn_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.turns
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// Starts a side chat; with `text`, it starts answering at once.
    pub async fn create(
        self: &Arc<Self>,
        project_id: &str,
        text: Option<&str>,
        anchor: Option<SideChatAnchor>,
        title: Option<&str>,
        model: Option<&str>,
    ) -> Res<SideChat> {
        if let Some(a) = &anchor {
            if !SIDE_CHAT_ANCHORS.contains(&a.kind.as_str()) {
                return Err(SideChatError::Invalid(format!(
                    "anchor kind is one of {}",
                    SIDE_CHAT_ANCHORS.join(", ")
                )));
            }
            if a.id.trim().is_empty() {
                return Err(SideChatError::Invalid("anchor id is empty".into()));
            }
        }
        let text = text.map(str::trim).filter(|t| !t.is_empty());
        if let Some(t) = text {
            validate(t)?;
        }
        let title = title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .or_else(|| text.map(title_from))
            .or_else(|| {
                anchor
                    .as_ref()
                    .and_then(|a| a.title.clone())
                    .map(|t| title_from(&t))
            })
            .unwrap_or_else(|| UNTITLED.into());
        let (s, pid) = (self.store.clone(), project_id.to_string());
        let model = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(String::from);
        let chat = blocking(move || {
            s.get_project(&pid)?;
            s.create_side_chat(&pid, &title, anchor.as_ref(), model.as_deref())
        })
        .await?;
        match text {
            Some(t) => self.ask(&chat.id, t).await,
            None => Ok(chat),
        }
    }

    /// A side chat with its messages and briefs. Briefs queued for the
    /// coordinator take their state from the message they went as.
    pub async fn detail(&self, id: &str) -> Res<SideChatDetail> {
        let s = self.store.clone();
        let id = id.to_string();
        blocking(move || {
            let chat = s.side_chat(&id)?;
            for b in s.side_chat_briefs(&id)? {
                let (Some(oid), BriefState::Queued) = (&b.outbox_id, b.state) else {
                    continue;
                };
                let Ok(m) = s.outbox_message(oid) else {
                    continue;
                };
                let (state, error) = match m.state {
                    OutboxState::Sent | OutboxState::Unconfirmed => (BriefState::Delivered, None),
                    OutboxState::Failed => (BriefState::Failed, m.error.clone()),
                    OutboxState::Cancelled => (BriefState::Withdrawn, None),
                    OutboxState::Queued | OutboxState::Sending => continue,
                };
                s.set_side_chat_brief_state(&b.id, state, error.as_deref())?;
                if state == BriefState::Delivered {
                    s.add_side_chat_message(
                        &id,
                        SideChatRole::Status,
                        "Delivered to the coordinator",
                        &MessageExtra::default(),
                        Some(&b.id),
                    )?;
                }
            }
            Ok(SideChatDetail {
                chat: s.side_chat(&id).unwrap_or(chat),
                messages: s.side_chat_messages(&id)?,
                briefs: s.side_chat_briefs(&id)?,
            })
        })
        .await
    }

    /// Asks the side chat `text`: recorded at once, answered in the
    /// background. Refused while it answers.
    pub async fn ask(self: &Arc<Self>, id: &str, text: &str) -> Res<SideChat> {
        let text = text.trim().to_string();
        validate(&text)?;
        let (s, cid) = (self.store.clone(), id.to_string());
        let claimed = blocking(move || s.claim_side_chat(&cid)).await?;
        if !claimed {
            return Err(SideChatError::Busy(
                "the side chat is still answering; wait for it".into(),
            ));
        }
        let (s, cid, t) = (self.store.clone(), id.to_string(), text.clone());
        blocking(move || {
            s.add_side_chat_message(&cid, SideChatRole::User, &t, &MessageExtra::default(), None)
        })
        .await?;
        let me = self.clone();
        let cid = id.to_string();
        tokio::spawn(async move {
            let lock = me.turn_lock(&cid);
            let _turn = lock.lock().await;
            let outcome = me.turn(&cid, &text).await;
            me.finish(&cid, outcome).await;
        });
        let s = self.store.clone();
        let cid = id.to_string();
        blocking(move || s.side_chat(&cid)).await
    }

    /// The answer so far of the turn `id` is running, as it changes; None
    /// when no turn runs. The receiver closes when the turn ends.
    pub fn live(&self, id: &str) -> Option<tokio::sync::watch::Receiver<String>> {
        self.live.lock().unwrap().get(id).map(|tx| tx.subscribe())
    }

    /// Records an answer, or why there is none.
    async fn finish(&self, id: &str, outcome: Res<String>) {
        let s = self.store.clone();
        let id = id.to_string();
        let r = blocking(move || {
            match outcome {
                Ok(text) => {
                    let (body, extra) = parse_answer(&text);
                    let chat = s.side_chat(&id)?;
                    if chat.title == UNTITLED {
                        // Named from the answer, else the first question.
                        let first = s
                            .side_chat_messages(&id)?
                            .into_iter()
                            .find(|m| m.role == SideChatRole::User)
                            .map(|m| title_from(&m.text));
                        if let Some(title) = answer_title(&text).or(first) {
                            s.update_side_chat(&id, Some(&title), None)?;
                        }
                    }
                    s.add_side_chat_message(&id, SideChatRole::Assistant, &body, &extra, None)?;
                    s.set_side_chat_state(&id, SideChatState::Idle, None)?;
                }
                Err(e) => {
                    s.set_side_chat_state(&id, SideChatState::Failed, Some(&e.to_string()))?;
                }
            }
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "could not record a side chat answer");
        }
    }

    /// One turn: seeds the first, resumes the rest. Returns the raw answer.
    async fn turn(&self, id: &str, text: &str) -> Res<String> {
        let (s, cid) = (self.store.clone(), id.to_string());
        let (chat, session) =
            blocking(move || Ok((s.side_chat(&cid)?, s.side_chat_session(&cid)?))).await?;
        let prompt = match &session.session_ref {
            Some(_) => text.to_string(),
            None => format!("{}\n\n# The person asks\n\n{text}", self.seed(&chat).await),
        };
        self.run(&chat, &session, prompt, SYSTEM).await
    }

    /// One answer to `prompt`, from a session of its own that can read the
    /// Project's workspace and change nothing, kept in no chat.
    pub(crate) async fn judge(
        &self,
        project_id: &str,
        prompt: String,
        system: &str,
    ) -> Res<String> {
        let pick = self.pick(project_id, None, None).await?;
        let (s, pid) = (self.store.clone(), project_id.to_string());
        let workspace = blocking(move || s.get_project(&pid))
            .await?
            .workspace_path
            .map(PathBuf::from);
        let req = AskRequest {
            harness: pick.harness,
            bin: pick.bin,
            model: pick.model,
            cwd: self.home.join("curator").join(project_id),
            workspace,
            prompt,
            system: system.to_string(),
            session: None,
            env: pick.env,
        };
        let reply = self.asker.ask(req).await;
        Ok(reply.map_err(SideChatError::Failed)?.text)
    }

    /// Runs `prompt` in the chat's session, recording which session it was.
    pub(crate) async fn run(
        &self,
        chat: &SideChat,
        session: &crate::store::SideChatSession,
        prompt: String,
        system: &str,
    ) -> Res<String> {
        let pick = self
            .pick(
                &chat.project_id,
                session.harness.as_deref(),
                session.model.as_deref(),
            )
            .await?;
        let (s, pid) = (self.store.clone(), chat.project_id.clone());
        let workspace = blocking(move || s.get_project(&pid))
            .await?
            .workspace_path
            .map(PathBuf::from);
        // A session started on another harness cannot be resumed here.
        let resume = session
            .session_ref
            .clone()
            .filter(|_| session.harness.as_deref() == Some(pick.harness.as_str()));
        let req = AskRequest {
            harness: pick.harness.clone(),
            bin: pick.bin,
            model: pick.model.clone(),
            cwd: self.home.join("side-chats").join(&chat.id),
            workspace,
            prompt,
            system: system.to_string(),
            session: resume.clone(),
            env: pick.env,
        };
        let tx = Arc::new(tokio::sync::watch::Sender::new(String::new()));
        self.live
            .lock()
            .unwrap()
            .insert(chat.id.clone(), tx.clone());
        let on_text = move |t: &str| {
            tx.send_replace(t.to_string());
        };
        let reply = self.asker.ask_streaming(req, &on_text).await;
        self.live.lock().unwrap().remove(&chat.id);
        let reply = reply.map_err(SideChatError::Failed)?;
        let (s, cid) = (self.store.clone(), chat.id.clone());
        let new_session = reply.session.or(resume);
        blocking(move || {
            s.set_side_chat_session(
                &cid,
                &pick.harness,
                pick.model.as_deref(),
                new_session.as_deref(),
            )
        })
        .await?;
        Ok(reply.text)
    }

    /// The harness to answer with: the chat's own, else the coordinator's
    /// when it can, else the first installed of [`HARNESSES`].
    async fn pick(
        &self,
        project_id: &str,
        harness: Option<&str>,
        model: Option<&str>,
    ) -> Res<Pick> {
        let Some(reg) = &self.harnesses else {
            // Tests run without harnesses: the asker answers.
            let harness = harness.unwrap_or("claude-code").to_string();
            return Ok(Pick {
                model: model
                    .map(str::to_string)
                    .or_else(|| default_model(&harness)),
                harness,
                bin: PathBuf::from("claude"),
                env: Vec::new(),
            });
        };
        let (s, pid) = (self.store.clone(), project_id.to_string());
        let agent = blocking(move || s.get_project(&pid)).await?.agent_config;
        let coord = agent
            .as_ref()
            .and_then(|a| reg.resolve(&a.harness))
            .map(|h| h.id().to_string());
        let mut order: Vec<String> = Vec::new();
        for id in harness
            .iter()
            .map(|h| h.to_string())
            .chain(coord.clone())
            .chain(HARNESSES.iter().map(|h| h.to_string()))
        {
            if HARNESSES.contains(&id.as_str()) && !order.contains(&id) {
                order.push(id);
            }
        }
        for id in order {
            let Some(h) = reg.get(&id) else { continue };
            let Some(bin) = h.detect(reg.env()).await.path else {
                continue;
            };
            let model = model
                .map(str::to_string)
                .filter(|_| harness.is_none_or(|x| x == id))
                .or_else(|| default_model(&id));
            let env = self
                .env(project_id, &id, coord.as_deref(), agent.as_ref())
                .await;
            return Ok(Pick {
                harness: id,
                bin,
                model,
                env,
            });
        }
        Err(SideChatError::Unavailable(format!(
            "side chats run on {}; none of them is installed",
            HARNESSES.join(", ")
        )))
    }

    /// The account to answer with: the coordinator's when it is the same
    /// harness, else the harness's default, with kept API keys.
    async fn env(
        &self,
        project_id: &str,
        harness: &str,
        coord: Option<&str>,
        agent: Option<&AgentConfig>,
    ) -> Vec<(String, String)> {
        let Some(accounts) = &self.accounts else {
            return Vec::new();
        };
        let lease = match (coord, agent) {
            (Some(c), Some(a)) if c == harness => accounts
                .lease(&Holder::Coordinator(project_id.to_string()), a)
                .await
                .ok()
                .flatten()
                .map(|l| l.env)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        accounts.coordinator_env(lease).await.unwrap_or_default()
    }

    /// The first turn's context: what the coordinator knows, as of now.
    pub(crate) async fn seed(&self, chat: &SideChat) -> String {
        let pid = chat.project_id.clone();
        let mut out = String::from("# Context (as of when this side chat started)\n");
        let (s, p) = (self.store.clone(), pid.clone());
        let facts = blocking(move || {
            let project = s.get_project(&p)?;
            let tasks = s.list_tasks(&p).unwrap_or_default();
            let decisions = s
                .list_project_decisions(Some(&p), Some(DecisionState::Open))
                .unwrap_or_default();
            let talk = s
                .transcript(
                    &TranscriptSource::Coordinator {
                        project_id: p.clone(),
                    },
                    None,
                    60,
                )
                .unwrap_or_default();
            Ok((project, tasks, decisions, talk))
        })
        .await;
        if let Ok((project, tasks, decisions, talk)) = facts {
            out.push_str(&format!("\nProject: {} ({})\n", project.name, project.id));
            if let Some(w) = &project.workspace_path {
                out.push_str(&format!("Workspace (read it for code and plans): {w}\n"));
                let clones = crate::host_sources::clones(Path::new(w));
                if !clones.is_empty() {
                    out.push_str("Repositories (git and gh work inside them):\n");
                    for c in clones {
                        out.push_str(&format!("- {}\n", c.display()));
                    }
                }
            }
            out.push_str("\n## Workers\n");
            let live: Vec<_> = tasks.iter().filter(|t| t.cleared_at.is_none()).collect();
            if live.is_empty() {
                out.push_str("None.\n");
            }
            for t in live.iter().take(40) {
                out.push_str(&format!("- {} [{}] {}", t.id, t.state.as_str(), t.title));
                if let Some(n) = &t.state_note {
                    out.push_str(&format!(" — {}", clip(n, 200)));
                }
                if let Some(u) = &t.pull_request_url {
                    out.push_str(&format!(" ({u})"));
                }
                out.push('\n');
            }
            out.push_str("\n## Open decisions\n");
            if decisions.is_empty() {
                out.push_str("None.\n");
            }
            for d in decisions.iter().take(20) {
                out.push_str(&format!("- D-{} ({}): {}\n", d.number, d.id, d.question));
            }
            let said: Vec<_> = talk
                .iter()
                .filter(|i| {
                    matches!(
                        i.entry.role,
                        TranscriptRole::User | TranscriptRole::Assistant
                    ) && !i.entry.text.trim().is_empty()
                })
                .collect();
            let skip = said.len().saturating_sub(SEED_MESSAGES);
            if !said.is_empty() {
                out.push_str(
                    "\n## The coordinator's recent conversation (summary of the main chat)\n",
                );
                for i in &said[skip..] {
                    let who = if i.entry.role == TranscriptRole::User {
                        "Person"
                    } else {
                        "Coordinator"
                    };
                    out.push_str(&format!("- {who}: {}\n", clip(&i.entry.text, SEED_LINE)));
                }
            }
        }
        let memories = quark_worker::ProjectMemory::relevant(
            &self.memory,
            &quark_core::ProjectId::from(pid.as_str()),
            "",
            usize::MAX,
        )
        .await;
        match memories {
            Ok(m) if !m.is_empty() => {
                let text = crate::coordinator_http::memory_in_full(
                    &m,
                    crate::coordinator_http::MAX_PROMPT_MEMORY_BYTES,
                );
                out.push_str(&format!(
                    "\n## Project memory and standing rules\n{}\n",
                    text.trim()
                ));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(project = %pid, error = %e, "a side chat starts without the Project's memories")
            }
        }
        if let Some(a) = &chat.anchor {
            out.push_str(&format!(
                "\n## What this side chat is about: {} {}\n{}\n",
                a.kind,
                a.id,
                self.anchor_record(&pid, a).await
            ));
        }
        out
    }

    /// The anchor's full record, as text.
    async fn anchor_record(&self, pid: &str, a: &SideChatAnchor) -> String {
        let (s, pid, id) = (self.store.clone(), pid.to_string(), a.id.clone());
        let fallback = a.title.clone().unwrap_or_default();
        match a.kind.as_str() {
            "decision" => blocking(move || s.get_decision(&id))
                .await
                .map(|d| {
                    let mut out = format!("D-{}: {}\nState: {:?}\n", d.number, d.question, d.state);
                    if let Some(c) = &d.brief.context {
                        out.push_str(&format!("Context: {c}\n"));
                    }
                    for o in &d.brief.options {
                        out.push_str(&format!(
                            "Option {}: {}\n",
                            o.label,
                            o.consequence.as_deref().unwrap_or("")
                        ));
                    }
                    if let Some(r) = &d.brief.recommended {
                        out.push_str(&format!(
                            "Recommended: {r}. {}\n",
                            d.brief.recommended_why.as_deref().unwrap_or("")
                        ));
                    }
                    if let Some(ans) = &d.answer {
                        out.push_str(&format!("Answer: {ans}\n"));
                    }
                    out
                })
                .unwrap_or(fallback),
            "worker" => blocking(move || s.get_task(&id))
                .await
                .map(|t| {
                    format!(
                        "{} [{}]\nNote: {}\nPull request: {}\nBranch: {}\n",
                        t.title,
                        t.state.as_str(),
                        t.state_note.as_deref().unwrap_or("none"),
                        t.pull_request_url.as_deref().unwrap_or("none"),
                        t.branch.as_deref().unwrap_or("none"),
                    )
                })
                .unwrap_or(fallback),
            "pull-request" => blocking(move || s.get_pull_request(&id))
                .await
                .map(|p| {
                    format!(
                        "{} #{}: {}\n{}\nState: {:?}, checks {:?}\n{}\n",
                        p.repo,
                        p.number,
                        p.title.as_deref().unwrap_or(""),
                        p.url,
                        p.state,
                        p.checks_state,
                        clip(p.body.as_deref().unwrap_or(""), 2000)
                    )
                })
                .unwrap_or(fallback),
            "artifact" => blocking(move || s.get_artifact(&pid, &id))
                .await
                .map(|x| {
                    format!(
                        "{} ({:?}, version {})\n{}\n",
                        x.title,
                        x.kind,
                        x.current_version,
                        x.summary.as_deref().unwrap_or("")
                    )
                })
                .unwrap_or(fallback),
            "issue" => match &self.beads {
                Some(b) => match b.issue(&self.home, &pid, &id).await {
                    Ok(d) => clip(&serde_json::to_string(&d).unwrap_or_default(), 4000),
                    Err(_) => fallback,
                },
                None => fallback,
            },
            _ => fallback,
        }
    }

    /// Asks the side chat to draft a brief; with one sent already, an
    /// update carrying only what changed.
    pub async fn draft_brief(&self, id: &str) -> Res<SideChatBrief> {
        let (s, cid) = (self.store.clone(), id.to_string());
        let (chat, session, last) = blocking(move || {
            Ok((
                s.side_chat(&cid)?,
                s.side_chat_session(&cid)?,
                s.last_sent_side_chat_brief(&cid)?,
            ))
        })
        .await?;
        if session.session_ref.is_none() {
            return Err(SideChatError::Invalid(
                "ask the side chat something first; there is nothing to brief yet".into(),
            ));
        }
        let lock = self.turn_lock(id);
        let _turn = lock.lock().await;
        let text = self
            .run(&chat, &session, brief_prompt(last.as_ref()), SYSTEM)
            .await?;
        let (intent, ask, body) = parse_brief(&text).map_err(SideChatError::Failed)?;
        let (s, cid) = (self.store.clone(), id.to_string());
        let update = last.is_some();
        blocking(move || s.add_side_chat_brief(&cid, intent, &ask, &body, update)).await
    }

    /// A draft written as given, from a suggestion.
    pub async fn write_brief(
        &self,
        id: &str,
        intent: BriefIntent,
        ask: &str,
    ) -> Res<SideChatBrief> {
        let (s, cid, ask) = (self.store.clone(), id.to_string(), ask.to_string());
        blocking(move || {
            let update = s.last_sent_side_chat_brief(&cid)?.is_some();
            s.add_side_chat_brief(&cid, intent, &ask, &BriefBody::default(), update)
        })
        .await
    }

    /// Sends a drafted brief as the person edited it.
    pub async fn send_brief(
        &self,
        chat_id: &str,
        brief_id: &str,
        input: SendBrief,
    ) -> Res<SideChatBrief> {
        let ask = input.ask.trim().to_string();
        if ask.is_empty() {
            return Err(SideChatError::Invalid("the brief's ask is empty".into()));
        }
        let options: Vec<DecisionOption> = input
            .options
            .into_iter()
            .filter(|o| !o.label.trim().is_empty())
            .collect();
        if input.intent == BriefIntent::Decide && options.len() < 2 {
            return Err(SideChatError::Invalid(
                "a decision needs at least two options".into(),
            ));
        }
        let (s, cid, bid) = (
            self.store.clone(),
            chat_id.to_string(),
            brief_id.to_string(),
        );
        let (chat, brief) =
            blocking(move || Ok((s.side_chat(&cid)?, s.side_chat_brief(&bid)?))).await?;
        if brief.chat_id != chat.id {
            return Err(SideChatError::NotFound);
        }
        if brief.state != BriefState::Draft {
            return Err(SideChatError::Invalid("this brief was sent already".into()));
        }
        let body = BriefBody {
            because: clean(input.because),
            still_open: clean(input.still_open),
            options,
            sources: brief.sources.clone(),
        };
        let mut edited = brief.clone();
        edited.intent = input.intent;
        edited.ask = ask.clone();
        edited.because = body.because.clone();
        edited.still_open = body.still_open.clone();
        edited.options = body.options.clone();
        let pid = chat.project_id.clone();
        let (state, outbox_id, decision_id, step) = match input.intent {
            BriefIntent::Do => {
                let text = brief_message(&chat, &edited);
                let (s, p) = (self.store.clone(), pid.clone());
                let m =
                    blocking(move || s.new_outbox_message(&p, &text, OutboxState::Queued)).await?;
                (
                    BriefState::Queued,
                    Some(m.id),
                    None,
                    "Queued for the coordinator's next turn".to_string(),
                )
            }
            BriefIntent::Context => {
                let text = brief_message(&chat, &edited);
                match &self.triggers {
                    Some(t) => {
                        t.receive(
                            &quark_core::ProjectId::new(pid.clone()),
                            quark_triggers::Inbound::note("side chat", text),
                        )
                        .await
                        .map_err(|e| SideChatError::Failed(e.to_string()))?;
                        (
                            BriefState::Delivered,
                            None,
                            None,
                            "Added to the coordinator's inbox".to_string(),
                        )
                    }
                    None => {
                        // Without the inbox, it waits for the coordinator's
                        // next turn like Do this, marked for context.
                        let (s, p) = (self.store.clone(), pid.clone());
                        let m =
                            blocking(move || s.new_outbox_message(&p, &text, OutboxState::Queued))
                                .await?;
                        (
                            BriefState::Queued,
                            Some(m.id),
                            None,
                            "Queued for the coordinator, for context".to_string(),
                        )
                    }
                }
            }
            BriefIntent::Remember => {
                let mut fact = ask.clone();
                if !edited.because.is_empty() {
                    fact = format!("{fact} ({})", edited.because.join("; "));
                }
                crate::memory::validate_text(&fact).map_err(SideChatError::Invalid)?;
                let proposal = crate::store::NewProposal {
                    task_event_id: None,
                    task_id: None,
                    text: fact,
                    evidence: Default::default(),
                    source: quark_systems::MemorySource::Coordinator,
                    change: quark_systems::MemoryChange::Add,
                    target: None,
                    reason: Some(format!("From side chat \"{}\"", chat.title)),
                    replaces: Vec::new(),
                };
                let (s, p) = (self.store.clone(), pid.clone());
                blocking(move || s.propose_memory(&p, proposal)).await?;
                (
                    BriefState::Delivered,
                    None,
                    None,
                    "Proposed for Project memory; you review it in Memory".to_string(),
                )
            }
            BriefIntent::Decide => {
                let mut context = edited.because.join("\n");
                if !edited.still_open.is_empty() {
                    context.push_str(&format!("\nStill open: {}", edited.still_open.join("; ")));
                }
                let brief = DecisionBrief {
                    context: Some(context),
                    options: edited.options.clone(),
                    asked_by: Some(format!("side chat {}", chat.id)),
                    ..Default::default()
                }
                .normalized();
                let (s, p, key, q) = (
                    self.store.clone(),
                    pid.clone(),
                    format!("side-chat-{}", edited.id),
                    ask.clone(),
                );
                let d = blocking(move || s.ask_from_coordinator(&p, &key, &q, brief, None)).await?;
                (
                    BriefState::Delivered,
                    None,
                    Some(d.id),
                    format!("Asked you as decision D-{}", d.number),
                )
            }
        };
        let (s, bid) = (self.store.clone(), brief_id.to_string());
        let cid = chat.id.clone();
        blocking(move || {
            let b = s.send_side_chat_brief(
                &bid,
                input.intent,
                &ask,
                &body,
                state,
                outbox_id.as_deref(),
                decision_id.as_deref(),
            )?;
            s.add_side_chat_message(
                &cid,
                SideChatRole::Status,
                &step,
                &MessageExtra::default(),
                Some(&bid),
            )?;
            Ok(b)
        })
        .await
    }

    /// The briefs a message to `pid`'s coordinator carries, as the text to
    /// add after it, and the drafts among them as edited. Nothing is
    /// recorded yet: [`SideChats::attached`] does that once the message went.
    pub async fn attach(
        &self,
        pid: &str,
        briefs: &[AttachedBrief],
    ) -> Res<(String, Vec<SideChatBrief>)> {
        let (s, pid, briefs) = (self.store.clone(), pid.to_string(), briefs.to_vec());
        blocking(move || {
            let mut texts = Vec::new();
            let mut drafts = Vec::new();
            for a in briefs {
                let chat = s.side_chat(&a.chat_id)?;
                let mut b = s.side_chat_brief(&a.brief_id)?;
                if chat.project_id != pid || b.chat_id != chat.id {
                    return Err(StoreError::NotFound);
                }
                if b.state == BriefState::Withdrawn {
                    return Err(StoreError::Invalid(format!(
                        "the brief from \"{}\" was withdrawn; attach the side chat again",
                        chat.title
                    )));
                }
                let draft = b.state == BriefState::Draft;
                if draft && !a.ask.trim().is_empty() {
                    b.ask = a.ask.trim().to_string();
                    b.because = clean(a.because);
                    b.still_open = clean(a.still_open);
                }
                // The message says what to do; the brief is what it rests on.
                b.intent = BriefIntent::Context;
                texts.push(brief_message(&chat, &b));
                if draft {
                    drafts.push(b);
                }
            }
            Ok((texts.join("\n\n"), drafts))
        })
        .await
    }

    /// Records drafts as sent with the coordinator message `outbox_id`.
    pub async fn attached(&self, drafts: Vec<SideChatBrief>, outbox_id: &str) -> Res<()> {
        let (s, oid) = (self.store.clone(), outbox_id.to_string());
        blocking(move || {
            for b in drafts {
                let body = BriefBody {
                    because: b.because,
                    still_open: b.still_open,
                    options: Vec::new(),
                    sources: b.sources,
                };
                s.send_side_chat_brief(
                    &b.id,
                    BriefIntent::Context,
                    &b.ask,
                    &body,
                    BriefState::Queued,
                    Some(&oid),
                    None,
                )?;
                s.add_side_chat_message(
                    &b.chat_id,
                    SideChatRole::Status,
                    "Attached to your message to the coordinator",
                    &MessageExtra::default(),
                    Some(&b.id),
                )?;
            }
            Ok(())
        })
        .await
    }

    /// Withdraws a brief still queued for the coordinator.
    pub async fn withdraw_brief(&self, chat_id: &str, brief_id: &str) -> Res<SideChatBrief> {
        let (s, cid, bid) = (
            self.store.clone(),
            chat_id.to_string(),
            brief_id.to_string(),
        );
        blocking(move || {
            let b = s.side_chat_brief(&bid)?;
            if b.chat_id != cid {
                return Err(StoreError::NotFound);
            }
            match (b.state, &b.outbox_id) {
                (BriefState::Draft, _) => {}
                (BriefState::Queued, Some(oid)) => {
                    // One attached to the person's own message goes or stays with it.
                    if !is_brief(&s.outbox_message(oid)?.text) {
                        return Err(StoreError::Invalid(
                            "this brief is part of a message you sent; cancel that message instead"
                                .into(),
                        ));
                    }
                    s.cancel_outbox_message(oid)?;
                }
                _ => {
                    return Err(StoreError::Invalid(
                        "only a draft or a brief still queued can be withdrawn".into(),
                    ))
                }
            }
            let b = s.set_side_chat_brief_state(&bid, BriefState::Withdrawn, None)?;
            s.add_side_chat_message(
                &cid,
                SideChatRole::Status,
                "Withdrawn",
                &MessageExtra::default(),
                Some(&bid),
            )?;
            Ok(b)
        })
        .await
    }

    /// The coordinator's `read_side_chat`: one question, answered from the
    /// side chat's conversation, shown in it.
    pub async fn ask_for_coordinator(
        &self,
        project_id: &str,
        id: &str,
        question: &str,
    ) -> Res<String> {
        let question = question.trim().to_string();
        validate(&question)?;
        let (s, cid) = (self.store.clone(), id.to_string());
        let chat = blocking(move || s.side_chat(&cid)).await?;
        if chat.project_id != project_id {
            return Err(SideChatError::NotFound);
        }
        let lock = self.turn_lock(id);
        let _turn = lock.lock().await;
        let (s, cid, q) = (self.store.clone(), id.to_string(), question.clone());
        let session = blocking(move || {
            let last = s.last_sent_side_chat_brief(&cid)?;
            s.add_side_chat_message(
                &cid,
                SideChatRole::Coordinator,
                &q,
                &MessageExtra::default(),
                last.as_ref().map(|b| b.id.as_str()),
            )?;
            s.side_chat_session(&cid)
        })
        .await?;
        let prompt = match &session.session_ref {
            Some(_) => format!(
                "The main coordinator asks you this about our conversation. Answer it for the \
                 coordinator, briefly, from what was said here; say so when it was not discussed.\n\n{question}"
            ),
            None => format!(
                "{}\n\n# The main coordinator asks\n\n{question}",
                self.seed(&chat).await
            ),
        };
        let text = self.run(&chat, &session, prompt, SYSTEM).await?;
        let (body, extra) = parse_answer(&text);
        let (s, cid, b) = (self.store.clone(), id.to_string(), body.clone());
        blocking(move || s.add_side_chat_message(&cid, SideChatRole::Assistant, &b, &extra, None))
            .await?;
        Ok(body)
    }

    /// The coordinator's `side_chat_status`: what it did about the side
    /// chat's brief, on that brief's trail.
    pub async fn status(&self, project_id: &str, id: &str, text: &str) -> Res<()> {
        let text = text.trim().to_string();
        if text.is_empty() || text.len() > 2000 {
            return Err(SideChatError::Invalid(
                "give the status in one short line".into(),
            ));
        }
        let (s, cid, pid) = (self.store.clone(), id.to_string(), project_id.to_string());
        blocking(move || {
            let chat = s.side_chat(&cid)?;
            if chat.project_id != pid {
                return Err(StoreError::NotFound);
            }
            let last = s.last_sent_side_chat_brief(&cid)?;
            s.add_side_chat_message(
                &cid,
                SideChatRole::Status,
                &text,
                &MessageExtra::default(),
                last.as_ref().map(|b| b.id.as_str()),
            )?;
            Ok(())
        })
        .await
    }

    /// The Project's side chats as the coordinator's tools list them: the
    /// ones that sent a brief, newest first.
    pub async fn briefed(&self, project_id: &str) -> Res<Vec<(SideChat, SideChatBrief)>> {
        let (s, pid) = (self.store.clone(), project_id.to_string());
        blocking(move || {
            let mut out = Vec::new();
            for c in s.side_chats(&pid, false)? {
                if let Some(b) = s.last_sent_side_chat_brief(&c.id)? {
                    out.push((c, b));
                }
            }
            Ok(out)
        })
        .await
    }
}

/// Messages from the coordinator about a side chat, for its tool answers.
pub fn trail_text(messages: &[SideChatMessage]) -> String {
    messages
        .iter()
        .filter(|m| m.role == SideChatRole::Status)
        .map(|m| format!("- {}", m.text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn validate(text: &str) -> Res<()> {
    if text.trim().is_empty() {
        return Err(SideChatError::Invalid("the message is empty".into()));
    }
    if text.len() > MAX_TEXT {
        return Err(SideChatError::Invalid(format!(
            "the message is over {MAX_TEXT} bytes"
        )));
    }
    Ok(())
}

/// A title from a first question: its first line, cut short.
pub fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    clip(line, 60)
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// A directory per chat, under the Quark home.
pub fn chat_dir(home: &Path, id: &str) -> PathBuf {
    home.join("side-chats").join(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_message_of_one_brief_is_withdrawn_with_it() {
        let one = "Brief from side chat sc_1 \"A\" [For context]\nAsk: x";
        let two = "Update from side chat sc_2 \"B\" [For context]\nAsk: y";
        assert!(is_brief(one) && is_brief(two));
        assert!(!is_brief(&format!("Start\n\n{one}")));
        assert!(!is_brief(&format!("{one}\n\n{two}")));
    }

    fn req(harness: &str, session: Option<&str>) -> AskRequest {
        AskRequest {
            harness: harness.into(),
            bin: PathBuf::from(harness),
            model: Some("m".into()),
            cwd: PathBuf::from("/h/side-chats/sc_1"),
            workspace: Some(PathBuf::from("/w")),
            prompt: "Why?".into(),
            system: SYSTEM.into(),
            session: session.map(String::from),
            env: vec![],
        }
    }

    #[test]
    fn claude_runs_read_only_and_resumes_by_id() {
        let (argv, stdin) = command_line(&req("claude-code", Some("s1")));
        assert_eq!(&argv[..2], &["claude-code".to_string(), "-p".to_string()]);
        assert!(argv.windows(2).any(|w| w[0] == "--resume" && w[1] == "s1"));
        assert!(argv.windows(2).any(|w| w[0] == "--add-dir" && w[1] == "/w"));
        assert!(argv.iter().any(|a| a == "--disallowedTools"));
        assert!(argv.iter().any(|a| a == "Edit") && argv.iter().any(|a| a == "Write"));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--permission-mode" && w[1] == "default"));
        assert_eq!(stdin.as_deref(), Some("Why?"));
    }

    #[test]
    fn codex_runs_in_a_read_only_sandbox() {
        let (argv, stdin) = command_line(&req("codex", None));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--sandbox" && w[1] == "read-only"));
        assert_eq!(argv.last().unwrap(), "-");
        assert!(stdin.unwrap().starts_with("You are a side chat"));
        let (argv, stdin) = command_line(&req("codex", Some("t1")));
        assert_eq!(&argv[argv.len() - 3..], &["resume", "t1", "Why?"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn outputs_parse() {
        let c = parse_output(
            "claude-code",
            r#"{"type":"result","is_error":false,"result":"Hi","session_id":"abc"}"#,
        )
        .unwrap();
        assert_eq!(
            c,
            AskReply {
                text: "Hi".into(),
                session: Some("abc".into())
            }
        );
        assert!(parse_output("claude-code", r#"{"is_error":true,"result":"no"}"#).is_err());
        let x = parse_output(
            "codex",
            "{\"type\":\"thread.started\",\"thread_id\":\"t9\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"hm\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Done\"}}\n",
        )
        .unwrap();
        assert_eq!(
            x,
            AskReply {
                text: "Done".into(),
                session: Some("t9".into())
            }
        );
        let k = parse_output("kiro", "\u{1b}[32m> Yes\u{1b}[0m\n").unwrap();
        assert_eq!(k.text, "Yes");
    }

    #[test]
    fn answers_carry_sources_follow_ups_and_suggestions() {
        let (body, extra) = parse_answer(
            "Switch now [1].\n<quark-meta>{\"sources\":[{\"kind\":\"decision\",\"id\":\"dec_1\",\"title\":\"D-14\"}],\
             \"follow_ups\":[\"Why?\"],\"suggestions\":[{\"action\":\"answer_decision\",\"text\":\"Answer Switch now\",\"decision\":14,\"option\":\"Switch now\"},\
             {\"action\":\"merge\",\"text\":\"no\"}]}</quark-meta>",
        );
        assert_eq!(body, "Switch now [1].");
        assert_eq!(extra.sources[0].id.as_deref(), Some("dec_1"));
        assert_eq!(extra.follow_ups, vec!["Why?".to_string()]);
        assert_eq!(extra.suggestions.len(), 1, "unknown actions are dropped");
        let (body, extra) = parse_answer("Plain");
        assert_eq!(body, "Plain");
        assert_eq!(extra, MessageExtra::default());
    }

    #[test]
    fn briefs_parse() {
        let (intent, ask, body) = parse_brief(
            "<quark-brief>{\"intent\":\"decide\",\"ask\":\"Pick one\",\"because\":[\"a\",\" \"],\
             \"options\":[{\"label\":\"A\"},{\"label\":\"B\",\"consequence\":\"b\"}]}</quark-brief>",
        )
        .unwrap();
        assert_eq!(intent, BriefIntent::Decide);
        assert_eq!(ask, "Pick one");
        assert_eq!(body.because, vec!["a".to_string()]);
        assert_eq!(body.options.len(), 2);
        assert!(parse_brief("{\"ask\":\"\"}").is_err());
    }

    #[test]
    fn kiro_and_codex_can_read_the_workspace() {
        let (argv, _) = command_line(&req("kiro", None));
        let trust = argv
            .iter()
            .find(|a| a.starts_with("--trust-tools="))
            .unwrap();
        for tool in ["read", "grep", "glob"] {
            assert!(trust.split(['=', ',']).any(|t| t == tool), "{trust}");
        }
        assert!(!trust.contains("shell") && !trust.contains("write"));
        let (argv, _) = command_line(&req("codex", None));
        assert!(argv.windows(2).any(|w| w[0] == "--cd" && w[1] == "/w"));
    }

    #[test]
    fn side_chats_may_run_read_only_commands_and_nothing_else() {
        let (argv, _) = command_line(&req("claude-code", None));
        let flag = |f: &str| {
            let i = argv.iter().position(|a| a == f).unwrap();
            argv[i + 1..]
                .iter()
                .take_while(|a| !a.starts_with("--"))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (allowed, denied) = (flag("--allowedTools"), flag("--disallowedTools"));
        for c in [
            "Bash(git log:*)",
            "Bash(gh pr diff:*)",
            "Bash(gh pr view:*)",
            "Read",
        ] {
            assert!(allowed.iter().any(|a| a == c), "{c} in {allowed:?}");
        }
        // Bare Bash is neither allowed (anything) nor denied (nothing).
        assert!(!allowed.iter().any(|a| a == "Bash") && !denied.iter().any(|a| a == "Bash"));
        assert!(denied.iter().any(|a| a == "Bash(*--output*)"));
        for w in [
            "git push",
            "git commit",
            "git checkout",
            "gh pr merge",
            "rm",
            "gh api",
        ] {
            assert!(!SHELL_READS.iter().any(|c| w.starts_with(c)), "{w}");
        }

        let (argv, _) = command_line(&req("kiro", None));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--agent" && w[1] == KIRO_AGENT));
        // Only V3 loads that agent, and Kiro's headless default is V2.
        assert!(argv.iter().any(|a| a == "--v3"), "{argv:?}");
        let agent = kiro_agent();
        let rules = agent["permissions"]["rules"].as_array().unwrap();
        let rule = |cap: &str, effect: &str| {
            rules
                .iter()
                .find(|r| r["capability"] == cap && r["effect"] == effect)
                .cloned()
        };
        assert!(rule("fs_write", "deny").is_some());
        let shell = rule("shell", "allow").unwrap();
        let shell: Vec<_> = shell["match"].as_array().unwrap().iter().collect();
        assert!(shell.iter().any(|m| *m == "git log *") && shell.iter().any(|m| *m == "git log"));
        assert!(rule("shell", "deny").unwrap()["match"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "*>*"));

        let dir = tempfile::tempdir().unwrap();
        install_kiro_agent(dir.path()).unwrap();
        let file = std::fs::read_to_string(dir.path().join(KIRO_AGENT_FILE)).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&file).unwrap(),
            agent
        );
    }

    /// Kiro's shell patterns: `*` matches any run of characters.
    fn glob(p: &str, s: &str) -> bool {
        let parts: Vec<&str> = p.split('*').collect();
        let (first, last) = (parts[0], parts[parts.len() - 1]);
        if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
            return false;
        }
        let mut rest = &s[first.len()..s.len() - last.len()];
        for mid in &parts[1..parts.len() - 1] {
            match rest.find(mid) {
                Some(i) => rest = &rest[i + mid.len()..],
                None => return false,
            }
        }
        parts.len() > 1 || s == p
    }

    fn kiro_allows(cmd: &str) -> bool {
        let rules = kiro_agent()["permissions"]["rules"].clone();
        let matches = |effect: &str| {
            rules.as_array().unwrap().iter().any(|r| {
                r["capability"] == "shell"
                    && r["effect"] == effect
                    && r["match"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|m| glob(m.as_str().unwrap(), cmd))
            })
        };
        !matches("deny") && matches("allow")
    }

    #[test]
    fn side_chats_can_search_but_not_write() {
        for ok in [
            "grep -rn booked_currency src",
            "rg -n reported_cost_currency",
            "find . -maxdepth 3 -name '*.ts'",
            "ls /w/repos/task-executor",
            "git log --pretty=oneline -5",
            "gh pr diff 612 -R org/tempo",
            "tree -L 2",
        ] {
            assert!(kiro_allows(ok), "{ok}");
        }
        for no in [
            "ls x 2>/dev/null",
            "git log > out.txt",
            "find . -name x -delete",
            "find . -exec rm {} ;",
            "rg --pre cat x",
            "git diff --output=x",
            "git -C /w push",
            "rm -rf x",
            "sed -i s/a/b/ f",
        ] {
            assert!(!kiro_allows(no), "{no}");
        }
    }

    #[test]
    fn claude_streams_and_its_result_parses() {
        let (argv, _) = command_line(&req("claude-code", None));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--output-format" && w[1] == "stream-json"));
        assert!(argv.iter().any(|a| a == "--include-partial-messages"));
        let out = "{\"type\":\"system\",\"subtype\":\"init\"}\n\
            {\"type\":\"result\",\"is_error\":false,\"result\":\"Hi\",\"session_id\":\"s2\"}\n";
        let r = parse_output("claude-code", out).unwrap();
        assert_eq!((r.text.as_str(), r.session.as_deref()), ("Hi", Some("s2")));
    }

    #[test]
    fn partial_answers_build_up_and_hide_the_meta() {
        let delta = |t: &str| {
            format!(
                "{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{}}}}}}}",
                serde_json::to_string(t).unwrap()
            )
        };
        let mut p = Partial::default();
        assert!(p.feed("claude-code", &delta("Let me look.")));
        assert!(p.feed(
            "claude-code",
            "{\"type\":\"stream_event\",\"event\":{\"type\":\"message_start\"}}"
        ));
        assert_eq!(p.visible(), "");
        p.feed("claude-code", &delta("Switch now [1]."));
        p.feed("claude-code", &delta("\n<quark-me"));
        assert_eq!(p.visible(), "Switch now [1].");
        p.feed("claude-code", &delta("ta>{}</quark-meta>"));
        assert_eq!(p.visible(), "Switch now [1].");
        assert!(!p.feed("claude-code", "not json"));

        let mut k = Partial::default();
        assert!(!k.feed("kiro", ""));
        k.feed("kiro", "\u{1b}[32m> One\u{1b}[0m");
        k.feed("kiro", "Two <");
        assert_eq!(k.visible(), "One\nTwo");

        let mut c = Partial::default();
        assert!(c.feed(
            "codex",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Done\"}}"
        ));
        assert_eq!(c.visible(), "Done");
    }

    #[test]
    fn answers_can_name_their_chat() {
        let t = answer_title("Hi\n<quark-meta>{\"title\":\" \\\"Contributor guidelines.\\\" \",\"sources\":[]}</quark-meta>");
        assert_eq!(t.as_deref(), Some("Contributor guidelines"));
        assert_eq!(
            answer_title("Hi\n<quark-meta>{\"sources\":[]}</quark-meta>"),
            None
        );
        assert_eq!(answer_title("Hi"), None);
    }

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(title_from("\n  Why switch now?\nmore"), "Why switch now?");
        assert_eq!(title_from(&"x".repeat(80)).chars().count(), 60);
    }
}
