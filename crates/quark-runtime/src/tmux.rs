//! Terminal sessions in tmux on any runtime.
//!
//! Each call is one `tmux` command on the host, so sessions belong to the
//! host's tmux server, not to the connection or daemon that started them:
//! a session on an SSH host keeps running when the connection drops and is
//! found again by [`SessionBackend::list`]. Sessions live on their own
//! server socket (`tmux -L <socket>`), away from the user's own tmux, with
//! `remain-on-exit` on so an exited session still reports its exit code.
//!
//! Session ids are the session names, which stay stable across a tmux
//! server's lifetime. There is no live output stream over a runtime yet:
//! [`SessionBackend::attach`] polls the screen every [`POLL_EVERY`] and
//! sends a repaint when it changed.
//!
//! Needs tmux 3.2 or later. Environment goes in a private file the
//! pane shell sources and deletes (see [`TmuxSessions::create`]), never
//! in `new-session -e` arguments.

use std::sync::Arc;

use async_trait::async_trait;
use quark_core::session::{
    Output as Chunk, OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, Snapshot,
    TermSize,
};
use quark_core::{CoreError, Result};

use crate::exec::{Cmd, Exec, Output};
use crate::quote;

/// The tmux socket name Quark's sessions use by default.
pub const DEFAULT_SOCKET: &str = "quark";

/// A [`SessionBackend`] driving tmux on a runtime's host.
#[derive(Clone)]
pub struct TmuxSessions {
    exec: Arc<dyn Exec>,
    socket: String,
}

impl TmuxSessions {
    pub fn new(exec: Arc<dyn Exec>) -> Self {
        Self::with_socket(exec, DEFAULT_SOCKET)
    }

    /// On tmux server socket `socket` (`tmux -L`).
    pub fn with_socket(exec: Arc<dyn Exec>, socket: impl Into<String>) -> Self {
        Self {
            exec,
            socket: socket.into(),
        }
    }

    async fn tmux(&self, args: &[&str], stdin: Option<Vec<u8>>) -> Result<Output> {
        let mut argv = vec!["tmux", "-L", &self.socket, "-f", "/dev/null"];
        argv.extend_from_slice(args);
        let mut cmd = Cmd::new(argv);
        cmd.stdin = stdin;
        self.exec.run(&cmd).await
    }

    /// The session's screen as terminal output: a reset, the lines (with
    /// the history when `history`), then the cursor put back.
    async fn screen(&self, id: &SessionId, history: bool) -> Result<Screen> {
        let target = Self::target(id);
        let mut args = vec![
            "display-message",
            "-p",
            "-t",
            &target,
            "#{pane_dead} #{cursor_x} #{cursor_y}",
            ";",
            "capture-pane",
            "-p",
            "-e",
            "-t",
            &target,
        ];
        if history {
            args.extend(["-S", "-"]);
        }
        let out = self.tmux(&args, None).await?;
        if missing(&out) {
            return Err(CoreError::NotFound(format!("session {}", id.0)));
        }
        let out = out.check(&format!("reading session {}", id.0))?;
        Ok(repaint(&out.stdout))
    }

    /// Whether session `name` exists and its program has ended.
    async fn dead(&self, name: &str) -> Result<bool> {
        let target = format!("={name}:");
        let out = self
            .tmux(
                &["display-message", "-p", "-t", &target, "#{pane_dead}"],
                None,
            )
            .await?;
        Ok(out.code == Some(0) && out.stdout_str().trim() == "1")
    }

    fn target(id: &SessionId) -> String {
        format!("={}:", id.0)
    }
}

impl TmuxSessions {
    /// Best-effort removal of a session's env file on the host.
    async fn remove_env_file(&self, path: &str) {
        let _ = self
            .exec
            .run(&Cmd::sh("rm -f -- \"$1\"", [path.to_string()]))
            .await;
    }
}

