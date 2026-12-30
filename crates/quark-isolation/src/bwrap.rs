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

/// The outer shell's script. Arguments: the `bwrap` executable,
/// the number of ssh paths, the paths, then the `bwrap` flags and
/// the command. It ignores HUP/TERM/INT/QUIT, opens each ssh path
/// (fds 3, 4, …; a file that has gone since is skipped, not
/// fatal), inserts a `--perms 0444 --ro-bind-data` argument for
/// each opened file just after the `bwrap` argument, then execs
/// the rest. Paths come as arguments, never pasted into the
/// script. dash knows only one-digit descriptors, so at most
/// [`MAX_SSH_BINDS`] files.
pub const OUTER_SCRIPT: &str = r#"trap "" HUP TERM INT QUIT
__quark_iso_unset_all() {
  unset __quark_iso_exe __quark_iso_n __quark_iso_i __quark_iso_f __quark_iso_a \
    __quark_iso_remaining __quark_iso_done __quark_iso_fd __quark_iso_path \
    __quark_iso_p3 __quark_iso_p4 __quark_iso_p5 __quark_iso_p6 \
    __quark_iso_p7 __quark_iso_p8 __quark_iso_p9
}
__quark_iso_unset_all
__quark_iso_exe=$1; shift
__quark_iso_n=$1; shift
__quark_iso_i=3
while [ "$__quark_iso_n" -gt 0 ]; do
  __quark_iso_f=$1; shift; __quark_iso_n=$((__quark_iso_n - 1))
  if [ "$__quark_iso_i" -le 9 ] && [ -r "$__quark_iso_f" ] && command eval "exec $__quark_iso_i<\"\$__quark_iso_f\"" 2>/dev/null; then
    eval "__quark_iso_p$__quark_iso_i=\$__quark_iso_f"
    __quark_iso_i=$((__quark_iso_i + 1))
  fi
done
# Replace the --quark-ssh-binds marker with the binds, in fd order.
__quark_iso_remaining=$#
__quark_iso_done=
while [ "$__quark_iso_remaining" -gt 0 ]; do
  __quark_iso_remaining=$((__quark_iso_remaining - 1))
  __quark_iso_a=$1; shift
  if [ "$__quark_iso_a" = "--quark-ssh-binds" ] && [ -z "$__quark_iso_done" ]; then
    __quark_iso_done=1
    for __quark_iso_fd in 3 4 5 6 7 8 9; do
      eval "__quark_iso_path=\${__quark_iso_p$__quark_iso_fd-}"
      if [ -n "$__quark_iso_path" ]; then
        set -- "$@" --perms 0444 --ro-bind-data "$__quark_iso_fd" "$__quark_iso_path"
      fi
    done
  else
    set -- "$@" "$__quark_iso_a"
  fi
done
set -- "$__quark_iso_exe" "$@"
__quark_iso_unset_all
exec "$@"
"#;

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
/// ssh files are not bound here: the outer `sh` (see
/// [`HostIsolation::wrap_process_only`](crate::HostIsolation::wrap_process_only))
/// opens them itself and inserts the `--perms 0444 --ro-bind-data`
/// arguments, because workers start through tmux or quark-ptyd, which
/// take a command line, not descriptors.
///
/// Exit status: `bwrap` returns the initial application process's
/// exit status (man bwrap, EXIT STATUS); an agent ended by a signal
/// shows as 128 + the signal number, as with a shell.
pub fn process_only_argv(exe: &Path, cwd: &Path, opts: ProcessOnlyOptions) -> Vec<String> {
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
    a.push("--chdir".into());
    a.push(cwd.display().to_string());
    a.push("--".into());
    a
}

/// The process-only flags, running `true`: the first probe of
/// [`check_process_only`](crate::check_process_only), asking only
/// for the namespaces and mounts `process_only_argv` itself uses.
pub(crate) fn process_only_probe_command(exe: &Path) -> Vec<String> {
    let mut a = process_only_argv(exe, Path::new("/"), ProcessOnlyOptions::default());
    a.push("/bin/true".into());
    a
}

