//! The `gh` and `git` scripts when quarkd cannot run: a missing or
//! non-executable binary must not take every `gh` and `git` down with it.
//! Everything here is a fake program in a temporary home; the person's
//! real `gh`, `git` and keyring are never touched.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn write_exe(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A fake program that prints its name, the session bus it saw and its
/// arguments, one per line, then exits with `code`.
fn fake(dir: &Path, name: &str, code: i32) -> PathBuf {
    let p = dir.join("bin").join(name);
    write_exe(
        &p,
        &format!(
            "#!/bin/sh\nprintf 'name={name}\\nbus=%s\\n' \"${{DBUS_SESSION_BUS_ADDRESS-}}\"\n\
             for a in \"$@\"; do printf 'arg=%s\\n' \"$a\"; done\nexit {code}\n"
        ),
    );
    p
}

fn run(
    shims: &Path,
    bin: &Path,
    program: &str,
    args: &[&str],
    only_shims: bool,
) -> std::process::Output {
    let path = if only_shims {
        shims.display().to_string()
    } else {
        format!("{}:{}", shims.display(), bin.display())
    };
    let started = Instant::now();
    let out = Command::new("/usr/bin/timeout")
        .args(["5", &shims.join(program).display().to_string()])
        .args(args)
        .env_clear()
        .env("PATH", path)
        .env("HOME", std::env::temp_dir())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "looped or hung");
    out
}

fn install_with_exe(exe: &Path) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("shims");
    quark_gh::shim::install(&shims, exe).unwrap();
    (dir, shims)
}

#[test]
fn a_missing_quarkd_falls_back_to_the_real_programs() {
    let (_dir, shims) = install_with_exe(Path::new("/nonexistent/quarkd"));
    let tmp = tempfile::tempdir().unwrap();
    fake(tmp.path(), "gh", 42);
    fake(tmp.path(), "git", 43);
    let bin = tmp.path().join("bin");

    let out = run(&shims, &bin, "gh", &["auth token", "it's", ""], false);
    assert_eq!(out.status.code(), Some(42));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("bus=disabled:"), "{stdout}");
    assert_eq!(
        stdout
            .lines()
            .filter(|l| l.starts_with("arg="))
            .collect::<Vec<_>>(),
        ["arg=auth token", "arg=it's", "arg="]
    );

    let out = run(&shims, &bin, "git", &["-C", "a b", "status"], false);
    assert_eq!(out.status.code(), Some(43));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(!stdout.contains("bus=disabled:"), "{stdout}");
    assert_eq!(
        stdout
            .lines()
            .filter(|l| l.starts_with("arg="))
            .collect::<Vec<_>>(),
        ["arg=-C", "arg=a b", "arg=status"]
    );
}

#[test]
fn a_non_executable_quarkd_falls_back_too() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("quarkd");
    std::fs::write(&exe, "not a program").unwrap(); // 0644, not executable
    let (_dir2, shims) = install_with_exe(&exe);
    let tmp = tempfile::tempdir().unwrap();
    fake(tmp.path(), "gh", 42);
    let out = run(&shims, &tmp.path().join("bin"), "gh", &["api user"], false);
    assert_eq!(out.status.code(), Some(42));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("bus=disabled:"),
        "gh must stay off the session bus"
    );
}

#[test]
fn only_the_scripts_on_path_gives_127_not_a_loop() {
    let (_dir, shims) = install_with_exe(Path::new("/nonexistent/quarkd"));
    for program in ["gh", "git"] {
        let out = run(&shims, Path::new("/usr/bin"), program, &["--version"], true);
        assert_eq!(out.status.code(), Some(127), "{program}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("command not found"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn two_shim_directories_do_not_find_each_other() {
    // With quarkd gone and two Quark homes on PATH, the fallback must
    // skip the other shim (by its bash-env file / marker, with shell
    // builtins only) and reach the real program, not loop.
    let (d1, shims1) = install_with_exe(Path::new("/nonexistent/quarkd-a"));
    let (_d2, shims2) = install_with_exe(Path::new("/nonexistent/quarkd-b"));
    let tmp = tempfile::tempdir().unwrap();
    fake(tmp.path(), "gh", 42);
    let path = format!(
        "{}:{}:{}",
        shims1.display(),
        shims2.display(),
        tmp.path().join("bin").display()
    );
    for program in ["gh"] {
        let out = Command::new("/usr/bin/timeout")
            .args([
                "5",
                &shims1.join(program).display().to_string(),
                "auth token",
            ])
            .env_clear()
            .env("PATH", &path)
            .env("HOME", std::env::temp_dir())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(42), "{program}");
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("bus=disabled:"),
            "{program} must stay off the session bus"
        );
    }
    let _ = d1;
}

#[test]
fn the_scripts_are_plain_sh() {
    let (_dir, shims) = install_with_exe(Path::new("/nonexistent/quarkd"));
    for program in ["gh", "git", "bash-env"] {
        let ok = Command::new("sh")
            .args(["-n", &shims.join(program).display().to_string()])
            .status()
            .unwrap();
        assert!(ok.success(), "{program}");
    }
}