/// The pane command for `argv`: source and delete `env_file` first when
/// the session has variables, then `exec` the program. The file path is
/// the only env-related word in it -- no value ever appears here.
/// `use_bash` runs the sourcing through bash when exported
/// `BASH_FUNC_*` functions ride in `-e`: dash drops them before
/// `exec`, bash preserves them. That form is separate words for
/// `new-session` (not one shell string): tmux runs a single command
/// string through `default-shell /bin/sh`, which drops the functions
/// before `exec bash` ever starts, while separate words reach bash
/// directly.
fn pane_words(argv: &[String], env_file: Option<&str>, use_bash: bool) -> Vec<String> {
    match env_file {
        None => vec![format!("exec {}", quote::line(argv))],
        Some(path) if use_bash => {
            let mut words = vec![
                "bash".into(),
                "-c".into(),
                "set -a; . \"$1\"; rm -f -- \"$1\"; shift; exec \"$@\"".into(),
                "bash".into(),
                escape_trailing_semicolon(path),
            ];
            words.extend(argv.iter().map(|a| escape_trailing_semicolon(a)));
            words
        }
        Some(path) => vec![format!(
            "set -a; . {}; rm -f -- {}; exec {}",
            quote::word(path),
            quote::word(path),
            quote::line(argv)
        )],
    }
}

/// tmux treats an argument ending in `;` as the end of its command and
/// runs what follows as another tmux command, so a caller word ending
/// in `;` gets a backslash before that last `;` (`fix this;` becomes
/// `fix this\;`, which tmux delivers as `fix this;`). A word already
/// ending in `\;` gets one more backslash the same way. Only
/// caller-supplied words are escaped -- never Quark's own `;`
/// separators between tmux subcommands.
fn escape_trailing_semicolon(word: &str) -> String {
    match word.strip_suffix(';') {
        Some(prefix) => format!("{prefix}\\;"),
        None => word.to_string(),
    }
}

/// A name safe to paste as the left side of a shell assignment in the
/// env file: `[A-Za-z_][A-Za-z0-9_]*`. Anything else is refused rather
/// than pasted into the script text, where it could inject commands.
fn valid_shell_name(k: &str) -> bool {
    let mut chars = k.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One `KEY='value'` assignment per line, single quotes escaped, so the
/// pane shell can source the file with `.` and read every value exactly,
/// whatever it holds: quotes, newlines, `$` and backticks stay inside
/// the single quotes.
fn env_file_content(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| format!("{}='{}'\n", k, v.replace('\'', "'\\''")))
        .collect()
}

/// tmux reads `:` and `.` in names as target separators.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("session name {name:?}")))
    }
}

/// tmux's message for a missing server or session.
fn missing(out: &Output) -> bool {
    let e = out.stderr_str();
    e.contains("no server running")
        || e.contains("can't find session")
        || e.contains("no current target")
        || e.contains("error connecting to")
        || e.contains("No such file or directory")
}

