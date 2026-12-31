//! Turning an assignment and a harness manifest into what a session runs.
//!
//! Pure functions, so the launch command, the worker's environment and the
//! instructions it reads can be tested without starting anything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use quark_core::harness::HarnessManifest;
use quark_core::{CoreError, ProjectId, Result, TaskId};
use quark_harness::LaunchVars;

use crate::fleet::Steer;

/// The worker's instructions, inside its generation directory.
pub const BRIEF_FILE: &str = "brief.md";
/// The worker's status file (the file-protocol fallback).
pub const STATUS_FILE: &str = "status";
/// The folder beside the brief for the files that carry Quark's tools to
/// the harness ([`quark_harness::launch::worker_files`]).
pub const WORKER_DIR: &str = "tools";

/// Environment every worker gets, so it can find its way back to Quark
/// whatever transport its harness supports.
pub mod env {
    pub const PROJECT: &str = "QUARK_PROJECT";
    pub const TASK: &str = "QUARK_TASK";
    pub const GENERATION: &str = "QUARK_GENERATION";
    /// The status file to append `<state>: <note>` lines to.
    pub const STATUS_FILE: &str = "QUARK_STATUS_FILE";
    /// The worker's MCP endpoint, when quarkd serves the worker routes.
    pub const MCP_URL: &str = "QUARK_MCP_URL";
    /// The prefix hook commands POST to: `<url>/<event>`.
    pub const HOOK_URL: &str = "QUARK_HOOK_URL";
    /// The Project's memory over plain HTTP: `GET <url>`, `?key=` or
    /// `?query=`, for workers whose harness has no MCP server for Quark.
    pub const MEMORY_URL: &str = "QUARK_MEMORY_URL";
    /// The generation's access token, for the worker routes. Environment
    /// only: never in argv, the brief, files outside the generation
    /// directory, or logs.
    pub const TOKEN: &str = "QUARK_WORKER_TOKEN";
    /// `Bearer <token>`, for harnesses whose MCP config takes a ready
    /// Authorization value from the environment.
    pub const AUTHORIZATION: &str = "QUARK_WORKER_AUTHORIZATION";
}

/// Where a worker reaches the worker protocol over HTTP: the base URL the
/// `quark_worker::router` is nested under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerUrls {
    pub base: String,
}

impl WorkerUrls {
    pub fn mcp(&self, task: &TaskId, generation: &str) -> String {
        format!(
            "{}/mcp/{task}/{generation}",
            self.base.trim_end_matches('/')
        )
    }

    pub fn hooks(&self, task: &TaskId, generation: &str) -> String {
        format!(
            "{}/hooks/{task}/{generation}",
            self.base.trim_end_matches('/')
        )
    }

    pub fn memory(&self, task: &TaskId, generation: &str) -> String {
        format!(
            "{}/memory/{task}/{generation}",
            self.base.trim_end_matches('/')
        )
    }
}

/// Variables the deployment gives every agent, such as where its agent
/// sidecar listens (quarkd's `agent_sidecar`). Shared: whoever keeps them
/// current sets them, and every launch from then on reads them. Empty, as it
/// starts, changes no launch.
#[derive(Debug, Clone, Default)]
pub struct DeploymentEnv(Arc<RwLock<BTreeMap<String, String>>>);

impl DeploymentEnv {
    /// The variables now.
    pub fn get(&self) -> BTreeMap<String, String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace them, for launches from now on.
    pub fn set(&self, env: BTreeMap<String, String>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = env;
    }
}

/// Everything about one generation's launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The instructions; written to [`BRIEF_FILE`] and, unless the harness
    /// takes them on its command line, typed in once it is ready.
    pub brief: String,
    /// Whether the brief must be typed in after start (`paste` and `stdin`
    /// harnesses, and one that starts on its `warm_up` message).
    pub type_brief: bool,
    /// Files the command line or the environment names, to write before the
    /// agent starts.
    pub files: Vec<(PathBuf, String)>,
    /// Why the worker starts without Quark's tools, when it has to.
    pub warning: Option<String>,
    /// What `warning` is about.
    pub warning_kind: crate::fleet::WarningKind,
}

