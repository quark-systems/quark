//! `gh` for everyone who runs it under quarkd but not through [`crate::Gh`]:
//! workers, coordinators, side chats, rules, hooks, and git, whose
//! credential helper is `gh` after `gh auth setup-git`.
//!
//! A small `gh` script comes first on their `PATH` and runs quarkd (or, on a
//! worker host, `quark-relay`) as [`COMMAND`], which looks at the keyring and
//! then becomes the real `gh` ([`run`]). Only `gh` loses the session bus, and
//! only while the keyring can't be read: the agent and its other tools keep
//! it. It adds no time limit of its own, since some commands are meant to run
//! long (`gh run watch`).
//!
//! `PATH` alone misses two ways to `gh`, so [`env`] sets more variables:
//!
//! - `gh auth setup-git` writes `gh`'s absolute path into git's config. A
//!   `git` script comes first on `PATH` too ([`git_run`]): when git runs, it
//!   gives the helpers git would read in that directory again through
//!   `GIT_CONFIG_COUNT`, with the `gh` script in place of `gh`. Git's config
//!   files are not touched, and a repository's own helpers are read in that
//!   repository, so they are not overridden by a helper read elsewhere.
//! - A login shell may set `PATH` anew (Debian's `/etc/profile` does), and
//!   agents run commands in `bash -lc`. bash then reads the file `BASH_ENV`
//!   names, which puts the script first again. An interactive bash doesn't
//!   read it, but takes the exported function `gh` whatever `PATH` says
//!   (dash drops such a function, so it can't do the whole job).

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt as _;

use crate::{refused, wants_sign_in, Answer, Gate, Gh, Keyring, BUS, NO_BUS};

/// The first argument the script gives quarkd or `quark-relay`.
pub const COMMAND: &str = "gh-shim";
/// Runs a command with [`env`] set: `quark-relay gh-env <command...>`.
pub const ENV_COMMAND: &str = "gh-env";
/// The first argument the `git` script gives quarkd or `quark-relay`:
/// `git-shim <shim directory> <git arguments>`.
pub const GIT_COMMAND: &str = "git-shim";
const MARK: &str = "# Quark's gh: never waits on a keyring prompt.";
/// Longest the wrapper looks at the keyring: someone waits for `gh`.
const LOOK: Duration = Duration::from_secs(2);
/// What bash exports a function `gh` as.
const FUNCTION: &str = "BASH_FUNC_gh%%";
/// What a bash that isn't interactive reads first, in the script's folder.
const BASH_FILE: &str = "bash-env";
const BASH_ENV: &str = "BASH_ENV";
/// The `BASH_ENV` there was, which [`BASH_FILE`] reads in turn.
const OWN_BASH_ENV: &str = "QUARK_OWN_BASH_ENV";
const HELPER: &str = "credential.helper";

/// Whether the program at `p` is this script, of any Quark home.
pub(crate) fn is_shim(p: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(p).and_then(|f| f.take(200).read_to_end(&mut head));
    read.is_ok() && String::from_utf8_lossy(&head).contains(MARK)
}

fn quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

/// Write the scripts to `dir`, running `exe`, and the file for bash.
pub fn install(dir: &Path, exe: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let dir_q = quote(dir);
    let bash = format!(
        "{MARK}\n\
         [ -z \"${{{OWN_BASH_ENV}:-}}\" ] || eval \". \\\"${OWN_BASH_ENV}\\\"\"\n\
         case $PATH in {dir_q}:*) ;; *) PATH={dir_q}:$PATH ;; esac\n"
    );
    script(&dir.join(BASH_FILE), &bash)?;
    script(
        &dir.join("gh"),
        &fallback_script(exe, dir, COMMAND, "", "gh"),
    )?;
    // Git by name gets the same treatment as `gh`: [`git_run`] reads the
    // helpers of the repository git will use, so a repository's own helpers
    // are kept, with `gh` replaced by the script above.
    script(
        &dir.join("git"),
        &fallback_script(exe, dir, GIT_COMMAND, &dir_q, "git"),
    )
}