#[async_trait]
impl SessionBackend for TmuxSessions {
    fn name(&self) -> &'static str {
        "tmux"
    }

    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        check_name(&spec.name)?;
        if spec.argv.is_empty() {
            return Err(CoreError::Invalid("empty command".into()));
        }
        // `BASH_FUNC_*` exported bash functions (Quark's `gh` shim) are
        // the one fixed exception: they cannot be sourced by the pane
        // shell, and their value is a function definition, not a secret.
        let (via_e, filed): (Vec<_>, Vec<_>) = spec
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .partition(|(k, _)| k.starts_with("BASH_FUNC_"));
        for (k, _) in &filed {
            if !valid_shell_name(k) {
                return Err(CoreError::Invalid(format!(
                    "environment name {k:?} is not a valid shell name"
                )));
            }
        }
        // Clear env files left by a launch that died before its pane
        // shell could remove one (a killed daemon, a lost link). Only
        // this naming, regular files, owned by this user, older than a
        // few minutes: a live session's file is always fresh.
        let _ = self
            .exec
            .run(&Cmd::sh(
                "find /tmp -maxdepth 1 -type f -name 'quark-env-*' -user \"$(id -u)\" -mmin +5 -delete 2>/dev/null",
                Vec::<String>::new(),
            ))
            .await;
        // Every variable goes in a private file written through the
        // command's stdin -- never in `new-session -e` arguments, which
        // would show every value in the tmux client's `ps` line (and,
        // over SSH, in the ssh command line). The pane shell sources
        // the file and deletes it before running the program.
        let env_file = if filed.is_empty() {
            None
        } else {
            let path = format!("/tmp/quark-env-{}", uuid::Uuid::new_v4().simple());
            let write = Cmd::sh("umask 077; cat > \"$1\"; chmod 600 \"$1\"", [path.clone()])
                .stdin(env_file_content(&filed).into_bytes());
            match self.exec.run(&write).await {
                Ok(out) if out.success() => Some(path),
                Ok(out) => {
                    self.remove_env_file(&path).await;
                    let detail = out.stderr_str();
                    return Err(CoreError::Backend(if detail.is_empty() {
                        "writing the session environment file failed".to_string()
                    } else {
                        format!("writing the session environment file failed: {detail}")
                    }));
                }
                Err(e) => {
                    self.remove_env_file(&path).await;
                    return Err(e);
                }
            }
        };
        // Bash preserves exported functions; /bin/sh drops them. Use
        // bash only when the host has one, else the function is
        // unusable anyway and /bin/sh still runs the session.
        let use_bash = !via_e.is_empty()
            && env_file.is_some()
            && self
                .exec
                .run(&Cmd::new(["bash", "--version"]))
                .await
                .is_ok_and(|o| o.success());
        let words = pane_words(&spec.argv, env_file.as_deref(), use_bash);
        let cols = spec.size.cols.to_string();
        let rows = spec.size.rows.to_string();
        let cwd = spec.cwd.to_string_lossy().into_owned();
        let mut args: Vec<String> = vec![
            "start-server".into(),
            ";".into(),
            "set-option".into(),
            "-g".into(),
            "remain-on-exit".into(),
            "on".into(),
            ";".into(),
            "set-option".into(),
            "-g".into(),
            "exit-empty".into(),
            "off".into(),
            ";".into(),
            "set-option".into(),
            "-g".into(),
            "default-shell".into(),
            "/bin/sh".into(),
            ";".into(),
            "new-session".into(),
            "-d".into(),
            "-s".into(),
            escape_trailing_semicolon(&spec.name),
            "-x".into(),
            cols,
            "-y".into(),
            rows,
            "-c".into(),
            escape_trailing_semicolon(&cwd),
        ];
        for (k, v) in &via_e {
            args.push("-e".into());
            args.push(escape_trailing_semicolon(&format!("{k}={v}")));
        }
        args.extend(words);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        // Every error path removes the env file first: a lost link or a
        // failed `new-session` must not leave a file holding all of the
        // session's secrets behind. (A cancellation cannot run this --
        // that is what the sweep on the next `create` is for.)
        let mut out = match self.tmux(&arg_refs, None).await {
            Ok(out) => out,
            Err(e) => {
                if let Some(path) = &env_file {
                    self.remove_env_file(path).await;
                }
                return Err(e);
            }
        };
        // `remain-on-exit` keeps an ended session under its name; a
        // relaunch with that name replaces it. A live one is never touched.
        if out.stderr_str().contains("duplicate session") {
            let dead = match self.dead(&spec.name).await {
                Ok(dead) => dead,
                Err(e) => {
                    if let Some(path) = &env_file {
                        self.remove_env_file(path).await;
                    }
                    return Err(e);
                }
            };
            if dead {
                match self
                    .tmux(&["kill-session", "-t", &format!("={}", spec.name)], None)
                    .await
                {
                    Ok(_) => {}
                    Err(e) => {
                        if let Some(path) = &env_file {
                            self.remove_env_file(path).await;
                        }
                        return Err(e);
                    }
                }
                match self.tmux(&arg_refs, None).await {
                    Ok(o) => out = o,
                    Err(e) => {
                        if let Some(path) = &env_file {
                            self.remove_env_file(path).await;
                        }
                        return Err(e);
                    }
                }
            }
        }
        if let Err(e) = out.check(&format!("starting session {}", spec.name)) {
            if let Some(path) = &env_file {
                self.remove_env_file(path).await;
            }
            return Err(e);
        }
        let pid = self
            .tmux(&["list-panes", "-t", &spec.name, "-F", "#{pane_pid}"], None)
            .await
            .ok()
            .and_then(|out| out.stdout_str().trim().parse().ok());
        Ok(SessionInfo {
            id: SessionId(spec.name.clone()),
            name: spec.name.clone(),
            task: spec.task.clone(),
            alive: true,
            exit_code: None,
            pid,
        })
    }

    /// Over a runtime there is no live stream, so the screen is polled: the
    /// first chunk is the whole history, each later one a repaint of the
    /// visible screen whenever it changed.
    async fn attach(&self, id: &SessionId) -> Result<Box<dyn OutputStream>> {
        let first = self.screen(id, true).await?;
        Ok(Box::new(Poll {
            sessions: self.clone(),
            id: id.clone(),
            first: Some(first.bytes.clone()),
            last: Vec::new(),
            ended: false,
        }))
    }

    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        let buffer = format!("quark-{}", uuid::Uuid::new_v4().simple());
        let target = Self::target(id);
        let out = self
            .tmux(
                &[
                    "load-buffer",
                    "-b",
                    &buffer,
                    "-",
                    ";",
                    "paste-buffer",
                    "-d",
                    "-r",
                    "-b",
                    &buffer,
                    "-t",
                    &target,
                ],
                Some(bytes.to_vec()),
            )
            .await?;
        if missing(&out) {
            return Err(CoreError::NotFound(format!("session {}", id.0)));
        }
        out.check(&format!("typing into session {}", id.0))?;
        Ok(())
    }

    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        let (x, y) = (size.cols.to_string(), size.rows.to_string());
        let target = Self::target(id);
        self.tmux(&["resize-window", "-t", &target, "-x", &x, "-y", &y], None)
            .await?
            .check(&format!("resizing session {}", id.0))?;
        Ok(())
    }

    async fn snapshot(&self, id: &SessionId) -> Result<Snapshot> {
        let target = Self::target(id);
        let out = self
            .tmux(
                &[
                    "display-message",
                    "-p",
                    "-t",
                    &target,
                    "#{pane_width} #{pane_height}",
                    ";",
                    "capture-pane",
                    "-p",
                    "-e",
                    "-J",
                    "-S",
                    "-",
                    "-t",
                    &target,
                ],
                None,
            )
            .await?;
        if missing(&out) {
            return Err(CoreError::NotFound(format!("session {}", id.0)));
        }
        let out = out.check(&format!("reading session {}", id.0))?;
        let split = out
            .stdout
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or(out.stdout.len());
        let head = String::from_utf8_lossy(&out.stdout[..split]).into_owned();
        let mut dims = head.split_whitespace().map(|n| n.parse::<u16>().ok());
        let size = match (dims.next().flatten(), dims.next().flatten()) {
            (Some(cols), Some(rows)) => TermSize { cols, rows },
            _ => TermSize::default(),
        };
        let bytes = out.stdout.get(split + 1..).unwrap_or_default().to_vec();
        Ok(Snapshot { size, bytes })
    }

    async fn kill(&self, id: &SessionId) -> Result<()> {
        let target = format!("={}", id.0);
        let out = self.tmux(&["kill-session", "-t", &target], None).await?;
        if missing(&out) {
            return Ok(());
        }
        out.check(&format!("ending session {}", id.0))?;
        Ok(())
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        let out = self
            .tmux(
                &[
                    "list-panes",
                    "-a",
                    "-F",
                    "#{session_name}|#{pane_dead}|#{pane_dead_status}|#{pane_pid}",
                ],
                None,
            )
            .await?;
        if missing(&out) {
            return Ok(Vec::new());
        }
        let out = out.check("listing sessions")?;
        // A session is a window; its first pane stands for it.
        let mut seen = std::collections::HashSet::new();
        Ok(out
            .stdout_str()
            .lines()
            .filter_map(parse_session)
            .filter(|s| seen.insert(s.id.clone()))
            .collect())
    }
}

