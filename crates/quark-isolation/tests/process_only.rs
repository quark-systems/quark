//! The process-only wrapper, on Linux. Each test skips, saying why,
//! when this host cannot run it; a skip is printed, never silent.
//! Helper processes are started by the test itself and stopped only
//! by the pid the test saved. Signal tests give the wrapper its own
//! session (setsid) so a group signal hits only the wrapper and
//! its agent, never this test process.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use quark_core::isolation::{Policy, ProcessSpec};
use quark_core::IsolationMode;
use quark_isolation::{
    check_process_only, process_only_argv, HostIsolation, ProcessOnlyCheck, ProcessOnlyOptions,
    ISOLATION_ENV,
};

async fn host() -> Option<HostIsolation> {
    let iso = HostIsolation::detect().await;
    match iso.check_process_only().await {
        Ok(()) => Some(iso),
        Err(e) => {
            eprintln!("SKIPPED process_only: process-only check failed: {e}");
            None
        }
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn spec(cwd: &Path, script: &str) -> ProcessSpec {
    ProcessSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        cwd: cwd.into(),
        env: BTreeMap::new(),
        mode: IsolationMode::Native,
        policy: Policy::default(),
    }
}

fn spawn_wrap(iso: &HostIsolation, s: &ProcessSpec, setsid: bool) -> Child {
    let (argv, env) = iso
        .wrap_process_only(s, ProcessOnlyOptions::default())
        .unwrap();
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&s.cwd)
        .envs(&env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if setsid {
        // SAFETY: setsid is a single syscall, safe in pre_exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc_setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd.spawn().unwrap()
}

fn run(iso: &HostIsolation, s: &ProcessSpec) -> std::process::Output {
    let (argv, env) = iso
        .wrap_process_only(s, ProcessOnlyOptions::default())
        .unwrap();
    Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&s.cwd)
        .envs(&env)
        .output()
        .unwrap()
}

fn wait_for(path: &Path, what: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{what} never appeared at {}", path.display());
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn signal(pid: i32, sig: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    assert_eq!(unsafe { kill(pid, sig) }, 0, "kill({pid}, {sig})");
}

fn setsid_child(child: &mut Child) -> i32 {
    child.id() as i32
}

unsafe fn libc_setsid() -> i32 {
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe { setsid() }
}

/// A helper the test started itself, stopped only by its saved pid.
struct Helper(Child);

impl Helper {
    fn start() -> Self {
        let child = Command::new("/bin/sleep")
            .arg("60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn host_pid_is_invisible_inside_and_cannot_be_signalled() {
    let Some(iso) = host().await else { return };
    let helper = Helper::start();
    assert!(alive(helper.pid()));
    let wt = scratch();
    let out = run(
        &iso,
        &spec(
            wt.path(),
            &format!(
                "test ! -e /proc/{} && test ! -r /proc/{}/cmdline && ! kill -0 {} 2>/dev/null && ! kill -HUP {} 2>/dev/null",
                helper.pid(),
                helper.pid(),
                helper.pid(),
                helper.pid(),
            ),
        ),
    );
    assert!(
        out.status.success(),
        "host pid {} was visible inside: {}",
        helper.pid(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(alive(helper.pid()), "helper died from inside attempt");
}

#[tokio::test]
async fn writes_outside_the_worktree_and_exit_code_and_output_pass_through() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let outside = scratch();
    let out = run(
        &iso,
        &spec(
            wt.path(),
            &format!(
                "echo hello; echo oops >&2; touch {}/made; exit 7",
                outside.path().display()
            ),
        ),
    );
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "oops\n");
    assert!(outside.path().join("made").exists());
}

#[tokio::test]
async fn env_var_marks_process_only() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let out = run(
        &iso,
        &spec(
            wt.path(),
            &format!("test \"${ISOLATION_ENV}\" = bubblewrap-process-only"),
        ),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wrapper_survives_the_thread_that_started_it_without_die_with_parent() {
    let Some(exe) = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("bwrap"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED die_with_parent: no bwrap on PATH");
        return;
    };
    let (tx, rx) = std::sync::mpsc::channel::<Child>();
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let argv = process_only_argv(&exe, Path::new("/tmp"), ProcessOnlyOptions::default());
    assert!(!argv.contains(&"--die-with-parent".to_string()));
    let ready_in = ready.clone();
    std::thread::spawn(move || {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .arg("/bin/sh")
            .arg("-c")
            .arg(format!("touch {}; sleep 30", ready_in.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        tx.send(cmd.spawn().unwrap()).unwrap();
    });
    let mut child = rx.recv().unwrap();
    wait_for(&ready, "ready");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wrapper died when its starting thread ended"
    );
    let _ = child.kill();
    assert_eq!(child.wait().unwrap().signal(), Some(9));
}

#[tokio::test]
async fn only_processes_are_separated() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let out = run(&iso, &spec(wt.path(), "hostname; cat /proc/self/cgroup"));
    assert!(out.status.success());
    let inside = String::from_utf8_lossy(&out.stdout);
    let mut lines = inside.lines();
    assert_eq!(lines.next().unwrap(), hostname_outside());
    assert_eq!(
        lines.next().unwrap(),
        std::fs::read_to_string("/proc/self/cgroup").unwrap().trim()
    );
    let key = 0x7000_0000 | (std::process::id() & 0xffff);
    let outside_py = format!(
        "import ctypes, time; libc=ctypes.CDLL(None); \
         libc.shmget.restype=ctypes.c_int; libc.shmat.restype=ctypes.c_void_p; \
         id=libc.shmget({key}, 64, 0o1000|0o644); \
         assert id>=0, id; \
         addr=libc.shmat(id, None, 0); \
         ctypes.memmove(addr, b'shared', 6); \
         time.sleep(10); libc.shmctl(id, 0, None)",
    );
    let mut outside = Command::new("python3")
        .arg("-c")
        .arg(&outside_py)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let inside_py = format!(
        "import ctypes; libc=ctypes.CDLL(None); \
         libc.shmget.restype=ctypes.c_int; libc.shmat.restype=ctypes.c_void_p; \
         id=libc.shmget({key}, 64, 0); assert id>=0, id; \
         addr=libc.shmat(id, None, 0); \
         assert ctypes.string_at(addr, 6) == b'shared', ctypes.string_at(addr, 6)",
    );
    let out = run(&iso, &spec(wt.path(), &format!("python3 -c {inside_py:?}")));
    let _ = outside.kill();
    let _ = outside.wait();
    assert!(
        out.status.success(),
        "SysV shm not shared: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn hostname_outside() -> String {
    String::from_utf8_lossy(&Command::new("hostname").output().unwrap().stdout)
        .trim()
        .into()
}

/// One group signal: the agent inside traps it, writes a file, ends
/// a second later, and its exit code comes through.
#[tokio::test]
async fn group_signals_reach_the_agent_and_its_exit_code_passes() {
    let Some(iso) = host().await else { return };
    for (sig, name, code) in [
        (1, "HUP", 42),
        (15, "TERM", 43),
        (2, "INT", 44),
        (3, "QUIT", 45),
    ] {
        let wt = scratch();
        let mark = wt.path().join("mark");
        let ready = wt.path().join("ready");
        let script = format!(
            "trap 'echo trapped > {mark}; sleep 1; exit {code}' {name}; \
             echo ready > {ready}; while :; do sleep 0.1; done",
            mark = mark.display(),
            ready = ready.display(),
        );
        let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
        wait_for(&ready, "ready");
        signal(-setsid_child(&mut child), sig);
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(code), "signal {name}");
        assert!(mark.exists(), "agent did not trap {name}");
    }
}

#[tokio::test]
async fn agent_keeps_default_signal_handling() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    // No trap may be left installed for HUP/TERM/INT by the wrapper.
    let out = run(&iso, &spec(wt.path(), "trap -p HUP TERM INT QUIT | wc -l"));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
}

#[tokio::test]
async fn signal_to_outer_pid_only_does_not_reach_the_agent() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let mark = wt.path().join("mark");
    let ready = wt.path().join("ready");
    let script = format!(
        "trap 'echo trapped > {mark}; exit 42' HUP; \
         echo ready > {ready}; while :; do sleep 0.1; done",
        mark = mark.display(),
        ready = ready.display(),
    );
    let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    wait_for(&ready, "ready");
    signal(child.id() as i32, 1);
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(child.id()), "wrapper died from outer-pid HUP");
    assert!(!mark.exists(), "agent saw an outer-pid-only HUP");
    // Clean up by group KILL, by the saved pid only.
    signal(-setsid_child(&mut child), 9);
    assert_eq!(child.wait().unwrap().signal(), Some(9));
}

#[tokio::test]
async fn kill_to_group_leaves_nothing_behind() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let beat = wt.path().join("beat");
    let ready = wt.path().join("ready");
    // Agent ignores HUP and starts a child in its own session; the
    // child heartbeats to a file. KILL to the group must end both.
    let script = format!(
        "trap '' HUP; setsid sh -c 'while :; do echo x >> {beat}; sleep 0.2; done' & \
         echo ready > {ready}; while :; do sleep 0.1; done",
        beat = beat.display(),
        ready = ready.display(),
    );
    let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    wait_for(&ready, "ready");
    wait_for(&beat, "beat");
    signal(-setsid_child(&mut child), 9);
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    let size_before = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(600));
    let size_after = std::fs::metadata(&beat).unwrap().len();
    assert_eq!(
        size_before, size_after,
        "child in its own session survived KILL"
    );
}