/// A script that runs `exe` as `command` (`gh-shim`, or `git-shim` with the
/// shim directory first), and falls back to the real program when `exe`
/// cannot run — missing, not executable, or replaced mid-rebuild. The
/// fallback searches `PATH` past this script's own directory (and past any
/// other Quark script), so it cannot find itself again, and for `gh` sets
/// `DBUS_SESSION_BUS_ADDRESS=disabled:` so it still never waits on a
/// keyring prompt. `exec` keeps arguments and exit codes exact.
fn fallback_script(exe: &Path, dir: &Path, command: &str, extra: &str, program: &str) -> String {
    let q = quote(exe);
    let dir_q = quote(dir);
    let bus = if program == "gh" {
        "DBUS_SESSION_BUS_ADDRESS=disabled: "
    } else {
        ""
    };
    // The extra argument (the shim directory for `git`) must be its own
    // word: `'…'"$@"` would join it with the first argument.
    let exec = if extra.is_empty() {
        format!("exec {q} {command} \"$@\"")
    } else {
        format!("exec {q} {command} {extra} \"$@\"")
    };
    format!(
        "#!/bin/sh\n{MARK}\n\
         if [ -f {q} ] && [ -x {q} ]; then {exec}; fi\n\
         _old=$IFS; IFS=:\n\
         for _d in $PATH; do\n\
         \tcase $_d in '' ) _d=. ;; esac\n\
         \tcase $_d in {dir_q} | {dir_q}/ ) continue ;; esac\n\
         \tif [ -f \"$_d/{program}\" ] && [ -x \"$_d/{program}\" ]; then\n\
         \t\t# Another Quark's script, not the real program: a shim\n\
         \t\t# directory always has a bash-env file, and its scripts\n\
         \t\t# name the keyring prompt in their first lines. Shell\n\
         \t\t# builtins only, so this works when head or grep is not\n\
         \t\t# on PATH either.\n\
         \t\t_skip=0; _seen=0\n\
         \t\tif [ -f \"$_d/bash-env\" ]; then _skip=1; fi\n\
         \t\tif [ $_skip -eq 0 ]; then\n\
         \t\t\t# Read in a compound command with its own\n\
         \t\t\t# redirection, so a failure to open the\n\
         \t\t\t# candidate only skips it (the body never\n\
         \t\t\t# runs, leaving _seen at 0) instead of\n\
         \t\t\t# ending the script, and 2>/dev/null never\n\
         \t\t\t# reaches the script itself or the real\n\
         \t\t\t# program. Braces, not a subshell, so\n\
         \t\t\t# _skip and _seen survive, and no extra\n\
         \t\t\t# file descriptor is left open.\n\
         \t\t\t{{ _seen=1; _n=0; while [ $_n -lt 3 ] && IFS= read -r _line; do\n\
         \t\t\t\tcase $_line in *'keyring prompt'*) _skip=1; break ;; esac\n\
         \t\t\t\t_n=$((_n + 1))\n\
         \t\t\tdone; }} 2>/dev/null < \"$_d/{program}\"\n\
         \t\t\tif [ $_seen -eq 0 ]; then _skip=1; fi\n\
         \t\tfi\n\
         \t\tif [ $_skip -eq 1 ]; then continue; fi\n\
         \t\tIFS=$_old; {bus}exec \"$_d/{program}\" \"$@\"\n\
         \tfi\n\
         done\n\
         IFS=$_old\n\
         echo \"{program}: command not found\" >&2\n\
         exit 127\n"
    )
}

/// Write to `file` a script that runs a command with [`env`] through `exe`,
/// and just runs it when `exe` can't (another version took its place).
pub fn install_launcher(file: &Path, exe: &Path) -> std::io::Result<()> {
    let q = quote(exe);
    script(
        file,
        &format!(
            "#!/bin/sh\n{q} {ENV_COMMAND} true 2>/dev/null && exec {q} {ENV_COMMAND} \"$@\"\nexec \"$@\"\n"
        ),
    )
}

/// An executable script, replaced in one step: another may be running it.
fn script(file: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(file).is_ok_and(|t| t == text) {
        return Ok(());
    }
    let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, file)
}

