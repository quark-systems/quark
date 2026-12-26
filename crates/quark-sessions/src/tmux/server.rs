//! One-shot commands against Quark's private tmux server.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

/// Session the daemon creates windows in when it starts a server itself.
pub const SESSION_NAME: &str = "quark";
/// Size of windows no client has sized yet.
pub const DEFAULT_COLS: u16 = 120;
pub const DEFAULT_ROWS: u16 = 36;
/// `sun_path` is 104 bytes on macOS and 108 on Linux, including the NUL.
const MAX_SOCKET_PATH: usize = 103;

/// Server settings applied when the daemon starts a workspace server.
/// The global `window-size manual` setting is deliberately absent: it crashes
/// tmux 3.4. Windows switch to manual sizing one by one through
/// `resize-window` instead.
const BASE_CONF: &str = "\
set -g default-terminal tmux-256color
set -g default-size 120x36
set -g history-limit 10000
set -g escape-time 0
set-environment -g COLORTERM truecolor
";

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("tmux socket path is too long ({0} bytes): {1}")]
    SocketPath(usize, PathBuf),
    #[error("tmux {command} failed: {stderr}")]
    Failed { command: String, stderr: String },
    #[error("could not parse tmux output: {0}")]
    Parse(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// A program to start in a new window.
#[derive(Debug, Clone, Default)]
pub struct WindowSpec {
    /// Window name. Workers are found by `session:window` targets, so the
    /// name must be unique in its session.
    pub name: String,
    /// Program and arguments, run directly without a shell when there is
    /// more than one element.
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// One pane, as `list-panes -a` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneInfo {
    pub session_id: String,
    pub window_id: String,
    pub pane_id: String,
    pub pane_index: u32,
    pub cols: u16,
    pub rows: u16,
    /// `session_name:window_name`, the form firstmate records as a task's
    /// endpoint target.
    pub target: String,
}

const PANE_FORMAT: &str = "#{session_id}|#{window_id}|#{pane_id}|#{pane_index}|#{pane_width}|\
#{pane_height}|#{session_name}:#{window_name}";

/// A private tmux server, addressed by socket path (`tmux -S`).
#[derive(Debug, Clone)]
pub struct Server {
    tmux: PathBuf,
    socket: PathBuf,
}

impl Server {
    pub fn new(tmux: impl Into<PathBuf>, socket: impl Into<PathBuf>) -> Result<Self, ServerError> {
        let socket = socket.into();
        let len = socket.as_os_str().len();
        if len > MAX_SOCKET_PATH {
            return Err(ServerError::SocketPath(len, socket));
        }
        Ok(Self {
            tmux: tmux.into(),
            socket,
        })
    }

    pub fn tmux(&self) -> &Path {
        &self.tmux
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn command(&self) -> Command {
        let mut c = Command::new(&self.tmux);
        c.arg("-u").arg("-S").arg(&self.socket);
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        c
    }

    async fn output(&self, mut c: Command, what: &str) -> Result<String, ServerError> {
        let out = c.output().await?;
        if !out.status.success() {
            return Err(ServerError::Failed {
                command: what.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs one tmux command, such as `["kill-pane", "-t", "%3"]`, and
    /// returns its standard output.
    pub async fn run<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Result<String, ServerError> {
        let what = args
            .first()
            .map(|a| a.as_ref().to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut c = self.command();
        c.args(args);
        self.output(c, &what).await
    }

    /// Whether a server is listening on the socket.
    pub async fn is_running(&self) -> bool {
        if !self.socket.exists() {
            return false;
        }
        let mut c = self.command();
        c.arg("list-sessions");
        matches!(c.output().await, Ok(o) if o.status.success())
    }

    /// Every pane on the server, or an empty list when no server runs.
    pub async fn list_panes(&self) -> Result<Vec<PaneInfo>, ServerError> {
        if !self.socket.exists() {
            return Ok(Vec::new());
        }
        let mut tries = 0;
        let out = loop {
            let mut c = self.command();
            c.args(["list-panes", "-a", "-F", PANE_FORMAT]);
            match self.output(c, "list-panes").await {
                Ok(out) => break out,
                Err(ServerError::Failed { stderr, .. }) if no_server(&stderr) => {
                    return Ok(Vec::new())
                }
                // Waited out, so that a caller that starts a window next
                // starts a new server and not one on its way out.
                Err(ServerError::Failed { stderr, .. })
                    if stopping(&stderr) && tries < STOPPING_TRIES =>
                {
                    tries += 1;
                    tokio::time::sleep(STOPPING_RETRY).await;
                }
                Err(e) => return Err(e),
            }
        };
        out.lines()
            .filter(|l| !l.is_empty())
            .map(parse_pane)
            .collect()
    }

    /// Starts the server with its `quark` session, holding one idle shell
    /// window, unless the session already exists.
    pub async fn ensure_session(&self) -> Result<(), ServerError> {
        if self.has_session(SESSION_NAME).await {
            return Ok(());
        }
        self.start_window(&WindowSpec {
            name: SESSION_NAME.into(),
            ..WindowSpec::default()
        })
        .await
        .map(drop)
    }

    /// Starts `spec` in a new window of the `quark` session, starting the
    /// server and the session first when needed. Returns the window's
    /// `session:window` target.
    pub async fn start_window(&self, spec: &WindowSpec) -> Result<String, ServerError> {
        if spec.name.is_empty() || spec.name.contains([':', '.']) {
            return Err(ServerError::Parse(format!(
                "invalid window name {:?}",
                spec.name
            )));
        }
        if let Some(dir) = self.socket.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut c = self.command();
        // A window added to a live session takes the size of the most recent
        // client (`window-size latest`), not `default-size`: with a control
        // client attached (as the hub's rescan leaves one), tmux 3.2 sizes it
        // 80x24, the size it assumes for a client with no terminal. New
        // windows are therefore resized to the default below. The first
        // window is created with `-x`/`-y` and needs no resize.
        let existing = self.has_session(SESSION_NAME).await;
        if !existing {
            // First use of this server: clear env files left by a launch
            // whose daemon was killed before its pane shell could remove
            // one. Only this naming, regular files, owned by this user,
            // older than a few minutes -- a live session's file is fresh.
            if let Some(dir) = self.socket.parent() {
                sweep_stale_env_files(dir);
            }
        }
        if existing {
            c.args(["new-window", "-d", "-t"])
                .arg(format!("{SESSION_NAME}:"));
        } else {
            let conf = self.socket.with_extension("conf");
            std::fs::write(&conf, server_conf())?;
            c.arg("-f").arg(&conf).args([
                "new-session",
                "-d",
                "-s",
                SESSION_NAME,
                "-x",
                &DEFAULT_COLS.to_string(),
                "-y",
                &DEFAULT_ROWS.to_string(),
            ]);
        }
        c.args([
            "-P",
            "-F",
            "#{session_name}:#{window_name}",
            "-n",
            &escape_trailing_semicolon(&spec.name),
        ]);
        if let Some(cwd) = &spec.cwd {
            c.arg("-c")
                .arg(escape_trailing_semicolon(&cwd.display().to_string()));
        }
        // Variables go in a private (0600) file beside the socket,
        // never in `-e` arguments: tmux has no way to set a variable
        // without an argument, so any value in `-e` shows in the tmux
        // client's `ps` line. A project secret's name is the user's
        // choice (`DATABASE_PASSWORD`, `PGPASSWORD`, ...), so guessing
        // which names are secret would leave some exposed; the file
        // holds all of them except the fixed `BASH_FUNC_*` shim
        // exception below, and the pane shell sources it and removes
        // it before running the program, so it is gone the moment the
        // program starts.
        // `BASH_FUNC_*` exported bash functions (Quark's `gh` shim) are
        // the one fixed exception: they cannot be sourced by the pane
        // shell, and their value is a function definition, not a secret.
        // They ride in `-e`; everything else goes in the file.
        let (via_e, filed): (Vec<_>, Vec<_>) = spec
            .env
            .iter()
            .cloned()
            .partition(|(k, _)| k.starts_with("BASH_FUNC_"));
        for (k, _) in &filed {
            if !valid_shell_name(k) {
                return Err(ServerError::Parse(format!(
                    "environment name {k:?} is not a valid shell name"
                )));
            }
        }
        for (k, v) in &via_e {
            c.arg("-e").arg(format!("{k}={v}"));
        }
        // The guard deletes the env file when this function returns for
        // any reason -- a failed or cancelled launch included -- unless
        // the window started, in which case the pane shell has already
        // sourced and removed it and the guard is disarmed.
        let mut guard = None;
        let argv = if filed.is_empty() {
            spec.argv
                .iter()
                .map(|a| escape_trailing_semicolon(a))
                .collect()
        } else {
            let file = write_env_file(&self.socket, &filed)?;
            guard = Some(SecretEnvGuard(file.clone()));
            // A bash wrapper when exported functions ride in `-e` and
            // this machine has bash: dash drops `BASH_FUNC_*` before
            // `exec`, bash keeps them. Without bash the function is
            // unusable anyway, so /bin/sh still runs the session.
            wrapped_argv(&spec.argv, &file, !via_e.is_empty() && bash_available())
        };
        c.args(&argv);
        let target = match self.output(c, "new-window").await {
            Ok(out) => out.trim().to_string(),
            Err(e) => return Err(e),
        };
        if let Some(g) = guard.take() {
            g.disarm();
        }
        if existing {
            self.run(&[
                "resize-window",
                "-t",
                &target,
                "-x",
                &DEFAULT_COLS.to_string(),
                "-y",
                &DEFAULT_ROWS.to_string(),
            ])
            .await?;
        }
        Ok(target)
    }

    async fn has_session(&self, name: &str) -> bool {
        if !self.socket.exists() {
            return false;
        }
        let mut c = self.command();
        c.args(["has-session", "-t"]).arg(format!("={name}"));
        matches!(c.output().await, Ok(o) if o.status.success())
    }

    /// Stops the server and every program in it.
    pub async fn kill(&self) {
        let mut c = self.command();
        c.arg("kill-server");
        let _ = c.output().await;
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

/// Whether bash exists on this machine, for the `BASH_FUNC_*` wrapper.
fn bash_available() -> bool {
    Path::new("/bin/bash").is_file() || Path::new("/usr/bin/bash").is_file()
}

/// The argv that sources `file` (deleting it first thing) and then runs
/// `argv`, or the user's shell when `argv` is empty. `use_bash` picks
/// bash as the wrapper when exported `BASH_FUNC_*` functions ride in
/// `-e`: dash drops them before `exec`, bash preserves them.
fn wrapped_argv(argv: &[String], file: &Path, use_bash: bool) -> Vec<String> {
    let script = if argv.is_empty() {
        "set -a; . \"$1\"; rm -f -- \"$1\"; exec \"${SHELL:-/bin/sh}\""
    } else {
        "set -a; . \"$1\"; rm -f -- \"$1\"; shift; exec \"$@\""
    };
    let shell = if use_bash { "bash" } else { "/bin/sh" };
    let mut out = vec![
        shell.to_string(),
        "-c".to_string(),
        script.to_string(),
        shell.to_string(),
        escape_trailing_semicolon(&file.display().to_string()),
    ];
    out.extend(argv.iter().map(|a| escape_trailing_semicolon(a)));
    out
}

static SECRET_ENV_COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Owns a secret-environment file until the window it was written for
/// has started: dropping it removes the file, so a failed or cancelled
/// launch never leaves tokens beside the socket. The pane shell removes
/// the file itself once the window starts, so [`disarm`](Self::disarm)
/// (called after a successful `new-window`) only stops a redundant
/// delete.
struct SecretEnvGuard(PathBuf);

impl SecretEnvGuard {
    fn disarm(mut self) {
        self.0.clear();
    }
}

impl Drop for SecretEnvGuard {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// Delete stale env files beside the socket: `env-*` regular files,
/// owned by this user, older than a few minutes. Links and other
/// users' files are left alone.
#[cfg(unix)]
fn sweep_stale_env_files(dir: &Path) {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let me = rustix::process::geteuid().as_raw();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with("env-") {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !m.file_type().is_file() || m.uid() != me {
            continue;
        }
        if let Ok(modified) = m.modified() {
            if modified
                .elapsed()
                .is_ok_and(|age| age > std::time::Duration::from_secs(300))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(not(unix))]
fn sweep_stale_env_files(_dir: &Path) {}

/// Writes `env` to a fresh 0600 file beside `socket` and returns it.
/// A name that already exists is retried with the next counter value;
/// any other failure removes the partial file and is returned, so a
/// failed write never leaves a half-written env file behind.
fn write_env_file(socket: &Path, env: &[(String, String)]) -> Result<PathBuf, ServerError> {
    let dir = socket.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    for _ in 0..10 {
        let n = SECRET_ENV_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = dir.join(format!("env-{}-{n}", std::process::id()));
        #[cfg(unix)]
        let mut opts = {
            use std::os::unix::fs::OpenOptionsExt as _;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&file)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ServerError::Io(e)),
            }
        };
        #[cfg(not(unix))]
        let mut opts = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ServerError::Io(e)),
        };
        use std::io::Write as _;
        if let Err(e) = opts.write_all(env_file_content(env).as_bytes()) {
            drop(opts);
            let _ = std::fs::remove_file(&file);
            return Err(ServerError::Io(e));
        }
        return Ok(file);
    }
    Err(ServerError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not make a private file for the window environment",
    )))
}

/// How often, and how far apart, a server that is stopping is asked again.
const STOPPING_TRIES: u32 = 50;
const STOPPING_RETRY: std::time::Duration = std::time::Duration::from_millis(20);

/// What a server answers while it stops, after its last window closed.
fn stopping(stderr: &str) -> bool {
    stderr.contains("server exited")
        || stderr.contains("lost server")
        || stderr.contains("no current target")
}

fn no_server(stderr: &str) -> bool {
    stderr.contains("no server running")
        || stderr.contains("error connecting")
        || stderr.contains("No such file or directory")
}

fn parse_pane(line: &str) -> Result<PaneInfo, ServerError> {
    let bad = || ServerError::Parse(line.to_string());
    let mut f = line.splitn(7, '|');
    let mut next = || f.next().ok_or_else(bad);
    let session_id = next()?.to_string();
    let window_id = next()?.to_string();
    let pane_id = next()?.to_string();
    let pane_index = next()?.parse().map_err(|_| bad())?;
    let cols = next()?.parse().map_err(|_| bad())?;
    let rows = next()?.parse().map_err(|_| bad())?;
    let target = next()?.to_string();
    Ok(PaneInfo {
        session_id,
        window_id,
        pane_id,
        pane_index,
        cols,
        rows,
        target,
    })
}

/// [`BASE_CONF`], plus a UTF-8 character type when the daemon runs without
/// one: panes without a UTF-8 locale mangle non-ASCII input.
fn server_conf() -> String {
    let mut conf = BASE_CONF.to_string();
    let utf8 = ["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|k| {
        std::env::var(k)
            .map(|v| {
                let v = v.to_ascii_lowercase();
                v.contains("utf-8") || v.contains("utf8")
            })
            .unwrap_or(false)
    });
    if !utf8 {
        conf.push_str("set-environment -g LC_CTYPE C.UTF-8\n");
    }
    conf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pane_lines() {
        let p = parse_pane("$0|@3|%7|0|120|36|quark:coord|inator").unwrap();
        assert_eq!(p.session_id, "$0");
        assert_eq!(p.window_id, "@3");
        assert_eq!(p.pane_id, "%7");
        assert_eq!((p.cols, p.rows), (120, 36));
        assert_eq!(p.target, "quark:coord|inator");
        assert!(parse_pane("garbage").is_err());
    }

    #[test]
    fn rejects_long_socket_paths() {
        let long = format!("/tmp/{}", "x".repeat(120));
        assert!(matches!(
            Server::new("tmux", long),
            Err(ServerError::SocketPath(..))
        ));
    }

    #[test]
    fn every_variable_goes_in_the_env_file_not_tmux_arguments() {
        // No name is treated as safe: a user-named project secret such
        // as DATABASE_PASSWORD carries its value the same way as a
        // token. The wrapped argv carries only the file path.
        let file = Path::new("/run/quark/env-1-2");
        let wrapped = wrapped_argv(&["agent".into(), "--flag".into()], file, false);
        assert_eq!(wrapped[0], "/bin/sh");
        assert_eq!(wrapped[3], "/bin/sh");
        assert_eq!(wrapped[4], file.display().to_string());
        assert_eq!(wrapped[5..], ["agent", "--flag"]);
        let joined = wrapped.join(" ");
        assert!(!joined.contains("pw-123") && !joined.contains("tok-123"));
        assert!(!joined.contains("-e "));
        assert!(wrapped[2].contains("rm -f"));
        // With exported functions, the wrapper is bash (dash drops them).
        let wrapped = wrapped_argv(&["bash".into()], file, true);
        assert_eq!(wrapped[0], "bash");
        // Empty argv falls back to the user's shell, still sourced.
        let wrapped = wrapped_argv(&[], file, false);
        assert_eq!(wrapped.len(), 5);
        assert!(wrapped[2].contains("SHELL"));
        // Only valid shell names may be pasted into the env file.
        assert!(valid_shell_name("DATABASE_PASSWORD"));
        assert!(valid_shell_name("_x1"));
        assert!(!valid_shell_name("1BAD"));
        assert!(!valid_shell_name("BAD-NAME"));
        assert!(!valid_shell_name("BAD'; rm -rf /; echo '"));
        assert!(!valid_shell_name(""));
    }

    #[test]
    fn env_file_quotes_values_exactly() {
        let content = env_file_content(&[
            (
                "DATABASE_PASSWORD".into(),
                "a'b $HOME `id`\nsecond line".into(),
            ),
            ("PLAIN".into(), "x".into()),
        ]);
        assert_eq!(
            content,
            "DATABASE_PASSWORD='a'\\''b $HOME `id`\nsecond line'\nPLAIN='x'\n"
        );
        // Sourcing it under sh gives the values back, byte for byte.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("env");
        std::fs::write(&file, &content).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(". \"$1\"; printf '%s|%s' \"$DATABASE_PASSWORD\" \"$PLAIN\"")
            .arg("sh")
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "a'b $HOME `id`\nsecond line|x"
        );
    }

    #[tokio::test]
    async fn a_failed_launch_removes_the_secret_env_file() {
        let dir = tempfile::tempdir().unwrap();
        // A tmux that always fails: `has-session` answers false, and
        // `new-window` errors, so no pane shell ever runs.
        let fake = dir.path().join("tmux");
        std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let server = Server::new(&fake, dir.path().join("tmux.sock")).unwrap();
        let spec = WindowSpec {
            name: "doomed".into(),
            argv: vec!["sh".into(), "-c".into(), "true".into()],
            cwd: None,
            env: vec![("QUARK_WORKER_TOKEN".into(), "tok-xyz".into())],
        };
        assert!(server.start_window(&spec).await.is_err());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("env-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "secret env file left behind: {leftovers:?}"
        );
    }

    #[test]
    fn sweep_removes_only_old_env_files_of_this_naming() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("env-111-1");
        std::fs::write(&old, "secret").unwrap();
        let fresh = dir.path().join("env-222-2");
        std::fs::write(&fresh, "secret").unwrap();
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, "secret").unwrap();
        let link = dir.path().join("env-333-3");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        // Age only `old` (and its target) by touching mtime back.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        std::fs::set_times(&old, std::fs::FileTimes::new().set_modified(past)).unwrap();
        sweep_stale_env_files(dir.path());
        assert!(!old.exists(), "old env file should be swept");
        assert!(fresh.exists(), "a fresh env file belongs to a live session");
        assert!(other.exists(), "other files are not ours to delete");
        assert!(link.is_symlink(), "links are never followed or removed");
    }

    #[tokio::test]
    async fn no_tmux_argument_contains_an_env_value() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = dir.path().join("recorded.txt");
        // A tmux stand-in that records every argument it is given, then
        // fails `new-window` (so the env file must be cleaned up too).
        let fake = dir.path().join("tmux");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in *' has-session '*) exit 0;; esac\nexit 1\n",
                recorded.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let socket = dir.path().join("tmux.sock");
        // `has_session` answers from the socket's existence alone.
        std::fs::write(&socket, "").unwrap();
        let server = Server::new(&fake, socket).unwrap();
        let env = vec![
            ("DATABASE_PASSWORD".into(), "pw-'$HOME`id`".into()),
            ("QUARK_WORKER_TOKEN".into(), "tok-xyz".into()),
            ("PLAIN".into(), "plain-1".into()),
        ];
        let spec = WindowSpec {
            name: "recorded".into(),
            argv: vec!["sh".into(), "-c".into(), "true".into()],
            cwd: None,
            env,
        };
        assert!(server.start_window(&spec).await.is_err());
        let args = std::fs::read_to_string(&recorded).unwrap();
        for value in ["pw-'$HOME`id`", "tok-xyz", "plain-1"] {
            assert!(
                !args.contains(value),
                "tmux argument holds {value:?}:\n{args}"
            );
        }
        assert!(!args.lines().any(|l| l == "-e"), "tmux got -e:\n{args}");
        assert!(
            args.contains("new-session") || args.contains("new-window"),
            "no session command was recorded:\n{args}"
        );
    }

    #[tokio::test]
    async fn the_gh_shim_function_goes_via_tmux_e_not_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = dir.path().join("recorded.txt");
        let fake = dir.path().join("tmux");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in *' has-session '*) exit 0;; esac\nexit 1\n",
                recorded.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let socket = dir.path().join("tmux.sock");
        std::fs::write(&socket, "").unwrap();
        let server = Server::new(&fake, socket).unwrap();
        let spec = WindowSpec {
            name: "shimtest".into(),
            argv: vec!["sh".into(), "-c".into(), "true".into()],
            cwd: None,
            env: vec![
                (
                    "BASH_FUNC_gh%%".into(),
                    "() { /tmp/shim/gh \"$@\"; }".into(),
                ),
                ("QUARK_WORKER_TOKEN".into(), "tok-xyz".into()),
            ],
        };
        assert!(server.start_window(&spec).await.is_err());
        let args = std::fs::read_to_string(&recorded).unwrap();
        assert!(
            args.contains("BASH_FUNC_gh%%=() { /tmp/shim/gh \"$@\"; }"),
            "shim function must ride in -e:\n{args}"
        );
        assert!(
            !args.contains("tok-xyz"),
            "token in tmux arguments:\n{args}"
        );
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
        // Each word ends in `;` (or is `;`) and is followed by one more
        // argument: unescaped, tmux would cut the command at the `;`
        // and run the next word as its own command.
        let words = ["x;", ";", "x\\;", "a; b", "last"];
        for with_env in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let server = Server::new("tmux", dir.path().join("tmux.sock")).unwrap();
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
            let spec = WindowSpec {
                name: "semicolons".into(),
                argv,
                cwd: Some(dir.path().to_path_buf()),
                env: if with_env {
                    vec![("MARKER".into(), "present".into())]
                } else {
                    vec![]
                },
            };
            server.start_window(&spec).await.unwrap();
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
            server.kill().await;
        }
    }

    #[tokio::test]
    async fn a_bash_window_keeps_the_exported_shim_function() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
            || !Path::new("/bin/bash").is_file()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new("tmux", dir.path().join("tmux.sock")).unwrap();
        let out_file = dir.path().join("got.txt");
        let spec = WindowSpec {
            name: "shimkeep".into(),
            argv: vec![
                "bash".into(),
                "-c".into(),
                format!(
                    "gh > {}; printf '%s' \"$MARKER\" >> {}",
                    out_file.display(),
                    out_file.display()
                ),
            ],
            cwd: Some(dir.path().to_path_buf()),
            env: vec![
                ("BASH_FUNC_gh%%".into(), "() { printf 'shim-gh'; }".into()),
                ("MARKER".into(), "-marker".into()),
            ],
        };
        server.start_window(&spec).await.unwrap();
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
        server.kill().await;
    }

    #[tokio::test]
    async fn a_window_gets_env_values_exactly_including_special_characters() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new("tmux", dir.path().join("tmux.sock")).unwrap();
        let out_file = dir.path().join("got.txt");
        let password = "p'w $HOME `id`\nsecond line";
        let spec = WindowSpec {
            name: "specialchars".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "printf '%s' \"$DATABASE_PASSWORD\" > {}; sleep 1",
                    out_file.display()
                ),
            ],
            cwd: Some(dir.path().to_path_buf()),
            env: vec![("DATABASE_PASSWORD".into(), password.into())],
        };
        server.start_window(&spec).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let got = loop {
            if let Ok(got) = std::fs::read_to_string(&out_file) {
                if got.len() == password.len() {
                    break got;
                }
            }
            assert!(std::time::Instant::now() < deadline, "pane never wrote");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(got, password);
        server.kill().await;
    }

    #[tokio::test]
    async fn a_window_gets_secret_env_without_it_on_the_command_line() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tmux.sock");
        let server = Server::new("tmux", &socket).unwrap();
        let out_file = dir.path().join("got.txt");
        let spec = WindowSpec {
            name: "secrettest".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "printf '%s' \"$QUARK_WORKER_TOKEN\" > {}; printf '%s' \"$PLAIN\" >> {}; sleep 1",
                    out_file.display(),
                    out_file.display()
                ),
            ],
            cwd: Some(dir.path().to_path_buf()),
            env: vec![
                ("QUARK_WORKER_TOKEN".into(), "tok-xyz".into()),
                ("PLAIN".into(), "plain-1".into()),
            ],
        };
        server.start_window(&spec).await.unwrap();
        // The secret file is removed by the pane shell before the program
        // runs; wait for the program to write its result.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let got = loop {
            if let Ok(got) = std::fs::read_to_string(&out_file) {
                if got.len() == "tok-xyzplain-1".len() {
                    break got;
                }
            }
            assert!(std::time::Instant::now() < deadline, "pane never wrote");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(got, "tok-xyzplain-1");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("env-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "secret env file left behind: {leftovers:?}"
        );
        server.kill().await;
    }
}