#[tokio::test]
async fn ctrl_c_and_ctrl_z_in_a_terminal() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let helper = wt.path().join("tty_helper.py");
    // The helper duplicates the wrap shape (ignored HUP/TERM/INT/QUIT
    // around bwrap, --default-signal for the agent) on a real pty.
    // Ctrl-C must reach the agent as INT. Ctrl-Z is tested for
    // sameness only: a session leader's group is orphaned, so
    // Linux drops TSTP's default action for it whether wrapped or
    // not; a real stop needs an interactive shell with job control
    // in between, which is the Engine trial's job.
    std::fs::write(
        &helper,
        r#"
import os, pty, sys, time, signal
signal.alarm(15)  # never hang holding the run lock
d, mode = sys.argv[1], sys.argv[2]
mark, ready = os.path.join(d, "mark"), os.path.join(d, "ready")
def wrap_argv(cmd):
    return ["sh", "-c", 'trap "" HUP TERM INT QUIT; exec "$@"', "sh",
        "bwrap", "--unshare-user", "--unshare-pid", "--bind", "/", "/", "--dev-bind", "/dev", "/dev",
        "--proc", "/proc", "--chdir", d, "--", "env", "--default-signal=HUP,TERM,INT,QUIT"] + cmd
if mode == "c":
    script = "trap 'echo trapped > %s; exit 44' INT; echo ready > %s; while :; do sleep 0.1; done" % (mark, ready)
    argv = wrap_argv(["/bin/sh", "-c", script])
    def child():
        os.tcsetpgrp(0, os.getpid())
        os.execvp(argv[0], argv)
    pid, fd = pty.fork()
    if pid == 0:
        child()
    for _ in range(100):
        if os.path.exists(ready):
            break
        time.sleep(0.05)
    assert os.path.exists(ready), "agent never became ready"
    os.write(fd, b"\x03")
    _, status = os.waitpid(pid, 0)
    assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == 44, status
    assert os.path.exists(mark)
else:
    # Same setting, wrapped and unwrapped: ^Z must behave alike.
    for wrapped in (False, True):
        argv = wrap_argv(["sleep", "30"]) if wrapped else ["sleep", "30"]
        def child(argv=argv):
            os.tcsetpgrp(0, os.getpid())
            os.execvp(argv[0], argv)
        pid, fd = pty.fork()
        if pid == 0:
            child()
        time.sleep(0.5)
        os.write(fd, b"\x1a")
        time.sleep(0.5)
        os.kill(pid, 0)  # still alive: orphaned groups drop TSTP
        os.kill(pid, 9)
        os.waitpid(pid, 0)
"#,
    )
    .unwrap();
    for mode in ["c", "z"] {
        let d = wt.path().join(mode);
        std::fs::create_dir(&d).unwrap();
        let out = Command::new("python3")
            .arg(&helper)
            .arg(&d)
            .arg(mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tty {mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = iso; // host() already gated on the real check
    }
}

/// The wrapped command line runs through a real tmux server of
/// its own, on its own socket: workers start that way, and the
/// command line must be complete in itself.
#[tokio::test]
async fn runs_through_a_real_tmux_server() {
    let Some(iso) = host().await else { return };
    let Some(tmux) = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("tmux"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED tmux: no tmux on PATH");
        return;
    };
    let wt = scratch();
    let marker = wt.path().join("ran");
    let session = format!("quark-isolation-test-{}", std::process::id());
    let socket = wt.path().join("tmux.sock");
    let script = format!("touch {marker}; sleep 30", marker = marker.display());
    let (argv, env) = iso
        .wrap_process_only(&spec(wt.path(), &script), ProcessOnlyOptions::default())
        .unwrap();
    let new = Command::new(&tmux)
        .args([
            "-L",
            socket.to_str().unwrap(),
            "new-session",
            "-d",
            "-s",
            &session,
            "-c",
            wt.path().to_str().unwrap(),
            &argv[0],
        ])
        .args(&argv[1..])
        .envs(&env)
        .status()
        .unwrap();
    assert!(new.success(), "tmux new-session failed");
    // Kill the server by its socket, only this test's server.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ran = false;
    while Instant::now() < deadline {
        if marker.exists() {
            ran = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = Command::new(&tmux)
        .args(["-L", &socket.to_string_lossy(), "kill-server"])
        .status();
    assert!(ran, "wrapped command did not run inside tmux");
}

#[tokio::test]
async fn ssh_config_works_inside() {
    let Some(iso) = host().await else { return };
    let Some(ssh) = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("ssh"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED ssh_config: no ssh on PATH");
        return;
    };
    let outside = Command::new(&ssh)
        .args(["-G", "example.com"])
        .output()
        .unwrap();
    if !outside.status.success() {
        eprintln!("SKIPPED ssh_config: ssh -G fails outside too");
        return;
    }
    let wt = scratch();
    let out = run(&iso, &spec(wt.path(), "ssh -G example.com"));
    assert!(
        out.status.success(),
        "ssh -G failed inside: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn check_reports_missing_and_failing_bwrap() {
    assert_eq!(
        check_process_only(Path::new("/definitely/not/bwrap")).await,
        Err(ProcessOnlyCheck::NoBubblewrap)
    );
    let dir = scratch();
    let fake = dir.path().join("bwrap");
    std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        check_process_only(&fake).await,
        Err(ProcessOnlyCheck::BwrapFailed(_))
    ));
}