/// The variables that make `gh` the script in `dir`, on top of this
/// process's own, without touching git's helpers. Safe to bake into a
/// process's environment: a `git` on the `PATH` the scripts put first
/// ([`git_run`]) reads the helpers of the directory it runs in instead.
pub fn base_env(dir: &Path) -> Vec<(String, String)> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let rest = std::env::split_paths(&path).filter(|d| d != dir);
    let mut out = Vec::new();
    if let Ok(p) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest)) {
        out.push(("PATH".into(), p.to_string_lossy().into_owned()));
    }
    let gh = dir.join("gh");
    out.push((FUNCTION.into(), format!("() {{ {} \"$@\"; }}", quote(&gh))));
    let bash = dir.join(BASH_FILE).to_string_lossy().into_owned();
    // Another Quark's file would only read its own turn again.
    let own = std::env::var(BASH_ENV).ok();
    if let Some(own) = own.filter(|f| !f.is_empty() && !is_shim(Path::new(f))) {
        out.push((OWN_BASH_ENV.into(), own));
    }
    out.push((BASH_ENV.into(), bash));
    out
}

/// [`base_env`], plus git's helpers as they read in `cwd` with `gh` replaced
/// by the script. Only for a program starting in `cwd`: the variables
/// override git's config files, so a helper read in one directory must not
/// be carried into another.
pub fn env(dir: &Path, cwd: &Path) -> Vec<(String, String)> {
    let mut out = base_env(dir);
    let gh = dir.join("gh");
    let helpers = through(&helpers(dir, cwd, &[]), &gh);
    if !helpers.is_empty() {
        let had: usize = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        out.push(("GIT_CONFIG_COUNT".into(), (had + helpers.len()).to_string()));
        for (i, (k, v)) in helpers.into_iter().enumerate() {
            out.push((format!("GIT_CONFIG_KEY_{}", had + i), k));
            out.push((format!("GIT_CONFIG_VALUE_{}", had + i), v));
        }
    }
    out
}

/// What [`env`] set for this process, to hand to a program that doesn't
/// start with this process's variables.
pub fn inherited() -> Vec<(String, String)> {
    let ours = std::env::var_os(BASH_ENV).is_some_and(|f| is_shim(Path::new(&f)));
    if !ours {
        return Vec::new();
    }
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| ["PATH", FUNCTION, BASH_ENV, OWN_BASH_ENV].contains(&k.as_str()))
        .collect()
}

/// The first `git` on `PATH` that is not one of Quark's scripts, skipping
/// `exclude` (the scripts' directory, which may come first).
fn find_real_git(exclude: &Path) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| d != exclude)
        .map(|d| d.join("git"))
        .find(|p| is_executable(p) && !is_shim(p))
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Git's credential helpers, in the order git takes them, read with the
/// real `git` so this does not run through a script again. `globals` are
/// git's options before the subcommand (`-C`, `--git-dir`, `-c`, …),
/// passed to the `git config` call as well, so the helpers come from the
/// repository git will really use, not from the directory quarkd happens
/// to run in. `GIT_DIR` needs no passing: the child inherits it.
fn helpers(exclude: &Path, cwd: &Path, globals: &[OsString]) -> Vec<(String, String)> {
    let Some(git) = find_real_git(exclude) else {
        return Vec::new();
    };
    let out = Command::new(&git)
        .args(globals)
        .args(["config", "--null", "--get-regexp"])
        .arg(r"^credential\.(.*\.)?helper$")
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .split_terminator('\0')
        .map(|e| e.split_once('\n').unwrap_or((e, "")))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Git's global options before the subcommand, and the subcommand itself
/// (when there is one). Value-taking options (`-C`, `--git-dir`, …) keep
/// their value; `--version` and `--help` end the options with no
/// subcommand. Anything not recognised ends the options too: it is taken
/// as the subcommand, and git itself will say if it is not.
fn global_options(args: &[OsString]) -> (Vec<OsString>, Option<String>) {
    const VALUE_LONG: &[&str] = &[
        "git-dir",
        "work-tree",
        "namespace",
        "exec-path",
        "separate-git-dir",
        "super-prefix",
        "config-env",
    ];
    const FLAG_LONG: &[&str] = &[
        "bare",
        "no-replace-objects",
        "literal-pathspecs",
        "no-pager",
        "paginate",
        "quiet",
        "verbose",
        "no-optional-locks",
    ];
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        if arg == "--" {
            return (
                out,
                args.get(i + 1).map(|a| a.to_string_lossy().into_owned()),
            );
        }
        if let Some(name) = arg.strip_prefix("--") {
            let (name, inline) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (name, None),
            };
            if name == "version" || name == "help" {
                out.push(args[i].clone());
                return (out, None);
            }
            if VALUE_LONG.contains(&name) {
                out.push(args[i].clone());
                if let Some(v) = inline {
                    let _ = v;
                } else if let Some(next) = args.get(i + 1) {
                    out.push(next.clone());
                    i += 1;
                } else {
                    break;
                }
            } else if inline.is_none() && FLAG_LONG.contains(&name) {
                out.push(args[i].clone());
            } else {
                return (out, Some(arg.into_owned()));
            }
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            // Short options, possibly combined (`-pC dir`).
            let chars: Vec<char> = arg[1..].chars().collect();
            let mut consumed_next = false;
            let mut ok = true;
            for (j, c) in chars.iter().enumerate() {
                if matches!(c, 'p' | 'P' | 'q' | 'v') {
                    continue;
                }
                if matches!(c, 'C' | 'c') {
                    if j + 1 >= chars.len() {
                        if args.get(i + 1).is_some() {
                            consumed_next = true;
                        } else {
                            ok = false;
                        }
                    }
                    break;
                }
                ok = false;
                break;
            }
            if !ok {
                return (out, Some(arg.into_owned()));
            }
            out.push(args[i].clone());
            if consumed_next {
                out.push(args[i + 1].clone());
                i += 1;
            }
            i += 1;
            continue;
        }
        return (out, Some(arg.into_owned()));
    }
    (out, None)
}