/// A polled screen.
struct Screen {
    dead: bool,
    bytes: Vec<u8>,
}

/// `display-message` then `capture-pane` output as a repaint.
fn repaint(out: &[u8]) -> Screen {
    let split = out.iter().position(|b| *b == b'\n').unwrap_or(out.len());
    let head = String::from_utf8_lossy(&out[..split]).into_owned();
    let mut f = head.split_whitespace();
    let dead = f.next() == Some("1");
    let x: u32 = f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let y: u32 = f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut body = out.get(split + 1..).unwrap_or_default();
    // The last line's newline would scroll the screen by one.
    if body.last() == Some(&b'\n') {
        body = &body[..body.len() - 1];
    }
    let mut bytes = b"\x1b[H\x1b[2J\x1b[3J".to_vec();
    for (i, line) in body.split(|b| *b == b'\n').enumerate() {
        if i > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(line);
    }
    bytes.extend_from_slice(format!("\x1b[0m\x1b[{};{}H", y + 1, x + 1).as_bytes());
    Screen { dead, bytes }
}

/// How often an attached tmux session's screen is read again.
pub const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// [`TmuxSessions::attach`]'s stream.
struct Poll {
    sessions: TmuxSessions,
    id: SessionId,
    first: Option<Vec<u8>>,
    last: Vec<u8>,
    ended: bool,
}