/// What a generation is launched with.
pub struct Inputs<'a> {
    pub manifest: &'a HarnessManifest,
    pub project: &'a ProjectId,
    pub task: &'a TaskId,
    pub generation: &'a str,
    pub dir: &'a Path,
    pub worktree: &'a Path,
    pub brief: &'a str,
    /// The Project's memory index, after the brief.
    pub memory: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    /// Said to a relaunched worker before the brief.
    pub note: Option<&'a str>,
    /// Steering messages its predecessors never received.
    pub steers: &'a [Steer],
    /// Steering messages a predecessor received but did not answer,
    /// handed over to this generation (see `Worker::handed_over`).
    pub handed_over: &'a [Steer],
    pub extra_env: &'a BTreeMap<String, String>,
    /// The names of the variables the session starts with anyway, which the
    /// launch must not take over from the person.
    pub inherited: &'a BTreeSet<String>,
    /// Whether the host's variables could not be told at all (a worker
    /// host whose probe did not run): OpenCode starts without Quark's
    /// tools, so nothing the person set can be taken over.
    pub config_unknown: bool,
    /// Whether the worker starts on a worker host, so a configuration
    /// conflict is fixed in that host's session environment, not in
    /// Quark's own.
    pub on_host: bool,
    /// The id a new conversation of the agent gets
    /// (`Launch::new_session_id`).
    pub agent_session: Option<&'a str>,
    /// The deployment's variables ([`DeploymentEnv`]): over the harness's
    /// own, under the worker's (`extra_env`) and Quark's.
    pub deployment_env: &'a BTreeMap<String, String>,
    pub urls: Option<&'a WorkerUrls>,
    /// The generation's access token, when `urls` is set.
    pub token: Option<&'a str>,
    /// Continue the agent's latest conversation in the worktree (the
    /// manifest's `launch.resume` or `launch.resume_argv`), which already
    /// holds the brief.
    pub resume: bool,
}

/// Refuse a model or effort that `m` cannot run.
pub fn check_agent(m: &HarnessManifest, model: Option<&str>, effort: Option<&str>) -> Result<()> {
    if let Some(model) = model {
        if m.models.selection == "listed" && !m.models.known.iter().any(|k| k == model) {
            return Err(CoreError::Invalid(format!(
                "harness {} does not list model {model}",
                m.id
            )));
        }
    }
    if let Some(effort) = effort {
        if !m.efforts.iter().any(|e| e == effort) {
            return Err(CoreError::Invalid(format!(
                "harness {} has no effort {effort}",
                m.id
            )));
        }
    }
    Ok(())
}