/// The process-only flags, running a check that the PID namespace
/// is new: inside, `readlink /proc/self/ns/pid` must differ from
/// the host's (passed as `$1`), and `/proc/1/ns/pid` inside must be
/// the same namespace as `/proc/self/ns/pid` inside (a fresh
/// `/proc` for this namespace). Exit 3 means the host namespace
/// was seen; exit 4 means `/proc` was not fresh; exits 5 and 6
/// mean `/proc/self/ns/pid` and `/proc/1/ns/pid` could not be
/// read, in that order, so a wrapper that made no namespace is
/// still reported as the host namespace even when `/proc/1` is
/// unreadable. Any other non-zero exit means `bwrap` itself
/// failed.
pub(crate) fn process_only_probe_args(exe: &Path, host_ns: &str) -> Vec<String> {
    let mut a = process_only_argv(exe, Path::new("/"), ProcessOnlyOptions::default());
    a.extend([
        "/bin/sh".into(),
        "-c".into(),
        "self_ns=$(readlink /proc/self/ns/pid) || exit 5; \
         [ -n \"$self_ns\" ] || exit 5; \
         [ \"$self_ns\" != \"$1\" ] || exit 3; \
         one_ns=$(readlink /proc/1/ns/pid) || exit 6; \
         [ -n \"$one_ns\" ] || exit 6; \
         [ \"$one_ns\" = \"$self_ns\" ] || exit 4"
            .into(),
        "--".into(),
        host_ns.into(),
    ]);
    a
}

/// The most ssh files the outer `sh` can hand to `bwrap`: dash
/// knows only one-digit descriptors, so fds 3 to 9.
pub const MAX_SSH_BINDS: usize = 7;

#[cfg(target_os = "linux")]
mod ssh {
    use std::path::{Path, PathBuf};