/// Whether a subcommand can ever need a credential helper. Every
/// subcommand is looked up: even plainly local ones (`show`, `diff`,
/// `log`) can fetch missing objects from a promisor remote in a partial
/// clone, and a missed helper there would run `gh` with the original
/// session bus. The lookup is one `git config` child, measured on this
/// host at about half a millisecond against `git status` itself, so it
/// is kept for every subcommand. Only an invocation with no subcommand
/// (`git --version`, bare `git -C …`) needs no helper.
fn needs_helpers(subcommand: &Option<String>) -> bool {
    subcommand.is_some()
}

/// What to add to `helpers` so that the ones that run `gh` by its absolute
/// path run `shim` instead. A helper only adds to those before it, so the
/// list starts over with an empty one, as `gh auth setup-git` does itself.
fn through(helpers: &[(String, String)], shim: &Path) -> Vec<(String, String)> {
    let swapped = |v: &str| match gh_arguments(v) {
        Some(args) => format!("!{} {args}", quote(shim)),
        None => v.to_string(),
    };
    let runs_gh = |key: &str| {
        let of_key = helpers.iter().filter(|(k, _)| k == key);
        of_key.fold(false, |found, (_, v)| {
            !v.is_empty() && (found || gh_arguments(v).is_some())
        })
    };
    let mut keys: Vec<&str> = Vec::new();
    for (k, _) in helpers {
        if !keys.contains(&k.as_str()) && runs_gh(k) {
            keys.push(k);
        }
    }
    let mut out = Vec::new();
    if keys.contains(&HELPER) {
        // Starting over for every host: give every host its helpers again.
        out.push((HELPER.to_string(), String::new()));
        out.extend(helpers.iter().map(|(k, v)| (k.clone(), swapped(v))));
        return out;
    }
    for key in keys {
        out.push((key.to_string(), String::new()));
        for (_, v) in helpers.iter().filter(|(k, _)| k == key || k == HELPER) {
            out.push((key.to_string(), swapped(v)));
        }
    }
    out
}

/// The arguments of a helper that runs the real `gh` by its absolute path
/// (`!/usr/bin/gh auth git-credential`).
fn gh_arguments(helper: &str) -> Option<&str> {
    let args = "auth git-credential";
    let program = helper.trim().strip_suffix(args)?.trim_end();
    let program = program.strip_prefix('!').unwrap_or(program).trim();
    let program = program.trim_matches(['"', '\'']);
    let path = PathBuf::from(program);
    let gh = path.is_absolute() && path.file_name().is_some_and(|n| n == "gh");
    (gh && !is_shim(&path)).then_some(args)
}

