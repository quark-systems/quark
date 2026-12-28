//! Linux bubblewrap argv.
//!
//! The root is bound read-only, `/dev` is the host's (so ptys and the
//! controlling terminal keep working inside tmux), `/proc` is fresh for the
//! new pid namespace, and `/tmp` and `/var/tmp` stay writable. Writable
//! paths are then bound read-write and readable carve-outs read-only on top,
//! so a carve-out wins inside a writable tree. With network off the process
//! gets its own network namespace, which has only a loopback device.

use std::path::{Path, PathBuf};

use crate::policy::Resolved;

/// Writable on every host, as on macOS.
const TEMP_DIRS: [&str; 2] = ["/tmp", "/var/tmp"];

fn base() -> Vec<String> {
    [
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--ro-bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    .map(String::from)
    .to_vec()
}

/// The flags [`argv`] uses, running `true`, to check bwrap works here.
pub(crate) fn probe_args() -> Vec<String> {
    let mut a = base();
    a.extend(["--unshare-net", "--", "true"].map(String::from));
    a
}

/// `bwrap` and its flags, up to and including `--`; the command follows.
pub(crate) fn argv(exe: &Path, r: &Resolved) -> Vec<String> {
    let mut a = vec![exe.display().to_string()];
    a.extend(base());
    let temps = TEMP_DIRS
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_dir() && !r.writable.contains(p));
    for p in temps.chain(r.writable.iter().cloned()) {
        bind(&mut a, "--bind", &p);
    }
    for p in &r.readable {
        bind(&mut a, "--ro-bind", p);
    }
    if !r.network {
        a.push("--unshare-net".into());
    }
    a.push("--chdir".into());
    a.push(r.cwd.display().to_string());
    a.push("--".into());
    a
}

/// Caller choices for the process-only mode. Off unless asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessOnlyOptions {
    /// `--die-with-parent`: SIGKILL the whole namespace when bwrap's
    /// parent dies. Off by default, deliberately: bubblewrap ties this
    /// to the *thread* that started the process (via `PR_SET_PDEATHSIG`,
    /// man bwrap 0.6.1 and upstream 0.13.1), not only to the process.
    /// Quark starts sessions on a blocking thread that goes away after
    /// about 10 seconds idle, so with the flag on every worker would be
    /// killed shortly after launch. Only a caller that starts the
    /// process on a thread that outlives the worker may ask for it.
    pub die_with_parent: bool,
}

/// `bwrap` flags for the process-only mode, up to and including `--`;
/// the command follows. Only the process list is separated: a new PID
/// namespace with a fresh `/proc`. The root stays bound read-write,
/// `/dev` is the host's, and no writable-path list is imposed, so
/// files and network behave exactly as in the default `Native` mode.
/// Nothing else is unshared: no new IPC, UTS, cgroup or
/// network namespace, and no `--new-session` (the session backends
/// already `setsid` before `bwrap`; a new session would detach the
/// controlling terminal a tmux pane needs, and the agent must stay
/// in the wrapper's process group so a group signal reaches it).
///
/// `--unshare-user` is explicit: without it a non-root caller cannot
/// create a PID namespace at all when `bwrap` is not installed setuid
/// root, and the behaviour should not depend on how it was installed.
///
/// `ssh_dests` are the destinations of `--ro-bind-data` binds whose
/// file descriptors the caller opens and passes as extra fds
/// (3, 4, … in order). See [`ssh_config_binds`].
///
/// The exit code needs no translation: man bwrap's EXIT STATUS says
/// `bwrap` returns the exit status of the initial application process
/// (pid 2 in the sandbox), and the caller wraps the whole thing so
/// HUP/TERM/INT are ignored by `bwrap` and reset for the agent
/// (see [`HostIsolation::wrap_process_only`](crate::HostIsolation::wrap_process_only)).
pub fn process_only_argv(
    exe: &Path,
    cwd: &Path,
    opts: ProcessOnlyOptions,
    ssh_dests: &[PathBuf],
) -> Vec<String> {
    let mut a = vec![exe.display().to_string()];
    if opts.die_with_parent {
        a.push("--die-with-parent".into());
    }
    a.extend(
        [
            "--unshare-user",
            "--unshare-pid",
            "--bind",
            "/",
            "/",
            "--dev-bind",
            "/dev",
            "/dev",
            "--proc",
            "/proc",
        ]
        .map(String::from),
    );
    for (i, dest) in ssh_dests.iter().enumerate() {
        a.extend([
            "--perms".into(),
            "0444".into(),
            "--ro-bind-data".into(),
            (3 + i).to_string(),
            dest.display().to_string(),
        ]);
    }
    a.push("--chdir".into());
    a.push(cwd.display().to_string());
    a.push("--".into());
    a
}