    /// ssh client configuration files to re-present inside the wrapper
    /// (as paths, checked just before the launch). In the user
    /// namespace root-owned files appear owned by `nobody`, and ssh
    /// refuses a configuration file it does not find owned by the user
    /// or root. Only the files ssh *includes* need the fix:
    /// `/etc/ssh/ssh_config` itself is accepted as-is (tried: binding
    /// only the included file makes `ssh -G` work).
    ///
    /// Every `Include` line in `/etc/ssh/ssh_config` is followed —
    /// including lines after `Host` and `Match` lines (ssh opens
    /// Includes after `Host` even when it does not match, and inside a
    /// `Match` block only when it applies; following all of them is
    /// harmless, stopping at the first `Match` would leave a file out)
    /// — through absolute and relative paths (relative paths are
    /// relative to `/etc/ssh`, per ssh_config(5), also inside an
    /// included file), globs and symlinks, to [`SSH_INCLUDE_DEPTH`].
    /// The keyword is case-insensitive and may be followed by `=`;
    /// arguments may be quoted.
    ///
    /// A path is handed in only if ssh would accept it outside: a
    /// regular file owned by root or by the user, not writable by
    /// group or others. The file's type is looked at before opening
    /// it (opening a pipe would hang). A path that fails stays as it
    /// is, so ssh still refuses it — never weaken ssh's checks.
    /// Never a key, never `sshd_config*`, never `~/.ssh`.
    pub(crate) fn ssh_config_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut seen: Vec<PathBuf> = Vec::new();
        collect_ssh_includes(Path::new("/etc/ssh/ssh_config"), 0, &mut seen, &mut out);
        out
    }

    const SSH_INCLUDE_DEPTH: usize = 3;
    const SSH_MAX_FILE: u64 = 1_048_576;

    fn collect_ssh_includes(
        path: &Path,
        depth: usize,
        seen: &mut Vec<PathBuf>,
        out: &mut Vec<PathBuf>,
    ) {
        if depth >= SSH_INCLUDE_DEPTH {
            return;
        }
        // Only regular files are opened; type first, so a pipe or a
        // device is never opened and blocks the check.
        let Some(text) = read_regular_file(path) else {
            return;
        };
        for line in text.lines() {
            let Some(rest) = include_rest(line) else {
                continue;
            };
            for pattern in split_arguments(rest) {
                for candidate in expand_include(&pattern) {
                    let Ok(canon) = std::fs::canonicalize(&candidate) else {
                        continue;
                    };
                    if seen.contains(&canon) {
                        continue;
                    }
                    seen.push(canon.clone());
                    // Hand in the resolved path: an absolute symlink
                    // as the destination makes bwrap fail ("Can't
                    // create file at ..."), and ssh reaches the file
                    // through the link either way.
                    if ssh_acceptable(&canon) {
                        out.push(canon.clone());
                    }
                    collect_ssh_includes(&canon, depth + 1, seen, out);
                }
            }
        }
    }

    /// The arguments after an `Include` keyword, or `None`. The
    /// keyword is case-insensitive and may be followed by whitespace,
    /// `=`, or both.
    fn include_rest(line: &str) -> Option<&str> {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        if !line
            .get(..7)
            .is_some_and(|k| k.eq_ignore_ascii_case("include"))
        {
            return None;
        }
        let rest = &line[7..];
        match rest.chars().next()? {
            ' ' | '\t' | '=' => Some(rest.trim_start_matches([' ', '\t', '='])),
            _ => None,
        }
    }

    /// Whitespace-separated arguments, double-quoted arguments kept
    /// whole (`\"` and `\\` inside quotes unescape).
    fn split_arguments(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    while let Some(c) = chars.next() {
                        if c == '\\' && matches!(chars.peek(), Some('\\' | '"')) {
                            cur.push(chars.next().unwrap());
                        } else if c == '"' {
                            break;
                        } else {
                            cur.push(c);
                        }
                    }
                }
                ' ' | '\t' => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    fn expand_include(pattern: &str) -> Vec<PathBuf> {
        let p = Path::new(pattern);
        let p = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new("/etc/ssh").join(p)
        };
        expand_components(&p)
    }

    /// Expand wildcards in every path component, not just the last
    /// (`/etc/ssh/vendors/*/client.conf` is a real shape).
    fn expand_components(path: &Path) -> Vec<PathBuf> {
        let mut comps: Vec<_> = path.components().collect();
        let prefix = match comps.first() {
            Some(std::path::Component::RootDir) => {
                comps.remove(0);
                PathBuf::from("/")
            }
            _ => PathBuf::new(),
        };
        expand_rest(prefix, comps)
    }

    fn expand_rest(mut prefix: PathBuf, comps: Vec<std::path::Component<'_>>) -> Vec<PathBuf> {
        let Some((first, rest)) = comps.split_first() else {
            return vec![prefix];
        };
        let Some(name) = first.as_os_str().to_str() else {
            return Vec::new();
        };
        if !name.contains(['*', '?', '[']) {
            prefix.push(name);
            return expand_rest(prefix, rest.to_vec());
        }
        let Ok(entries) = std::fs::read_dir(if prefix.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &prefix
        }) else {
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
        hits.into_iter()
            .flat_map(|hit| expand_rest(hit, rest.to_vec()))
            .collect()
    }

    fn glob_match(pattern: &str, name: &str) -> bool {
        // A name starting with `.` is matched only by a pattern
        // starting with `.`.
        if name.starts_with('.') && !pattern.starts_with('.') {
            return false;
        }
        let (p, n) = (pattern.as_bytes(), name.as_bytes());
        let (mut pi, mut ni) = (0usize, 0usize);
        let (mut star, mut mark) = (usize::MAX, 0usize);
        while ni < n.len() {
            if pi < p.len() {
                match p[pi] {
                    b'*' => {
                        star = pi;
                        mark = ni;
                        pi += 1;
                        continue;
                    }
                    b'?' => {
                        pi += 1;
                        ni += 1;
                        continue;
                    }
                    b'\\' if pi + 1 < p.len() => {
                        if p[pi + 1] == n[ni] {
                            pi += 2;
                            ni += 1;
                            continue;
                        }
                    }
                    b'[' => {
                        if let Some((matched, next)) = bracket_match(&p[pi..], n[ni]) {
                            if matched {
                                pi += next;
                                ni += 1;
                                continue;
                            }
                        }
                        // Unclosed or unmatched `[` is a plain character.
                        if p[pi] == n[ni] {
                            pi += 1;
                            ni += 1;
                            continue;
                        }
                    }
                    c if c == n[ni] => {
                        pi += 1;
                        ni += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            if star != usize::MAX {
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

    /// Match one byte against a `[...]` class starting at `p[0]`.
    /// Returns whether it matched and the index just past `]`.
    /// Supports `[abc]`, `[a-z]`, `[!a]`/`[^a]`, and `\` escapes.
    /// `None` when the class is unclosed or empty.
    fn bracket_match(p: &[u8], c: u8) -> Option<(bool, usize)> {
        debug_assert_eq!(p.first(), Some(&b'['));
        let mut i = 1;
        let negated = matches!(p.get(i), Some(b'!') | Some(b'^'));
        if negated {
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        while i < p.len() && (p[i] != b']' || first) {
            first = false;
            let lo = if p[i] == b'\\' && i + 1 < p.len() {
                i += 1;
                p[i]
            } else {
                p[i]
            };
            i += 1;
            if p.get(i) == Some(&b'-') && p.get(i + 1).is_some_and(|&hi| hi != b']') {
                i += 1;
                let hi = if p[i] == b'\\' && i + 1 < p.len() {
                    i += 1;
                    p[i]
                } else {
                    p[i]
                };
                i += 1;
                matched |= lo <= c && c <= hi;
            } else {
                matched |= lo == c;
            }
        }
        if p.get(i) == Some(&b']') {
            Some((matched != negated, i + 1))
        } else {
            None
        }
    }

    /// Read a regular file, following symlinks, without ever opening
    /// anything else.
    fn read_regular_file(path: &Path) -> Option<String> {
        if !is_regular_file(path) {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }

    /// Whether `path` is a regular file, following symlinks.
    fn is_regular_file(path: &Path) -> bool {
        let Ok(md) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if md.file_type().is_symlink() {
            return std::fs::metadata(path)
                .map(|m| m.is_file())
                .unwrap_or(false);
        }
        md.is_file()
    }

    /// Whether ssh would accept this file as a configuration file:
    /// regular, owned by root or by the user, not writable by group
    /// or others, and not huge. Checked just before the launch, by
    /// path; only root or the user can change such a file, so the
    /// check cannot be raced by another worker.
    fn ssh_acceptable(path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(md) = std::fs::metadata(path) else {
            return false;
        };
        if !md.is_file() || md.size() > SSH_MAX_FILE || md.mode() & 0o022 != 0 {
            return false;
        }
        let uid = rustix::process::getuid().as_raw();
        md.uid() == 0 || md.uid() == uid
    }

    #[cfg(test)]
    mod tests {
        use super::*;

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
            assert_eq!(out, vec![good], "only the acceptable file is handed in");
        }

        #[test]
        fn include_rest_tolerates_multibyte_lines() {
            assert_eq!(include_rest("Host aé"), None);
            assert_eq!(include_rest("Include /a.conf"), Some("/a.conf"));
        }

        #[test]
        fn ssh_includes_resolve_symlinks_to_their_target() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real.conf");
            std::fs::write(&real, "Host *\n").unwrap();
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
            let abs_link = dir.path().join("abs.conf");
            std::os::unix::fs::symlink(&real, &abs_link).unwrap();
            let rel_link = dir.path().join("rel.conf");
            std::os::unix::fs::symlink("real.conf", &rel_link).unwrap();
            let root = dir.path().join("ssh_config");
            std::fs::write(
                &root,
                format!(
                    "Include {}\nInclude {}\n",
                    abs_link.display(),
                    rel_link.display()
                ),
            )
            .unwrap();
            let mut seen = Vec::new();
            let mut out = Vec::new();
            collect_ssh_includes(&root, 0, &mut seen, &mut out);
            let target = std::fs::canonicalize(&real).unwrap();
            assert_eq!(out, vec![target], "both links resolve to the target once");
        }

        #[test]
        fn include_rest_accepts_case_equals_and_whitespace() {
            assert_eq!(include_rest("Include /a.conf"), Some("/a.conf"));
            assert_eq!(include_rest("INCLUDE=/a.conf"), Some("/a.conf"));
            assert_eq!(include_rest("  include  =  /a.conf"), Some("/a.conf"));
            assert_eq!(include_rest("Include"), None);
            assert_eq!(include_rest("IncludeX /a.conf"), None);
            assert_eq!(include_rest("# Include /a.conf"), None);
            assert_eq!(include_rest("Host *"), None);
        }

        #[test]
        fn split_arguments_keeps_quoted_paths_whole() {
            assert_eq!(
                split_arguments(r#"/a.conf "/b c.conf" d.conf"#),
                ["/a.conf", "/b c.conf", "d.conf"]
            );
            assert_eq!(split_arguments(""), Vec::<String>::new());
        }

        #[test]
        fn wildcards_expand_in_directory_components() {
            let dir = tempfile::tempdir().unwrap();
            for vendor in ["a", "b"] {
                let d = dir.path().join("vendors").join(vendor);
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("client.conf"), "Host *\n").unwrap();
            }
            let pattern = format!("{}/vendors/*/client.conf", dir.path().display());
            assert_eq!(
                expand_include(&pattern),
                vec![
                    dir.path().join("vendors/a/client.conf"),
                    dir.path().join("vendors/b/client.conf"),
                ]
            );
        }

        #[test]
        fn bracket_only_components_expand() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("10.conf"), "Host *\n").unwrap();
            std::fs::write(dir.path().join("9a.conf"), "Host *\n").unwrap();
            let pattern = format!("{}/[0-9][0-9].conf", dir.path().display());
            assert_eq!(expand_include(&pattern), vec![dir.path().join("10.conf")]);
        }

        #[test]
        fn relative_includes_resolve_under_etc_ssh() {
            assert_eq!(
                expand_include("rel.conf"),
                vec![PathBuf::from("/etc/ssh/rel.conf")]
            );
            assert_eq!(
                expand_include("sub/*.conf"),
                expand_include("/etc/ssh/sub/*.conf")
            );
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
        fn glob_match_brackets_ranges_negation_and_escapes() {
            assert!(glob_match("[0-9][0-9].conf", "50.conf"));
            assert!(!glob_match("[0-9][0-9].conf", "5a.conf"));
            assert!(glob_match("[abc].conf", "b.conf"));
            assert!(!glob_match("[abc].conf", "d.conf"));
            assert!(glob_match("[!a].conf", "b.conf"));
            assert!(!glob_match("[!a].conf", "a.conf"));
            assert!(glob_match("[^a].conf", "b.conf"));
            assert!(!glob_match("[^a].conf", "a.conf"));
            assert!(glob_match(r"\*.conf", "*.conf"));
            assert!(!glob_match(r"\*.conf", "a.conf"));
            assert!(glob_match(r"\[a\].conf", "[a].conf"));
            // Mixed with * and ?
            assert!(glob_match("*[0-9].conf", "ab5.conf"));
            assert!(!glob_match("*[0-9].conf", "abx.conf"));
            assert!(glob_match("?.[0-9]", "a.5"));
            assert!(!glob_match("?.[0-9]", "ab.5"));
        }

        #[test]
        fn glob_match_dotfiles_and_unclosed_bracket() {
            assert!(!glob_match("*", ".hidden"));
            assert!(!glob_match("*.conf", ".hidden.conf"));
            assert!(glob_match(".*", ".hidden"));
            assert!(glob_match(".hidden", ".hidden"));
            // An unclosed [ is a plain character.
            assert!(glob_match("[abc", "[abc"));
            assert!(!glob_match("[abc", "a"));
            assert!(glob_match("a[", "a["));
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use ssh::ssh_config_paths;

#[cfg(not(target_os = "linux"))]
pub fn ssh_config_paths() -> Vec<PathBuf> {
    Vec::new()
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
        );
        assert_eq!(a[1], "--die-with-parent");
        assert_eq!(a[2], "--unshare-user");
    }

    #[test]
    fn process_only_probe_compares_pid_namespaces() {
        let a = process_only_probe_args(Path::new("/usr/bin/bwrap"), "pid:[4026531836]");
        let joined = a.join(" ");
        assert!(joined.contains("--unshare-pid --bind / /"));
        assert!(joined.contains("/proc/self/ns/pid"));
        assert!(joined.contains("/proc/1/ns/pid"));
        assert!(joined.ends_with("pid:[4026531836]"));
        assert!(!joined.contains("--die-with-parent"));
    }

    #[test]
    fn outer_script_inserts_binds_after_the_exe_and_skips_gone_files() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bwrap = dir.path().join("bwrap");
        std::fs::write(&fake_bwrap, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let present = dir.path().join("present.conf");
        std::fs::write(&present, "Host *\n").unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(OUTER_SCRIPT)
            .arg("sh")
            .arg(&fake_bwrap)
            .arg("2")
            .arg(&present)
            .arg(dir.path().join("gone.conf"))
            .arg("--unshare-pid")
            .arg("--quark-ssh-binds")
            .arg("--chdir")
            .arg("/w")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "--unshare-pid|--perms|0444|--ro-bind-data|3|{}|--chdir|/w|",
                present.display()
            )
        );
    }

    #[test]
    fn outer_script_preserves_the_workers_environment() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bwrap = dir.path().join("bwrap");
        std::fs::write(
            &fake_bwrap,
            "#!/bin/sh\nprintf 'n=%s i=%s path=%s exe=%s f=%s fd=%s remaining=%s p5=%s qiso_i=%s\\n' \"$n\" \"$i\" \"$path\" \"$exe\" \"$f\" \"$fd\" \"$remaining\" \"$p5\" \"${__quark_iso_i-unset}\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(OUTER_SCRIPT)
            .arg("sh")
            .arg(&fake_bwrap)
            .arg("0")
            .env("n", "N")
            .env("i", "I")
            .env("path", "P")
            .env("exe", "E")
            .env("f", "F")
            .env("fd", "D")
            .env("remaining", "R")
            .env("p5", "X")
            .env("__quark_iso_i", "ZZZ")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "n=N i=I path=P exe=E f=F fd=D remaining=R p5=X qiso_i=unset\n"
        );
    }

    #[test]
    fn outer_script_ignores_a_preset_p5_and_a_directory_path() {
        // A preset p5 in the environment must mount nothing and
        // create no file; a directory passes -r but fails the
        // open, which must not end the shell (command eval).
        let dir = tempfile::tempdir().unwrap();
        let fake_bwrap = dir.path().join("bwrap");
        std::fs::write(&fake_bwrap, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let not_a_file = dir.path().join("p5-target");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(OUTER_SCRIPT)
            .arg("sh")
            .arg(&fake_bwrap)
            .arg("1")
            .arg(dir.path())
            .env("p5", not_a_file.to_str().unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "|");
        assert!(!not_a_file.exists());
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