/// Become the real `gh` with `args`, off the keyring unless that can be read
/// without a prompt. Returns the exit code when there is no `gh` to become.
pub async fn run(args: Vec<OsString>) -> i32 {
    let gate = Gate {
        keyring: Keyring::default().with_timeout(LOOK),
        ..Gate::default()
    };
    let gh = Gh {
        gate,
        ..Gh::default()
    };
    let Ok(program) = gh.program() else {
        eprintln!("gh: command not found");
        return 127;
    };
    let mut cmd = Command::new(&program);
    cmd.args(&args);
    let Some(t) = gh.gate.trouble().await else {
        return become_it(cmd);
    };
    cmd.env(BUS, NO_BUS);
    let Some(help) = gh.help(&t) else {
        return become_it(cmd);
    };
    // The login may be in the file (a refreshable one, say) or the command
    // may succeed some other way: print the advice only after gh itself
    // has failed for want of a login, so nothing of Quark's stands in
    // front of a working command. Still off the keyring, so gh never
    // waits on a prompt; stderr is streamed through as it arrives.
    run_and_maybe_help(cmd, args, help).await
}

/// Run `cmd` with stdio inherited except stderr, which is forwarded and
/// kept to judge whether the failure was for want of a login.
async fn run_and_maybe_help(cmd: Command, args: Vec<OsString>, help: String) -> i32 {
    use tokio::process::Command as TokioCommand;
    let mut tc = TokioCommand::from(cmd);
    tc.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());
    let mut child = match tc.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gh: {e}");
            return 126;
        }
    };
    let mut err = child.stderr.take().expect("piped");
    let mut captured = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match err.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                captured.extend_from_slice(&buf[..n]);
                use std::io::Write as _;
                let _ = std::io::stderr().write_all(&buf[..n]);
            }
            Err(_) => break,
        }
    }
    let status = match child.wait().await {
        Ok(s) => s,
        Err(_) => return 1,
    };
    if !status.success() {
        let answer = Answer {
            ok: false,
            stderr: String::from_utf8_lossy(&captured).into_owned(),
            ..Answer::default()
        };
        let lacks_login = match args.first().and_then(|a| a.to_str()) {
            Some("auth") => wants_sign_in(&answer),
            _ => wants_sign_in(&answer) || refused(&answer),
        };
        if lacks_login {
            eprintln!("{help}");
        }
    }
    status.code().unwrap_or(1)
}

/// Become the real `git` with `args`, giving it the credential helpers of
/// the directory it runs in with `gh` replaced by the script in `dir`, so a
/// helper that runs `gh` does not wait on a keyring prompt. Helpers already
/// given through `GIT_CONFIG_*` keep their place ahead of these.
pub fn git_run(dir: &Path, args: Vec<OsString>) -> i32 {
    let Some(git) = find_real_git(dir) else {
        eprintln!("git: command not found");
        return 127;
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let mut cmd = Command::new(&git);
    cmd.args(&args);
    let (globals, subcommand) = global_options(&args);
    let helpers = if needs_helpers(&subcommand) {
        through(&helpers(dir, &cwd, &globals), &dir.join("gh"))
    } else {
        Vec::new()
    };
    if !helpers.is_empty() {
        let had: usize = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        cmd.env("GIT_CONFIG_COUNT", (had + helpers.len()).to_string());
        for (i, (k, v)) in helpers.into_iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{}", had + i), k);
            cmd.env(format!("GIT_CONFIG_VALUE_{}", had + i), v);
        }
    }
    become_it(cmd)
}