/// The process-only flags, running a check that fails unless the host
/// process `host_pid` is invisible inside. Exit 3 means the host pid
/// was visible; exit 4 means `/proc` was not fresh (no pid 1). Any
/// other non-zero exit means `bwrap` itself failed.
pub(crate) fn process_only_probe_args(exe: &Path, host_pid: u32) -> Vec<String> {
    let mut a = process_only_argv(exe, Path::new("/"), ProcessOnlyOptions::default(), &[]);
    a.extend([
        "/bin/sh".into(),
        "-c".into(),
        format!("test -d /proc/1 || exit 4; test ! -e /proc/{host_pid} || exit 3"),
        "--".into(),
    ]);
    a
}

/// One ssh client configuration file to present inside the wrapper
/// as user-owned and read-only: `file` is open (checked on the
/// opened file, never by path alone) and is handed to `bwrap` as an
/// extra fd; `dest` is the path it is bound over.
pub struct SshConfigBind {
    pub file: std::fs::File,
    pub dest: PathBuf,
}

const SSH_INCLUDE_DEPTH: usize = 3;
const SSH_MAX_FILE: u64 = 1_048_576;

/// ssh client configuration files the wrapper must re-present.
///
/// In the user namespace root-owned files appear owned by `nobody`,
/// and ssh refuses a configuration file it does not find owned by
/// the user or root. Only the files ssh *includes* need the fix:
/// `/etc/ssh/ssh_config` itself is accepted as-is (tried: binding
/// only the included file makes `ssh -G` work). So this follows
/// every `Include` line in `/etc/ssh/ssh_config` — including lines
/// after `Host` and `Match` lines (ssh opens Includes after `Host`
/// even when it does not match, and inside a `Match` block only
/// when it applies; following all of them is harmless, stopping at
/// the first `Match` would leave a file out) — through absolute and
/// relative paths, globs and symlinks, to [`SSH_INCLUDE_DEPTH`].
///
/// A file is handed in only if ssh would accept it outside: a
/// regular file owned by root or by the user, not writable by group
/// or others, checked on the opened file. A file that fails stays
/// as it is, so ssh still refuses it — never weaken ssh's checks.
/// Never a key, never `sshd_config*`, never `~/.ssh`.
pub fn ssh_config_binds() -> Vec<SshConfigBind> {
    let mut out = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    collect_ssh_includes(Path::new("/etc/ssh/ssh_config"), 0, &mut seen, &mut out);
    out
}

fn collect_ssh_includes(
    path: &Path,
    depth: usize,
    seen: &mut Vec<PathBuf>,
    out: &mut Vec<SshConfigBind>,
) {
    if depth >= SSH_INCLUDE_DEPTH {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line
            .strip_prefix("Include")
            .or_else(|| line.strip_prefix("include"))
        else {
            continue;
        };
        for pattern in rest.split_whitespace() {
            for candidate in expand_include(path, pattern) {
                let Ok(canon) = std::fs::canonicalize(&candidate) else {
                    continue;
                };
                if seen.contains(&canon) {
                    continue;
                }
                seen.push(canon);
                if let Some(bind) = open_ssh_config(&candidate) {
                    out.push(bind);
                }
                collect_ssh_includes(&candidate, depth + 1, seen, out);
            }
        }
    }
}

fn expand_include(from: &Path, pattern: &str) -> Vec<PathBuf> {
    let p = Path::new(pattern);
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        from.parent().unwrap_or(Path::new("/")).join(p)
    };
    if !pattern.contains(['*', '?']) {
        return vec![p];
    }
    let Some(dir) = p.parent() else {
        return Vec::new();
    };
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut hits: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| glob_match(name, n))
        })
        .collect();
    hits.sort();
    hits
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn open_ssh_config(path: &Path) -> Option<SshConfigBind> {
    let file = std::fs::File::open(path).ok()?;
    use std::os::unix::fs::MetadataExt;
    let md = file.metadata().ok()?;
    let uid = libc_getuid();
    if !md.is_file()
        || (md.uid() != 0 && md.uid() != uid)
        || md.mode() & 0o022 != 0
        || md.size() > SSH_MAX_FILE
    {
        return None;
    }
    Some(SshConfigBind {
        file,
        dest: path.to_path_buf(),
    })
}

fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