/// The launch plan for one generation.
pub fn plan(i: &Inputs<'_>) -> Result<Plan> {
    let m = i.manifest;
    check_agent(m, i.model, i.effort)?;
    let status = i.dir.join(STATUS_FILE);
    let brief = compose_brief(i, &status);
    let brief_path = i.dir.join(BRIEF_FILE);
    let model = match m.models.selection.as_str() {
        "automatic" | "none" => None,
        _ => i.model.map(str::to_string).or(m.models.default.clone()),
    };
    let on_argv = m.launch.prompt_via == "argv";
    let mut env = m.launch.env.clone();
    // The deployment's never replace what Quark sets for this worker: its
    // account, its Project's credentials, its way back to Quark.
    env.extend(i.deployment_env.clone());
    env.extend(i.extra_env.clone());
    // Before the placeholders are filled: a manifest can hand the worker's
    // MCP endpoint to its agent (`{env:QUARK_MCP_URL}`).
    if let Some(urls) = i.urls {
        env.insert(env::MCP_URL.into(), urls.mcp(i.task, i.generation));
        env.insert(env::HOOK_URL.into(), urls.hooks(i.task, i.generation));
        env.insert(env::MEMORY_URL.into(), urls.memory(i.task, i.generation));
        if let Some(token) = i.token {
            env.insert(env::TOKEN.into(), token.to_string());
            env.insert(env::AUTHORIZATION.into(), format!("Bearer {token}"));
        }
    }
    let worker_dir = i.dir.join(WORKER_DIR);
    // Only a worker with Quark's tools has something to warm up for.
    let warm_up = m.launch.warm_up.clone().filter(|_| i.urls.is_some());
    let type_brief = !on_argv || warm_up.is_some();
    let vars = LaunchVars {
        model,
        effort: i.effort.map(str::to_string),
        prompt: on_argv.then(|| warm_up.unwrap_or_else(|| brief.clone())),
        prompt_file: on_argv.then(|| path_str(&brief_path)),
        cwd: Some(path_str(i.worktree)),
        worker_dir: i.urls.map(|_| path_str(&worker_dir)),
        agent_session: i.agent_session.map(str::to_string),
        env: env.clone(),
    };
    let argv = match i.resume {
        true => quark_harness::resume_argv(m, &vars).ok_or_else(|| {
            CoreError::Invalid(format!("harness {} cannot resume a conversation", m.id))
        })?,
        false => quark_harness::argv(m, &vars),
    };

    let mut files = match env.get(env::MCP_URL) {
        Some(mcp) => quark_harness::launch::worker_files(&argv, &worker_dir, mcp),
        None => Vec::new(),
    };
    // A worker without the MCP `recall` tool still gets a way to read a
    // memory: the script reads the token from its environment, so the
    // brief names only this path, never the token.
    if i.urls.is_some() {
        files.push((
            worker_dir.join("quark-memory"),
            quark_worker::memory::MEMORY_SCRIPT.to_string(),
        ));
    }
    let mut warning = None;
    let mut warning_kind = crate::fleet::WarningKind::Launch;
    if i.urls.is_some() && i.config_unknown && quark_harness::opencode::is_opencode(m) {
        warning_kind = crate::fleet::WarningKind::OpenCodeConfig;
        warning = Some(format!(
            "Quark could not tell whether {} or {} is set on this worker host, so this \
             worker has no Quark tools or turn signals. Quark may not notice when it is \
             busy or done. Starting the worker again may be enough: the host may only have \
             failed to answer. If the warning comes back, check whether both variables are \
             set on that host, and unset one there.",
            quark_harness::opencode::CONTENT_ENV,
            quark_harness::opencode::FILE_ENV
        ));
    } else if i.urls.is_some() {
        match quark_harness::opencode::wire(m, &worker_dir, &env, i.inherited, i.on_host) {
            Some(Ok(w)) => {
                env.extend(w.env);
                files.extend(w.files);
            }
            Some(Err(why)) => {
                warning_kind = crate::fleet::WarningKind::OpenCodeConfig;
                warning = Some(why);
            }
            None => {}
        }
    }
    if let Some(skill) = env.get(crate::skills::ENV) {
        files.extend(crate::skills::files(skill, i.dir).unwrap_or_default());
    }

    env.insert(env::PROJECT.into(), i.project.to_string());
    env.insert(env::TASK.into(), i.task.to_string());
    env.insert(env::GENERATION.into(), i.generation.into());
    env.insert(env::STATUS_FILE.into(), path_str(&status));
    Ok(Plan {
        argv,
        env,
        brief,
        type_brief,
        files,
        warning,
        warning_kind,
    })
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The note, the brief, any steering the worker missed, and how to report.
/// A resumed conversation already has the brief, so it is left out.
fn compose_brief(i: &Inputs<'_>, status: &Path) -> String {
    let mut out = String::new();
    if let Some(note) = i.note.filter(|n| !n.trim().is_empty()) {
        out.push_str(note.trim());
        out.push_str("\n\n");
    }
    if !i.resume {
        out.push_str(i.brief.trim_end());
        out.push('\n');
        if let Some(memory) = i.memory.filter(|m| !m.trim().is_empty()) {
            out.push('\n');
            out.push_str(memory.trim_end());
            out.push('\n');
        }
        if i.urls.is_some() {
            out.push_str(&format!(
                "Memory without the `recall` tool: `sh {} <key>` (several words search, no argument lists them all).\n",
                status
                    .parent()
                    .unwrap_or(status)
                    .join(WORKER_DIR)
                    .join("quark-memory")
                    .display()
            ));
        }
    }
    // A resumed worker is told too: each launch has a folder of its own.
    if let Some(skill) = i.extra_env.get(crate::skills::ENV) {
        out.push('\n');
        out.push_str(&crate::skills::note(skill, i.dir));
    }
    // Handed-over messages are older than ones sent while the worker was
    // not running, and a later message often corrects an earlier one: the
    // older block comes first.
    if !i.handed_over.is_empty() {
        out.push_str(
            "\nMessages from before this restart, oldest first. Check the state first: \
             they may already be done, and the note above may already cover them; \
             do not do the work twice.\n",
        );
        for s in i.handed_over {
            out.push_str("\n- ");
            out.push_str(s.text.trim());
        }
        out.push('\n');
    }
    if !i.steers.is_empty() {
        out.push_str("\nMessages sent while you were not running, oldest first:\n");
        for s in i.steers {
            out.push_str("\n- ");
            out.push_str(s.text.trim());
        }
        out.push('\n');
    }
    // `find ~` from a worker made macOS ask the user, in QuarkBar's name, for
    // Desktop, Documents, Downloads, Photos and Full Disk Access.
    out.push_str(
        "\nSearch only this worktree and paths you were given or know exactly. Never search \
         the home folder or the whole disk (such as `find ~`, `find /` or `rg ~`): on macOS \
         that asks the user for access to their private folders. If you cannot find a file, \
         ask for its path.\n",
    );
    out.push_str(
        "\nStop only processes you started yourself, by the process id you saved when you \
         started them; never use `pkill`, `killall` or a name pattern, because other workers \
         and the person share this machine.\n\
         Never print or search the environment of processes (`/proc/*/environ`, `ps e`, a bare \
         `env` or `printenv`), because it holds access tokens; to check one variable, test only \
         whether it is set. `ps -eo pid,ppid,etime,comm` lists processes without environment or \
         arguments.\n\
         Never use `git stash`, nor `--autostash`: all workers of this repository share one \
          stash, so you could take or drop another worker's work. Commit to your branch \
          instead; a work-in-progress commit is squashed or amended later.\n",
    );
    if i.task.is_review() {
        out.push_str(&review_report(status, i.urls.is_some()));
        return out;
    }
    if i.urls.is_some() {
        out.push_str(
            "\nIf you have Quark's own tools (`report`, `ask`, `learned`, `pull_request`, \
             `artifact`, `done`, from the MCP server `quark`), report with them and leave the \
             status file below alone. Without them, use the file.\n",
        );
        out.push_str(
            "\nAsk questions with `ask`, not the harness's question tool: only `ask` reaches \
             the coordinator.\n",
        );
    }
    out.push_str(
        "\nIf you start subagents, tell each one in its prompt not to use Quark's tools or \
         the status file, and to return its result to you. Only you report. (A subagent may \
         use `recall`: it is read-only.)\n",
    );
    out.push_str(&format!(
        "\nReport progress by appending one line per event to {}, such as \
         `working: <note>`, `blocked: <reason>`, `needs-decision [key=<slug>]: <question>`, \
         `learned: <fact>` or `done: <PR url or summary>`. As soon as you open a pull \
         request, or start working on an existing one (to fix, rebase or merge it), append \
         `pr: <its full URL>`. If you opened more than one pull request, such as a stack, \
         name every URL in the `done` line, the bottom one first. Write the full URL, not \
         `#12`. Work you leave undone \
         is not a `learned` fact: list it under `Follow-ups:` in the `done` summary. \
         When your result is easier to look at than to read (a plan, a report, a comparison, \
         a page, a screenshot), publish the file to the Project's library with \
         `artifact [path=<file in this worktree>]: <title>`; the same title again adds a \
         version. The file is copied when the line is read, and you get a message if it could \
         not be published. Never put secrets in one.\n",
        status.display()
    ));
    out
}

/// How a review task reports: its findings, once.
fn review_report(status: &Path, tools: bool) -> String {
    let mut out = String::from("\nWhen you are done, report once and stop. ");
    if tools {
        out.push_str(
            "If you have the tool `review` (from the MCP server `quark`), call it with your \
             `summary` and what you found. Without it, append",
        );
    } else {
        out.push_str("Append");
    }
    out.push_str(&format!(
        " one line of JSON to {}, such as {}. `path` and `line` name a line the change adds or \
         leaves in place, relative to the repo's root; leave both out for a finding about the \
         change as a whole. With nothing to report, give an empty `findings`.\n",
        status.display(),
        r#"`{"tool":"review","summary":"...","findings":[{"severity":"blocking","path":"src/a.rs","line":12,"message":"..."}]}`"#,
    ));
    out
}

/// The bytes a key name sends, for a manifest's `keys.interrupt`.
/// Accepts the tmux names manifests use: `Escape`, `Enter`, `Tab`,
/// `C-<letter>`, or a single character.
pub fn key_bytes(name: &str) -> Result<Vec<u8>> {
    let bytes = match name {
        "Escape" | "Esc" => vec![0x1b],
        "Enter" => vec![b'\r'],
        "Tab" => vec![b'\t'],
        "BSpace" => vec![0x7f],
        _ => {
            if let Some(c) = name.strip_prefix("C-").filter(|c| c.len() == 1) {
                let c = c.as_bytes()[0].to_ascii_lowercase();
                if c.is_ascii_lowercase() {
                    vec![c - b'a' + 1]
                } else {
                    return Err(CoreError::Invalid(format!("key {name:?}")));
                }
            } else if name.chars().count() == 1 {
                name.as_bytes().to_vec()
            } else {
                return Err(CoreError::Invalid(format!("key {name:?}")));
            }
        }
    };
    Ok(bytes)
}

/// `text` as a bracketed paste followed by Enter, the way a person pastes a
/// message into an agent's composer and sends it.
pub fn paste(text: &str) -> Vec<u8> {
    // A paste end marker inside the text would end the paste early.
    let clean = text.replace("\x1b[201~", "");
    let mut out = b"\x1b[200~".to_vec();
    out.extend_from_slice(clean.trim_end().as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out.push(b'\r');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_harness::ManifestRegistry;

    static NOTHING: BTreeSet<String> = BTreeSet::new();

    fn inputs<'a>(
        ids: &'a (ProjectId, TaskId),
        m: &'a HarnessManifest,
        steers: &'a [Steer],
        env: &'a BTreeMap<String, String>,
        urls: Option<&'a WorkerUrls>,
    ) -> Inputs<'a> {
        Inputs {
            manifest: m,
            project: &ids.0,
            task: &ids.1,
            generation: "g1",
            dir: Path::new("/state/p/t1/g1"),
            worktree: Path::new("/pool/wt-1"),
            brief: "Fix the parser.",
            memory: None,
            model: None,
            effort: Some("high"),
            note: None,
            steers,
            handed_over: &[],
            extra_env: env,
            inherited: &NOTHING,
            config_unknown: false,
            on_host: false,
            agent_session: None,
            deployment_env: &NO_ENV,
            urls,
            token: Some("tok-g1"),
            resume: false,
        }
    }

    static NO_ENV: BTreeMap<String, String> = BTreeMap::new();

    #[test]
    fn argv_harness_gets_brief_on_command_line() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let env = BTreeMap::new();
        let p = plan(&inputs(&ids, m, &[], &env, None)).unwrap();
        assert!(!p.type_brief);
        assert_eq!(p.argv[0], "codex");
        assert!(p.argv.last().unwrap().starts_with("Fix the parser."));
        assert_eq!(p.env[env::TASK], "t1");
        assert_eq!(p.env[env::STATUS_FILE], "/state/p/t1/g1/status");
        assert!(!p.env.contains_key(env::MCP_URL));
    }

    /// An OpenCode effort is a model variant, so an effort the manifest
    /// does not list is refused while planning, before the launch starts.
    #[test]
    fn opencode_refuses_an_effort_it_has_no_variant_for() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("opencode").unwrap();
        check_agent(m, Some("genesis/glimmer"), Some("xhigh")).unwrap();
        let err = check_agent(m, Some("genesis/glimmer"), Some("max")).unwrap_err();
        assert!(err.to_string().contains("has no effort max"), "{err}");
    }

    #[test]
    fn a_task_with_a_skill_gets_its_files_and_is_told_where() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let skill = crate::skills::CREATE_VERIFICATION;
        let env = BTreeMap::from([(crate::skills::ENV.to_string(), skill.to_string())]);
        let p = plan(&inputs(&ids, m, &[], &env, None)).unwrap();
        let at = "/state/p/t1/g1/skills/create-verification/SKILL.md";
        assert!(p.brief.contains(at), "{}", p.brief);
        assert!(p.files.iter().any(|(path, _)| path == Path::new(at)));
    }

    #[test]
    fn paste_harness_types_brief_and_gets_urls() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("claude-code").unwrap();
        let env = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/a".to_string())]);
        let urls = WorkerUrls {
            base: "http://127.0.0.1:7777/v1/worker/".into(),
        };
        let steers = [Steer::new("s1", "use the new API")];
        let mut i = inputs(&ids, m, &steers, &env, Some(&urls));
        i.note = Some("You were restarted.");
        let p = plan(&i).unwrap();
        assert_eq!(p.type_brief, m.launch.prompt_via != "argv");
        assert!(p
            .brief
            .starts_with("You were restarted.\n\nFix the parser."));
        assert!(p.brief.contains("- use the new API"));
        assert_eq!(
            p.env[env::MCP_URL],
            "http://127.0.0.1:7777/v1/worker/mcp/t1/g1"
        );
        assert_eq!(p.env[env::TOKEN], "tok-g1");
        assert_eq!(p.env[env::AUTHORIZATION], "Bearer tok-g1");
        assert!(!p.argv.iter().any(|a| a.contains("tok-g1")), "{:?}", p.argv);
        assert!(!p.brief.contains("tok-g1"));
        assert_eq!(p.env["CLAUDE_CONFIG_DIR"], "/a");
        // Claude Code gets the worker tools as the `quark` MCP server.
        let at = p.argv.iter().position(|a| a == "--mcp-config").unwrap();
        let config: serde_json::Value = serde_json::from_str(&p.argv[at + 1]).unwrap();
        assert_eq!(
            config["mcpServers"]["quark"]["url"],
            "http://127.0.0.1:7777/v1/worker/mcp/t1/g1"
        );
        assert_eq!(config["mcpServers"]["quark"]["type"], "http");
        // Without worker routes there is no server to name.
        let p = plan(&inputs(&ids, m, &[], &env, None)).unwrap();
        assert!(!p.argv.iter().any(|a| a == "--mcp-config"));
    }

    #[test]
    fn harnesses_with_no_mcp_flag_are_handed_a_file() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let env = BTreeMap::new();
        let urls = WorkerUrls {
            base: "http://127.0.0.1:7777/v1/worker".into(),
        };
        let mcp = "http://127.0.0.1:7777/v1/worker/mcp/t1/g1";

        let pi = reg.get("pi").unwrap();
        let p = plan(&inputs(&ids, pi, &[], &env, Some(&urls))).unwrap();
        let file = "/state/p/t1/g1/tools/quark-worker.ts";
        assert!(p.argv.windows(2).any(|w| w == ["-e", file]), "{:?}", p.argv);
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.files[0].0, Path::new(file));
        assert_eq!(p.files[1].0, Path::new("/state/p/t1/g1/tools/quark-memory"));
        assert_eq!(p.files[1].1, quark_worker::memory::MEMORY_SCRIPT);
        assert!(p.brief.contains("If you have Quark's own tools"));
        // The worker must tell its subagents not to report themselves.
        assert!(
            p.brief
                .contains("tell each one in its prompt not to use Quark's tools"),
            "{}",
            p.brief
        );

        // agy lists MCP tools from its second turn, so its brief waits for
        // one short turn, on a resume too.
        let agy = reg.get("antigravity").unwrap();
        let mut i = inputs(&ids, agy, &[], &env, Some(&urls));
        for resume in [false, true] {
            i.resume = resume;
            let p = plan(&i).unwrap();
            assert!(p.type_brief);
            let first = p
                .argv
                .iter()
                .find(|a| a.starts_with("--prompt-interactive="))
                .unwrap();
            assert!(first.ends_with("reply only: ready"), "{first}");
            let dir = "/state/p/t1/g1/tools";
            assert!(p.argv.windows(2).any(|w| w == ["--add-dir", dir]));
            assert_eq!(p.files[0].0, Path::new(dir).join(".agents/mcp_config.json"));
            assert!(p.files[0].1.contains(mcp));
        }

        // With no worker routes there is nothing to hand over or wait for.
        for m in [pi, agy] {
            let p = plan(&inputs(&ids, m, &[], &env, None)).unwrap();
            assert!(p.files.is_empty() && !p.type_brief, "{}", m.id);
            assert!(!p.brief.contains("If you have Quark's own tools"));
        }
    }

    #[test]
    fn an_opencode_worker_gets_quark_through_its_environment() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("opencode").unwrap();
        let env = BTreeMap::new();
        let urls = WorkerUrls {
            base: "http://q".into(),
        };
        let mut i = inputs(&ids, m, &[], &env, Some(&urls));
        i.effort = None;
        i.model = Some("genesis/glimmer");
        i.agent_session = Some("ses_1");
        let p = plan(&i).unwrap();
        // The command line has the conversation's id, and no address: that
        // holds the worker's token.
        assert_eq!(
            p.argv[..7],
            [
                "opencode",
                "mini",
                "--standalone",
                "--model",
                "genesis/glimmer",
                "--session",
                "ses_1"
            ]
        );
        assert!(!p.argv.iter().any(|a| a.contains("http://q")));
        assert!(!p.argv.contains(&"--auto".to_string()));
        assert!(!p.type_brief);
        let config = &p.env["OPENCODE_CONFIG_CONTENT"];
        assert!(config.contains("/state/p/t1/g1/tools"), "{config}");
        assert!(!config.contains("http://q"), "{config}");
        // A worker has no web search, on a first start and on a resume:
        // the tool would open a provider form nobody can answer, and
        // the answer would be stored for the whole installation.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(config).unwrap()["websearch"],
            false
        );
        i.resume = true;
        let p = plan(&i).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&p.env["OPENCODE_CONFIG_CONTENT"]).unwrap()
                ["websearch"],
            false
        );
        i.resume = false;
        // When the person uses the content variable, Quark's
        // configuration goes in the file named by OPENCODE_CONFIG,
        // with the same setting.
        let inherited = BTreeSet::from([quark_harness::opencode::CONTENT_ENV.to_string()]);
        i.inherited = &inherited;
        let p = plan(&i).unwrap();
        let file = p
            .files
            .iter()
            .find(|(f, _)| f.ends_with("tools/opencode.json"))
            .expect("Quark's configuration in a file");
        assert_eq!(p.env["OPENCODE_CONFIG"], file.0.to_string_lossy());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&file.1).unwrap()["websearch"],
            false
        );
        i.inherited = &NOTHING;
        let p = plan(&i).unwrap();
        assert_eq!(p.env[env::MCP_URL], "http://q/mcp/t1/g1");
        // Everything it writes is beside the brief, not in the worktree.
        assert_eq!(p.files.len(), 2);
        assert!(p.files.iter().all(|(f, _)| f.starts_with("/state/p/t1/g1")));
        assert!(p.files.iter().any(|(f, t)| {
            f.ends_with("quark-memory") && t == quark_worker::memory::MEMORY_SCRIPT
        }));
        assert!(p.brief.contains("If you have Quark's own tools"));
        assert_eq!(p.warning, None);

        // With no room for Quark's configuration it still starts, with the
        // status file.
        let inherited = ["OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT"].map(String::from);
        let inherited = BTreeSet::from(inherited);
        i.inherited = &inherited;
        let p = plan(&i).unwrap();
        let warning = p.warning.clone().unwrap();
        assert!(
            warning.contains("Both OPENCODE_CONFIG_CONTENT and OPENCODE_CONFIG are set"),
            "{warning}"
        );
        assert!(warning.contains("OPENCODE_CONFIG_CONTENT"), "{warning}");
        assert!(warning.contains("OPENCODE_CONFIG"), "{warning}");
        assert!(warning.contains("may not notice"), "{warning}");
        assert!(
            warning.contains("Unset one of them in the environment Quark runs in"),
            "{warning}"
        );
        assert!(warning.contains("restart Quark"), "{warning}");
        assert!(
            !warning.contains("a/b") && !warning.contains("secret"),
            "{warning}"
        );
        assert_eq!(p.warning_kind, crate::fleet::WarningKind::OpenCodeConfig);
        assert!(!p.env.contains_key("OPENCODE_CONFIG_CONTENT"));
        // Only the memory script: no Quark configuration was wired.
        assert_eq!(p.files.len(), 1);
        assert!(p.files[0].0.ends_with("quark-memory"));
        assert!(p.brief.contains("/state/p/t1/g1/status"));

        // A worker host that could not be told starts without Quark's,
        // and says so, rather than risk taking over a person's variable.
        i.config_unknown = true;
        let p = plan(&i).unwrap();
        let warning = p.warning.as_deref().unwrap();
        assert!(warning.contains("could not tell"), "{warning}");
        assert!(warning.contains("OPENCODE_CONFIG_CONTENT"), "{warning}");
        assert!(warning.contains("may not notice"), "{warning}");
        assert!(
            warning.contains("Starting the worker again may be enough"),
            "{warning}"
        );
        assert!(
            warning.contains("check whether both variables are set on that host"),
            "{warning}"
        );
        assert_eq!(p.warning_kind, crate::fleet::WarningKind::OpenCodeConfig);
        assert!(!p.env.contains_key("OPENCODE_CONFIG_CONTENT"));
        // Only the memory script: no Quark configuration was wired.
        assert_eq!(p.files.len(), 1);
        assert!(p.files[0].0.ends_with("quark-memory"));
        i.config_unknown = false;

        // Without worker routes there is nothing to add.
        i.inherited = &NOTHING;
        i.urls = None;
        let p = plan(&i).unwrap();
        assert!(p.files.is_empty() && p.warning.is_none());
        assert!(!p.env.contains_key("OPENCODE_CONFIG_CONTENT"));
    }

    #[test]
    fn codex_and_kiro_workers_are_pointed_at_quark() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let env = BTreeMap::new();
        let urls = WorkerUrls {
            base: "http://q".into(),
        };
        let codex = reg.get("codex").unwrap();
        let mut i = inputs(&ids, codex, &[], &env, Some(&urls));
        for resume in [false, true] {
            i.resume = resume;
            let p = plan(&i).unwrap();
            let server = r#"mcp_servers.quark={ url = "http://q/mcp/t1/g1", env_http_headers={ Authorization = "QUARK_WORKER_AUTHORIZATION" } }"#;
            assert!(p.argv.iter().any(|a| a == server), "{:?}", p.argv);
            let notify = p.argv.iter().find(|a| a.starts_with("notify=")).unwrap();
            let program: Vec<String> =
                serde_json::from_str(notify.trim_start_matches("notify=")).unwrap();
            assert!(program[2].contains("\"$QUARK_HOOK_URL/notify\""));
        }

        let kiro = reg.get("kiro").unwrap();
        let mut p = plan(&inputs(&ids, kiro, &[], &env, Some(&urls))).unwrap();
        assert!(p.argv.windows(2).any(|w| w == ["--agent", "quark-worker"]));
        let len = p.argv.len();
        quark_harness::launch::drop_kiro_agent(&mut p.argv);
        assert_eq!(p.argv.len(), len - 2);
        assert!(!p.argv.contains(&"--agent".to_string()));
    }

    #[test]
    fn the_deployments_variables_reach_every_worker_under_its_own() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("claude-code").unwrap();
        let env = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/a".to_string())]);
        let urls = WorkerUrls {
            base: "http://127.0.0.1:7777/v1/worker".into(),
        };
        // None set: the same launch as ever.
        let before = plan(&inputs(&ids, m, &[], &env, Some(&urls))).unwrap();
        let empty = DeploymentEnv::default();
        let none = empty.get();
        let mut i = inputs(&ids, m, &[], &env, Some(&urls));
        i.deployment_env = &none;
        assert_eq!(plan(&i).unwrap(), before);

        // Whoever keeps them current holds a clone of the handle.
        let shared = DeploymentEnv::default();
        shared.clone().set(BTreeMap::from([
            (
                "SIDECAR_URL".to_string(),
                "http://127.0.0.1:4141".to_string(),
            ),
            ("CLAUDE_CONFIG_DIR".to_string(), "/deploy".to_string()),
            (env::MCP_URL.to_string(), "http://elsewhere".to_string()),
            (env::TASK.to_string(), "other".to_string()),
        ]));
        let deployment = shared.get();
        i.deployment_env = &deployment;
        let p = plan(&i).unwrap();
        assert_eq!(p.env["SIDECAR_URL"], "http://127.0.0.1:4141");
        // The worker's account and Quark's own variables win.
        assert_eq!(p.env["CLAUDE_CONFIG_DIR"], "/a");
        assert_eq!(p.env[env::MCP_URL], before.env[env::MCP_URL]);
        assert_eq!(p.env[env::TASK], "t1");
        assert_eq!(p.argv, before.argv);
    }

    #[test]
    fn the_projects_memory_follows_the_brief_but_not_on_resume() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("claude-code").unwrap().clone();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let env = BTreeMap::new();
        let mut i = inputs(&ids, &m, &[], &env, None);
        i.memory = Some("Project memory: ...\n\n- `gates`: Run the gates.\n");
        let brief = compose_brief(&i, Path::new("/s"));
        assert!(
            brief.starts_with(
                "Fix the parser.\n\nProject memory: ...\n\n- `gates`: Run the gates.\n"
            ),
            "{brief}"
        );
        i.resume = true;
        assert!(!compose_brief(&i, Path::new("/s")).contains("Project memory"));
    }

    #[test]
    fn resumed_worker_continues_without_the_brief() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("claude-code").unwrap();
        let env = BTreeMap::new();
        let steers = [Steer::new("s1", "use the new API")];
        let mut i = inputs(&ids, m, &steers, &env, None);
        i.note = Some("Your session ended.");
        i.resume = true;
        let p = plan(&i).unwrap();
        assert_eq!(p.argv.last().unwrap(), "--continue");
        assert!(p.brief.starts_with("Your session ended.\n"));
        assert!(!p.brief.contains("Fix the parser."), "{}", p.brief);
        assert!(p.brief.contains("- use the new API"));
        assert!(p.brief.contains("/state/p/t1/g1/status"));
        // Resumed or not, a worker is told not to search the home folder.
        assert!(p.brief.contains("Never search the home folder"));

        // A harness that cannot resume starts as it always does.
        i.resume = false;
        assert!(!plan(&i).unwrap().argv.contains(&"--continue".to_string()));
    }

    #[test]
    fn codex_resumes_with_its_subcommand_before_the_prompt() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let env = BTreeMap::new();
        let mut i = inputs(&ids, m, &[], &env, None);
        i.model = Some("gpt-5.5");
        i.note = Some("You were parked.");
        i.resume = true;
        let p = plan(&i).unwrap();
        assert_eq!(
            p.argv[..4],
            [
                "codex",
                "--dangerously-bypass-approvals-and-sandbox",
                "resume",
                "--last"
            ]
        );
        assert!(p.argv.windows(2).any(|w| w == ["--model", "gpt-5.5"]));
        let prompt = p.argv.last().unwrap();
        assert!(prompt.starts_with("You were parked."), "{prompt}");
        assert!(!prompt.contains("Fix the parser."), "{prompt}");
    }

    #[test]
    fn handed_over_messages_are_told_they_may_already_be_done() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let env = BTreeMap::new();
        let handed = [Steer::new("s1", "fix the empty cart")];
        let mut i = inputs(&ids, m, &[], &env, None);
        i.handed_over = &handed;
        let p = plan(&i).unwrap();
        assert!(
            p.brief.contains("Messages from before this restart"),
            "{}",
            p.brief
        );
        assert!(p.brief.contains("Check the state first"), "{}", p.brief);
        assert!(p.brief.contains("do not do the work twice"), "{}", p.brief);
        assert!(p.brief.contains("- fix the empty cart"), "{}", p.brief);
    }

    #[test]
    fn handed_over_messages_come_before_messages_sent_while_not_running() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let env = BTreeMap::new();
        let fresh = [Steer::new("s2", "newer correction")];
        let handed = [Steer::new("s1", "older instruction")];
        let mut i = inputs(&ids, m, &fresh, &env, None);
        i.handed_over = &handed;
        let p = plan(&i).unwrap();
        let older = p.brief.find("older instruction").unwrap();
        let newer = p.brief.find("newer correction").unwrap();
        assert!(older < newer, "{}", p.brief);
    }

    #[test]
    fn resuming_a_harness_that_cannot_is_refused() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("gemini").unwrap();
        assert!(!m.launch.can_resume());
        let env = BTreeMap::new();
        let mut i = inputs(&ids, m, &[], &env, None);
        i.effort = None;
        i.resume = true;
        assert!(matches!(plan(&i), Err(CoreError::Invalid(_))));
    }

    #[test]
    fn refuses_unknown_effort() {
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let m = reg.get("codex").unwrap();
        let env = BTreeMap::new();
        let mut i = inputs(&ids, m, &[], &env, None);
        i.effort = Some("ludicrous");
        assert!(matches!(plan(&i), Err(CoreError::Invalid(_))));
    }

    #[test]
    fn every_brief_forbids_name_kills_and_environment_searches() {
        // Every built-in harness, new and resumed: the standing lines sit
        // beside the `find ~` line, which a resumed worker also gets.
        let reg = ManifestRegistry::builtin();
        let ids = (ProjectId::from("p"), TaskId::from("t1"));
        let env = BTreeMap::new();
        for m in reg.all() {
            for resume in [false, true] {
                let mut i = inputs(&ids, m, &[], &env, None);
                i.resume = resume;
                let brief = compose_brief(&i, Path::new("/state/p/t1/g1/status"));
                assert!(
                    brief.contains("Stop only processes you started yourself"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("never use `pkill`, `killall` or a name pattern"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("Never print or search the environment of processes"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("`/proc/*/environ`") && brief.contains("a bare `env`"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("`ps -eo pid,ppid,etime,comm` lists processes without environment or arguments"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("Never use `git stash`, nor `--autostash`"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("all workers of this repository share one stash"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
                assert!(
                    brief.contains("Commit to your branch instead"),
                    "{} resume={resume}:\n{brief}",
                    m.id
                );
            }
        }
    }

    #[test]
    fn key_names() {
        assert_eq!(key_bytes("Escape").unwrap(), [0x1b]);
        assert_eq!(key_bytes("C-c").unwrap(), [3]);
        assert_eq!(key_bytes("C-u").unwrap(), [21]);
        assert_eq!(key_bytes("q").unwrap(), b"q");
        assert!(key_bytes("Hyper").is_err());
    }

    #[test]
    fn paste_is_bracketed_and_sent() {
        assert_eq!(paste("hi\n"), b"\x1b[200~hi\x1b[201~\r");
        assert_eq!(paste("a\x1b[201~b"), b"\x1b[200~ab\x1b[201~\r");
    }
}