#[async_trait]
impl OutputStream for Poll {
    async fn next(&mut self) -> Option<Chunk> {
        if let Some(data) = self.first.take() {
            return Some(Chunk::Bytes { data });
        }
        if self.ended {
            return None;
        }
        loop {
            tokio::time::sleep(POLL_EVERY).await;
            match self.sessions.screen(&self.id, false).await {
                Ok(s) if s.dead => {
                    self.ended = true;
                    return Some(Chunk::Exited { code: None });
                }
                Ok(s) if s.bytes != self.last => {
                    self.last = s.bytes.clone();
                    return Some(Chunk::Bytes { data: s.bytes });
                }
                Ok(_) => {}
                Err(CoreError::NotFound(_)) => {
                    self.ended = true;
                    return Some(Chunk::Exited { code: None });
                }
                // Unknown: the stream breaks off and the viewer opens it
                // again, rather than calling the session over.
                Err(_) => return None,
            }
        }
    }
}

/// One `list-sessions` line. A dead pane's exit status is best effort:
/// tmux sometimes marks a pane dead without ever recording its status or
/// signal, so an exited session can report no code.
fn parse_session(line: &str) -> Option<SessionInfo> {
    let mut f = line.rsplitn(4, '|');
    let pid = f.next()?.parse().ok();
    let status = f.next()?;
    let dead = f.next()? == "1";
    let name = f.next()?;
    Some(SessionInfo {
        id: SessionId(name.to_string()),
        name: name.to_string(),
        task: None,
        alive: !dead,
        exit_code: if dead { status.parse().ok() } else { None },
        pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::host::{Runtime, RuntimeKind};
    use quark_core::session::{SessionSpec, TermSize};
    use quark_core::HostId;
    use std::collections::BTreeMap;

    #[test]
    fn dead_panes_are_exited_with_any_known_code() {
        let s = parse_session("sub-a|0||4242").unwrap();
        assert!(s.alive);
        assert_eq!(s.pid, Some(4242));
        let s = parse_session("sub-a|1||4242").unwrap();
        assert_eq!((s.alive, s.exit_code), (false, None));
        let s = parse_session("sub-a|1|5|4242").unwrap();
        assert_eq!((s.alive, s.exit_code), (false, Some(5)));
        let s = parse_session("a|b|1|0|4242").unwrap();
        assert_eq!((s.name.as_str(), s.exit_code), ("a|b", Some(0)));
    }

    #[test]
    fn screens_repaint_with_the_cursor_put_back() {
        let s = repaint(b"0 3 1\nab\ncd\n");
        assert!(!s.dead);
        assert_eq!(s.bytes, b"\x1b[H\x1b[2J\x1b[3Jab\r\ncd\x1b[0m\x1b[2;4H");
        assert!(repaint(b"1 0 0\n").dead);
    }

    #[test]
    fn names_must_be_plain() {
        assert!(check_name("sub-web_1").is_ok());
        assert!(check_name("a:b").is_err());
        assert!(check_name("a.b").is_err());
        assert!(check_name("").is_err());
    }

    #[test]
    fn pane_words_carry_no_env_value() {
        let words = pane_words(
            &["agent".into(), "--flag".into()],
            Some("/tmp/quark-env-1"),
            false,
        );
        assert_eq!(
            words,
            vec!["set -a; . /tmp/quark-env-1; rm -f -- /tmp/quark-env-1; exec agent --flag"]
        );
        // Bash form: separate words, so tmux hands them to bash
        // directly instead of through /bin/sh.
        let words = pane_words(
            &["bash".into(), "-c".into(), "gh".into()],
            Some("/tmp/quark-env-1"),
            true,
        );
        assert_eq!(
            words,
            vec![
                "bash",
                "-c",
                "set -a; . \"$1\"; rm -f -- \"$1\"; shift; exec \"$@\"",
                "bash",
                "/tmp/quark-env-1",
                "bash",
                "-c",
                "gh",
            ]
        );
        assert_eq!(
            pane_words(&["agent".into()], None, false),
            vec!["exec agent"]
        );
        let content = env_file_content(&[(
            "DATABASE_PASSWORD".to_string(),
            "p'w $HOME `id`\nsecond".to_string(),
        )]);
        assert_eq!(content, "DATABASE_PASSWORD='p'\\''w $HOME `id`\nsecond'\n");
        assert!(valid_shell_name("DATABASE_PASSWORD"));
        assert!(!valid_shell_name("BAD'; rm -rf /; echo '"));
    }

    #[tokio::test]
    async fn create_writes_env_through_stdin_not_arguments() {
        struct Fake {
            cmds: std::sync::Mutex<Vec<Cmd>>,
        }
        #[async_trait]
        impl Runtime for Fake {
            fn kind(&self) -> RuntimeKind {
                RuntimeKind::Local
            }
            fn host(&self) -> &HostId {
                static HOST: std::sync::OnceLock<HostId> = std::sync::OnceLock::new();
                HOST.get_or_init(|| HostId::from("fake"))
            }
            async fn health(&self) -> Result<quark_core::host::Health> {
                Ok(quark_core::host::Health::Healthy)
            }
        }
        #[async_trait]
        impl Exec for Fake {
            async fn run(&self, cmd: &Cmd) -> Result<Output> {
                self.cmds.lock().unwrap().push(cmd.clone());
                Ok(Output {
                    code: Some(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            }
        }
        let fake = Arc::new(Fake {
            cmds: std::sync::Mutex::new(Vec::new()),
        });
        let sessions = TmuxSessions::new(fake.clone());
        let spec = SessionSpec {
            name: "sub-1".into(),
            argv: vec!["agent".into()],
            cwd: std::path::PathBuf::from("/tmp/work"),
            size: TermSize { cols: 80, rows: 24 },
            env: BTreeMap::from([
                ("DATABASE_PASSWORD".to_string(), "pw-'$HOME`id`".to_string()),
                ("QUARK_WORKER_TOKEN".to_string(), "tok-xyz".to_string()),
                (
                    "BASH_FUNC_gh%%".to_string(),
                    "() { /tmp/shim/gh \"$@\"; }".to_string(),
                ),
            ]),
            task: None,
            host: None,
        };
        sessions.create(&spec).await.unwrap();
        let cmds = fake.cmds.lock().unwrap();
        for cmd in cmds.iter() {
            for arg in &cmd.argv {
                assert!(
                    !arg.contains("pw-'$HOME`id`"),
                    "argv holds the password: {arg}"
                );
                assert!(!arg.contains("tok-xyz"), "argv holds the token: {arg}");
            }
            // `-e` is only for the fixed BASH_FUNC_* shim exception.
            for (i, arg) in cmd.argv.iter().enumerate() {
                if arg == "-e" {
                    assert!(
                        cmd.argv[i + 1].starts_with("BASH_FUNC_"),
                        "-e for a non-shim variable: {cmd:?}"
                    );
                }
            }
            assert!(!cmd
                .env
                .values()
                .any(|v| v.contains("pw-") || v.contains("tok-")));
        }
        assert!(
            cmds.iter()
                .any(|c| c.argv.iter().any(|a| a.starts_with("BASH_FUNC_gh%%="))),
            "shim function must ride in -e"
        );
        // The values went in one command's stdin, as shell assignments.
        let stdin = cmds
            .iter()
            .find_map(|c| c.stdin.clone())
            .expect("env file via stdin");
        let stdin = String::from_utf8(stdin).unwrap();
        assert!(
            stdin.contains("DATABASE_PASSWORD='pw-'\\''$HOME`id`'"),
            "{stdin}"
        );
        assert!(stdin.contains("QUARK_WORKER_TOKEN='tok-xyz'"), "{stdin}");
        // And the new-session command sources and deletes the file.
        let new_session = cmds
            .iter()
            .find(|c| c.argv.iter().any(|a| a == "new-session"))
            .expect("new-session");
        // With BASH_FUNC_* present the pane runs through bash as
        // separate words (not one shell string through /bin/sh), which
        // preserves exported functions; the file is still sourced and
        // deleted by the wrapper.
        let tail = &new_session.argv[new_session.argv.len() - 6..];
        assert_eq!(tail[0], "bash");
        assert_eq!(tail[1], "-c");
        assert_eq!(
            tail[2],
            "set -a; . \"$1\"; rm -f -- \"$1\"; shift; exec \"$@\""
        );
        assert_eq!(tail[3], "bash");
        assert!(tail[4].starts_with("/tmp/quark-env-"), "{tail:?}");
        assert_eq!(tail[5], "agent");
        // The sweep ran before any session command.
        assert!(
            cmds.first()
                .is_some_and(|c| c.argv.join(" ").contains("quark-env-*")),
            "stale env files are swept first: {cmds:?}"
        );
    }

    #[tokio::test]
    async fn a_bash_window_keeps_the_exported_shim_function() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
            || !std::path::Path::new("/bin/bash").is_file()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(crate::LocalRuntime::new(HostId::from("local")));
        let socket = format!("quark-test-{}", std::process::id());
        let tmux = TmuxSessions::with_socket(rt, &socket);
        let out_file = dir.path().join("got.txt");
        let spec = SessionSpec {
            task: None,
            name: "shimkeep".into(),
            cwd: dir.path().to_path_buf(),
            argv: vec![
                "bash".into(),
                "-c".into(),
                format!(
                    "gh > {}; printf '%s' \"$MARKER\" >> {}",
                    out_file.display(),
                    out_file.display()
                ),
            ],
            env: BTreeMap::from([
                (
                    "BASH_FUNC_gh%%".to_string(),
                    "() { printf 'shim-gh'; }".to_string(),
                ),
                ("MARKER".to_string(), "-marker".to_string()),
            ]),
            size: TermSize {
                cols: 100,
                rows: 30,
            },
            host: None,
        };
        tmux.create(&spec).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let got = loop {
            if let Ok(got) = std::fs::read_to_string(&out_file) {
                if got.len() == "shim-gh-marker".len() {
                    break got;
                }
            }
            assert!(std::time::Instant::now() < deadline, "pane never wrote");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(got, "shim-gh-marker");
        tmux.kill(&SessionId("shimkeep".into())).await.unwrap();
    }

    #[tokio::test]
    async fn trailing_semicolons_in_arguments_arrive_unchanged() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let words = ["x;", ";", "x\\;", "a; b", "last"];
        for with_env in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let rt = Arc::new(crate::LocalRuntime::new(HostId::from("local")));
            let socket = format!("quark-test-{}-{}", std::process::id(), with_env);
            let tmux = TmuxSessions::with_socket(rt, &socket);
            let out_file = dir.path().join("got.txt");
            let mut argv = vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "printf '%s\\n' \"$1\" \"$2\" \"$3\" \"$4\" \"$5\" > {}",
                    out_file.display()
                ),
                "sh".into(),
            ];
            argv.extend(words.iter().map(|w| w.to_string()));
            let spec = SessionSpec {
                task: None,
                name: "semicolons".into(),
                cwd: dir.path().to_path_buf(),
                argv,
                env: if with_env {
                    BTreeMap::from([("MARKER".to_string(), "present".to_string())])
                } else {
                    BTreeMap::new()
                },
                size: TermSize {
                    cols: 100,
                    rows: 30,
                },
                host: None,
            };
            tmux.create(&spec).await.unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let got = loop {
                if let Ok(got) = std::fs::read_to_string(&out_file) {
                    if got.lines().count() == words.len() {
                        break got;
                    }
                }
                assert!(std::time::Instant::now() < deadline, "pane never wrote");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            };
            let lines: Vec<&str> = got.lines().collect();
            assert_eq!(lines, words, "with_env={with_env}");
            tmux.kill(&SessionId("semicolons".into())).await.unwrap();
        }
    }

    #[tokio::test]
    async fn create_removes_the_env_file_when_new_session_errors() {
        struct Failing {
            cmds: std::sync::Mutex<Vec<Cmd>>,
        }
        #[async_trait]
        impl Runtime for Failing {
            fn kind(&self) -> RuntimeKind {
                RuntimeKind::Local
            }
            fn host(&self) -> &HostId {
                static HOST: std::sync::OnceLock<HostId> = std::sync::OnceLock::new();
                HOST.get_or_init(|| HostId::from("fake"))
            }
            async fn health(&self) -> Result<quark_core::host::Health> {
                Ok(quark_core::host::Health::Healthy)
            }
        }
        #[async_trait]
        impl Exec for Failing {
            async fn run(&self, cmd: &Cmd) -> Result<Output> {
                let is_session = cmd.argv.iter().any(|a| a == "new-session");
                self.cmds.lock().unwrap().push(cmd.clone());
                if is_session {
                    return Err(CoreError::Backend("lost link".into()));
                }
                Ok(Output {
                    code: Some(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            }
        }
        let fake = Arc::new(Failing {
            cmds: std::sync::Mutex::new(Vec::new()),
        });
        let sessions = TmuxSessions::new(fake.clone());
        let spec = SessionSpec {
            name: "sub-1".into(),
            argv: vec!["agent".into()],
            cwd: std::path::PathBuf::from("/tmp/work"),
            size: TermSize { cols: 80, rows: 24 },
            env: BTreeMap::from([("QUARK_WORKER_TOKEN".to_string(), "tok-xyz".to_string())]),
            task: None,
            host: None,
        };
        assert!(sessions.create(&spec).await.is_err());
        let cmds = fake.cmds.lock().unwrap();
        let removed = cmds.iter().any(|c| {
            c.argv.iter().any(|a| a.starts_with("/tmp/quark-env-"))
                && c.argv.join(" ").contains("rm -f -- \"$1\"")
        });
        assert!(removed, "env file must be removed on error: {cmds:?}");
    }
}