/// Become the command `argv` with [`env`] for the script in `dir`.
pub fn run_with_env(dir: &Path, argv: Vec<OsString>) -> i32 {
    let Some((program, args)) = argv.split_first() else {
        return 2;
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let mut cmd = Command::new(program);
    cmd.args(args).envs(env(dir, &cwd));
    become_it(cmd)
}

fn become_it(mut cmd: Command) -> i32 {
    #[cfg(unix)]
    let e = std::os::unix::process::CommandExt::exec(&mut cmd);
    #[cfg(not(unix))]
    let e = match cmd.status() {
        Ok(s) => return s.code().unwrap_or(1),
        Err(e) => e,
    };
    eprintln!("{}: {e}", cmd.get_program().to_string_lossy());
    126
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(h: &[(&str, &str)]) -> Vec<(String, String)> {
        h.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn global_options_keep_the_repository_git_will_use() {
        let os = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        let globals = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        // Absolute, relative and repeated `-C`: the last wins in git, and
        // all of them are handed to the `git config` call that reads the
        // helpers, so it resolves the same repository.
        let (g, sub) = global_options(&os(&["-C", "/a", "-C", "../b", "status"]));
        assert_eq!(g, globals(&["-C", "/a", "-C", "../b"]));
        assert_eq!(sub.as_deref(), Some("status"));
        let (g, sub) = global_options(&os(&["--git-dir", ".git", "credential", "fill"]));
        assert_eq!(g, globals(&["--git-dir", ".git"]));
        assert_eq!(sub.as_deref(), Some("credential"));
        let (g, sub) = global_options(&os(&["--git-dir=.git", "--work-tree=.", "status"]));
        assert_eq!(g, globals(&["--git-dir=.git", "--work-tree=."]));
        assert_eq!(sub.as_deref(), Some("status"));
        let (g, sub) = global_options(&os(&["-c", "credential.helper=x", "-p", "fetch"]));
        assert_eq!(g, globals(&["-c", "credential.helper=x", "-p"]));
        assert_eq!(sub.as_deref(), Some("fetch"));
        let (g, sub) = global_options(&os(&["-pC", "/a", "status"]));
        assert_eq!(g, globals(&["-pC", "/a"]));
        assert_eq!(sub.as_deref(), Some("status"));
        // No subcommand: nothing to run, and no helpers to read.
        assert_eq!(
            global_options(&os(&["-C", "/a"])),
            (globals(&["-C", "/a"]), None)
        );
        assert_eq!(
            global_options(&os(&["--version"])),
            (globals(&["--version"]), None)
        );
        assert_eq!(global_options(&[]), (Vec::new(), None));
    }

    #[test]
    fn every_subcommand_looks_up_helpers() {
        for sub in ["status", "log", "diff", "show", "fetch", "clone", ""] {
            assert!(needs_helpers(&Some(sub.to_string())), "{sub}");
        }
        assert!(!needs_helpers(&None));
    }

    #[test]
    fn git_helpers_that_name_gh_go_through_the_script() {
        const HOST: &str = "credential.https://github.com.helper";
        const GIST: &str = "credential.https://gist.github.com.helper";
        const GH: &str = "!/usr/bin/gh auth git-credential";
        let shim = Path::new("/q/it's/gh");
        let ours = r"!'/q/it'\''s/gh' auth git-credential";

        // What `gh auth setup-git` writes.
        let set_up = list(&[(HOST, ""), (HOST, GH), (GIST, ""), (GIST, GH)]);
        assert_eq!(
            through(&set_up, shim),
            list(&[
                (HOST, ""),
                (HOST, ""),
                (HOST, ours),
                (GIST, ""),
                (GIST, ""),
                (GIST, ours)
            ])
        );
        // A general helper keeps its place; another host is left alone.
        let mixed = list(&[
            (HELPER, "cache"),
            (HOST, GH),
            ("credential.https://x.org.helper", "store"),
        ]);
        assert_eq!(
            through(&mixed, shim),
            list(&[(HOST, ""), (HOST, "cache"), (HOST, ours)])
        );
        // gh for every host: every helper is given again.
        let all = list(&[("credential.https://x.org.helper", "store"), (HELPER, GH)]);
        assert_eq!(
            through(&all, shim),
            list(&[
                (HELPER, ""),
                ("credential.https://x.org.helper", "store"),
                (HELPER, ours)
            ])
        );
        // Found on PATH, taken back later, or not gh: nothing to do.
        for none in [
            list(&[(HOST, "!gh auth git-credential")]),
            list(&[(HOST, GH), (HOST, ""), (HOST, "store")]),
            list(&[
                (HOST, "!/usr/bin/glab auth git-credential"),
                (HELPER, "libsecret"),
            ]),
        ] {
            assert!(through(&none, shim).is_empty(), "{none:?}");
        }
    }
}