fn bind(a: &mut Vec<String>, flag: &str, p: &Path) {
    let p = p.display().to_string();
    a.extend([flag.to_string(), p.clone(), p]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carve_outs_follow_writable_binds() {
        let r = Resolved {
            cwd: "/w".into(),
            writable: vec!["/w".into(), "/cache".into()],
            readable: vec!["/w/.git".into()],
            network: false,
        };
        let a = argv(Path::new("/usr/bin/bwrap"), &r).join(" ");
        assert!(a.starts_with("/usr/bin/bwrap --die-with-parent"));
        let w = a.find("--bind /w /w").unwrap();
        let c = a.find("--bind /cache /cache").unwrap();
        let ro = a.find("--ro-bind /w/.git /w/.git").unwrap();
        assert!(w < c && c < ro);
        assert!(a.ends_with("--unshare-net --chdir /w --"));
    }

    #[test]
    fn process_only_separates_only_processes() {
        let a = process_only_argv(
            Path::new("/usr/bin/bwrap"),
            Path::new("/w"),
            ProcessOnlyOptions::default(),
            &[],
        );
        assert_eq!(
            a,
            [
                "/usr/bin/bwrap",
                "--unshare-user",
                "--unshare-pid",
                "--bind",
                "/",
                "/",
                "--dev-bind",
                "/dev",
                "/dev",
                "--proc",
                "/proc",
                "--chdir",
                "/w",
                "--",
            ]
        );
        // No file, network, IPC, host-name, cgroup or session changes,
        // and --die-with-parent is off unless the caller asks for it.
        for absent in [
            "--die-with-parent",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-net",
            "--unshare-cgroup",
            "--unshare-cgroup-try",
            "--unshare-all",
            "--new-session",
            "--ro-bind",
        ] {
            assert!(!a.contains(&absent.to_string()), "{absent}");
        }
    }

    #[test]
    fn process_only_die_with_parent_only_when_asked() {
        let a = process_only_argv(
            Path::new("bwrap"),
            Path::new("/w"),
            ProcessOnlyOptions {
                die_with_parent: true,
            },
            &[],
        );
        assert_eq!(a[1], "--die-with-parent");
        assert_eq!(a[2], "--unshare-user");
    }

    #[test]
    fn process_only_ssh_binds_use_extra_fds_in_order() {
        let a = process_only_argv(
            Path::new("bwrap"),
            Path::new("/w"),
            ProcessOnlyOptions::default(),
            &[
                PathBuf::from("/etc/ssh/ssh_config.d/a.conf"),
                PathBuf::from("/etc/crypto-policies/b.conf"),
            ],
        );
        let joined = a.join(" ");
        assert!(joined.contains("--perms 0444 --ro-bind-data 3 /etc/ssh/ssh_config.d/a.conf"));
        assert!(joined.contains("--perms 0444 --ro-bind-data 4 /etc/crypto-policies/b.conf"));
        assert!(joined.find("--ro-bind-data 4").unwrap() < joined.find("--chdir").unwrap());
    }

    #[test]
    fn process_only_probe_checks_the_host_pid_is_invisible() {
        let a = process_only_probe_args(Path::new("/usr/bin/bwrap"), 4242);
        let joined = a.join(" ");
        assert!(joined.contains("--unshare-pid --bind / /"));
        assert!(joined.contains("/proc/4242"));
        assert!(!joined.contains("--die-with-parent"));
    }

    #[test]
    fn ssh_includes_are_followed_after_match_and_writable_files_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ssh_config");
        let good = dir.path().join("good.conf");
        let bad = dir.path().join("bad.conf");
        std::fs::write(&good, "Host *\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&bad, "Host *\n").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o666)).unwrap();
        std::fs::write(
            &root,
            format!(
                "Match user nobody\n  Include {}\nInclude {}\n",
                good.display(),
                bad.display()
            ),
        )
        .unwrap();
        let mut seen = Vec::new();
        let mut out = Vec::new();
        collect_ssh_includes(&root, 0, &mut seen, &mut out);
        assert_eq!(out.len(), 1, "only the acceptable file is handed in");
        assert_eq!(out[0].dest, good);
    }

    #[test]
    fn glob_match_star_and_question() {
        assert!(glob_match("*.conf", "50-rex.conf"));
        assert!(!glob_match("*.conf", "50-rex.txt"));
        assert!(glob_match("50-?.conf", "50-a.conf"));
        assert!(!glob_match("50-?.conf", "50-ab.conf"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn network_on_keeps_the_host_namespace() {
        let r = Resolved {
            cwd: "/w".into(),
            writable: vec!["/w".into()],
            readable: vec![],
            network: true,
        };
        assert!(!argv(Path::new("bwrap"), &r).contains(&"--unshare-net".to_string()));
    }
}
