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

/// Write a stand-in script through a child process, so the
/// file is closed (and executable) before any test runs it:
/// writing it from this process and running it at once races
/// with another thread's child still holding it open
/// ("Text file busy").
fn write_script(path: &Path, script: impl AsRef<str>) {
    use std::io::Write;
    let mut sh = std::process::Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = sh.stdin.take().unwrap();
    stdin.write_all(script.as_ref().as_bytes()).unwrap();
    drop(stdin);
    assert!(sh.wait().unwrap().success(), "writing {}", path.display());
}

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

/// An owned sandbox child. On drop, if the child was never waited
/// for, it kills the process group it started (by the saved pid,
/// which is the group id when the child made its own session) and
/// waits, so a panic or failed assertion cannot leave bwrap and
/// its agent running — including when the outer bwrap has already
/// died but the process inside lives on. While the child has not
/// been waited for, its id cannot be given to anybody else, so the
/// group kill is sent first and the wait after; a failing kill (no
/// such group) is ignored. If the child was already waited for,
/// the pid may belong to somebody else by then, so nothing is
/// signalled.
struct SandboxChild {
    child: Option<Child>,
    group: bool,
    waited: bool,
}

impl SandboxChild {
    fn id(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.as_mut().unwrap().try_wait()?;
        if status.is_some() {
            // try_wait took the exit status: the child has been
            // waited for, and its id may be reused from here on.
            self.waited = true;
        }
        Ok(status)
    }
    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.waited = true;
        self.child.as_mut().unwrap().wait()
    }
    /// Signal the child's process group (its pid is the group id
    /// when the child made its own session).
    fn signal_group(&self, sig: i32) {
        signal(-(self.id() as i32), sig);
    }
}

impl Drop for SandboxChild {
    fn drop(&mut self) {
        if self.waited {
            return;
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        // Kill the group FIRST, before waiting: while the child has
        // not been waited for, its id cannot be reused, and the
        // agent inside may still be running even if the outer
        // bwrap has already died. A failing kill (no such group)
        // is ignored.
        if self.group {
            let _ = unsafe { kill(-(child.id() as i32), 9) };
        } else {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn spawn_wrap(iso: &HostIsolation, s: &ProcessSpec, setsid: bool) -> SandboxChild {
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
    SandboxChild {
        child: Some(cmd.spawn().unwrap()),
        group: setsid,
        waited: false,
    }
}

/// A loop that ends by itself after about 60 seconds, longer than
/// any test needs, so a sandbox started by a test that is itself
/// killed (SIGKILL, timeout) does not run forever.
const LOOP_60: &str = "i=0; while [ $i -lt 600 ]; do sleep 0.1; i=$((i + 1)); done";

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
    assert_eq!(unsafe { kill(pid, sig) }, 0, "kill({pid}, {sig})");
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

/// A helper process the test started itself, stopped only by its
/// saved pid, on drop too (so a panic cannot leave it running).
struct OwnedProcess(Child);

impl OwnedProcess {
    fn start(mut cmd: Command) -> Self {
        Self(
            cmd.stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.0.wait()
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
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

#[tokio::test]
async fn wrapper_survives_the_thread_that_started_it_without_die_with_parent() {
    let Some(iso) = host().await else { return };
    let quark_isolation::Sandbox::Bubblewrap(exe) = iso.sandbox() else {
        eprintln!("SKIPPED die_with_parent: no bwrap on this host");
        return;
    };
    let exe = exe.clone();
    // No --die-with-parent: this test proves the wrapper survives
    // the thread that started it. The starting thread ends at once,
    // so the guard must be sent with the child and dropped here.
    let (tx, rx) = std::sync::mpsc::channel::<SandboxChild>();
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let beat = dir.path().join("beat");
    let argv = process_only_argv(&exe, Path::new("/tmp"), ProcessOnlyOptions::default());
    assert!(!argv.contains(&"--die-with-parent".to_string()));
    let (ready_in, beat_in) = (ready.clone(), beat.clone());
    std::thread::spawn(move || {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .arg("/bin/sh")
            .arg("-c")
            .arg(format!(
                "touch {}; i=0; while [ $i -lt 600 ]; do echo x >> {}; sleep 0.1; i=$((i + 1)); done",
                ready_in.display(),
                beat_in.display()
            ))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is a single syscall, safe in pre_exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc_setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let _ = tx.send(SandboxChild {
            child: Some(cmd.spawn().unwrap()),
            group: true,
            waited: false,
        });
    });
    let mut child = rx.recv().unwrap();
    wait_for(&ready, "ready");
    wait_for(&beat, "beat");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wrapper died when its starting thread ended"
    );
    // Kill the whole group: killing bwrap alone leaves the
    // process inside running (that is the point of the group).
    child.signal_group(9);
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    // The process inside must be gone too.
    let before = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(before, std::fs::metadata(&beat).unwrap().len());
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
    let ready = wt.path().join("shm-ready");
    let stop = wt.path().join("shm-stop");
    let helper = wt.path().join("shm-helper.py");
    // The helper signals readiness with a file and removes its
    // segment when told to stop, also when the check fails.
    std::fs::write(
        &helper,
        format!(
            "import ctypes, os, time\n\
             libc = ctypes.CDLL(None)\n\
             libc.shmget.restype = ctypes.c_int\n\
             libc.shmat.restype = ctypes.c_void_p\n\
             id = libc.shmget({key}, 64, 0o1000 | 0o644)\n\
             assert id >= 0, id\n\
             addr = libc.shmat(id, None, 0)\n\
             ctypes.memmove(addr, b'shared', 6)\n\
             open({ready:?}, 'w').close()\n\
             deadline = time.time() + 60\n\
             while not os.path.exists({stop:?}) and time.time() < deadline:\n\
             \x20   time.sleep(0.05)\n\
             libc.shmctl(id, 0, None)\n",
            ready = ready.display().to_string(),
            stop = stop.display().to_string(),
        ),
    )
    .unwrap();
    let mut helper_cmd = Command::new("python3");
    helper_cmd.arg(&helper);
    let mut outside = OwnedProcess::start(helper_cmd);
    wait_for(&ready, "shm ready");
    let inside_py = format!(
        "import ctypes; libc=ctypes.CDLL(None); \
         libc.shmget.restype=ctypes.c_int; libc.shmat.restype=ctypes.c_void_p; \
         id=libc.shmget({key}, 64, 0); assert id>=0, id; \
         addr=libc.shmat(id, None, 0); \
         assert ctypes.string_at(addr, 6) == b'shared', ctypes.string_at(addr, 6)",
    );
    let out = run(&iso, &spec(wt.path(), &format!("python3 -c {inside_py:?}")));
    // Stop the helper so it removes the segment, then assert.
    // (If the assertion above panics first, OwnedProcess's drop
    // kills the helper by its saved pid.)
    std::fs::write(&stop, "").unwrap();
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
             echo ready > {ready}; {LOOP_60}",
            mark = mark.display(),
            ready = ready.display(),
        );
        let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
        wait_for(&ready, "ready");
        child.signal_group(sig);
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(code), "signal {name}");
        assert!(mark.exists(), "agent did not trap {name}");
    }
}

#[tokio::test]
async fn agent_keeps_default_signal_handling() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    // SigIgn in /proc/self/status: HUP(1), INT(2), QUIT(3) and
    // TERM(15) must not be ignored for the agent (dash has no
    // `trap -p`, so read the mask instead).
    let out = run(
        &iso,
        &spec(
            wt.path(),
            "python3 -c \"import sys; sig=int([l for l in open('/proc/self/status') if l.startswith('SigIgn')][0].split()[1], 16); sys.exit(1 if any(sig >> (s - 1) & 1 for s in (1, 2, 3, 15)) else 0)\"",
        ),
    );
    assert!(
        out.status.success(),
        "agent inherited an ignored HUP/INT/QUIT/TERM: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn signal_to_outer_pid_only_does_not_reach_the_agent() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let mark = wt.path().join("mark");
    let ready = wt.path().join("ready");
    let script = format!(
        "trap 'echo trapped > {mark}; exit 42' HUP; \
         echo ready > {ready}; {LOOP_60}",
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
    child.signal_group(9);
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
        "trap '' HUP; setsid sh -c 'i=0; while [ $i -lt 300 ]; do echo x >> {beat}; sleep 0.2; i=$((i + 1)); done' & \
         echo ready > {ready}; {LOOP_60}",
        beat = beat.display(),
        ready = ready.display(),
    );
    let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    wait_for(&ready, "ready");
    wait_for(&beat, "beat");
    child.signal_group(9);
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
    // The helper runs the real argv from `wrap_process_only` on a
    // real pty. Ctrl-C must reach the agent as INT. Ctrl-Z is
    // tested for sameness only: a session leader's group is
    // orphaned, so Linux drops TSTP's default action for it
    // whether wrapped or not; a real stop needs an interactive
    // shell with job control in between, which is the Engine
    // trial's job.
    std::fs::write(
        &helper,
        r#"
import json, os, pty, sys, time, signal
signal.alarm(15)  # never hang holding the run lock
d, mode, argv_file = sys.argv[1], sys.argv[2], sys.argv[3]
mark, ready = os.path.join(d, "mark"), os.path.join(d, "ready")
argv = json.load(open(argv_file))
def child(argv=argv):
    os.tcsetpgrp(0, os.getpid())
    os.execvp(argv[0], argv)
if mode == "c":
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
        argv2 = argv if wrapped else ["sleep", "30"]
        def child(argv=argv2):
            os.tcsetpgrp(0, os.getpid())
            os.execvp(argv[0], argv)
        pid, fd = pty.fork()
        if pid == 0:
            child()
        time.sleep(0.5)
        os.write(fd, b"\x1a")
        time.sleep(0.5)
        os.kill(pid, 0)  # still alive: orphaned groups drop TSTP
        # pty.fork makes the child leader of its own group, so a
        # group KILL ends the process inside too, not only bwrap.
        os.killpg(pid, 9)
        os.waitpid(pid, 0)
"#,
    )
    .unwrap();
    fn write_argv_json(path: &Path, argv: &[String]) {
        let mut out = String::from("[");
        for (i, a) in argv.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            for c in a.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        out.push(']');
        std::fs::write(path, out).unwrap();
    }
    for (mode, script) in [
        (
            "c",
            format!(
                "trap 'echo trapped > {}; exit 44' INT; echo ready > {}; {LOOP_60}",
                wt.path().join("c").join("mark").display(),
                wt.path().join("c").join("ready").display(),
            ),
        ),
        ("z", "sleep 30".to_string()),
    ] {
        let d = wt.path().join(mode);
        std::fs::create_dir(&d).unwrap();
        let (argv, _env) = iso
            .wrap_process_only(&spec(&d, &script), ProcessOnlyOptions::default())
            .unwrap();
        let argv_file = d.join("argv.json");
        write_argv_json(&argv_file, &argv);
        let out = Command::new("python3")
            .arg(&helper)
            .arg(&d)
            .arg(mode)
            .arg(&argv_file)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tty {mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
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
async fn guard_kills_the_sandbox_when_the_closure_panics() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let ready = wt.path().join("ready");
    let beat = wt.path().join("beat");
    let script = format!(
        "echo ready > {ready}; i=0; while [ $i -lt 600 ]; do echo x >> {beat}; sleep 0.1; i=$((i + 1)); done",
        ready = ready.display(),
        beat = beat.display(),
    );
    let guard = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    let pid = guard.id();
    wait_for(&ready, "ready");
    wait_for(&beat, "beat");
    assert!(alive(pid));
    // The guard is dropped by the unwind: without its Drop the
    // sandbox would keep beating for the full 60 seconds.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        assert!(alive(guard.id()), "sandbox died before the panic");
        // `guard` is dropped by this unwind, not explicitly.
        panic!("guard test: unwinding with the sandbox still running");
    }));
    assert!(result.is_err());
    assert!(
        !alive(pid),
        "guard did not kill sandbox pid {pid} on unwind"
    );
    let before = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        before,
        std::fs::metadata(&beat).unwrap().len(),
        "agent inside the sandbox survived the guard"
    );
}

/// Killing only the outer bwrap (by its id, not the group) leaves
/// the agent inside beating. Dropping the guard — without ever
/// waiting for the child — must still end it, by killing the group
/// first and waiting after.
#[tokio::test]
async fn guard_kills_the_agent_when_only_the_outer_bwrap_died() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    let ready = wt.path().join("ready");
    let beat = wt.path().join("beat");
    let script = format!(
        "echo ready > {ready}; i=0; while [ $i -lt 600 ]; do echo x >> {beat}; sleep 0.1; i=$((i + 1)); done",
        ready = ready.display(),
        beat = beat.display(),
    );
    let guard = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    let pid = guard.id();
    wait_for(&ready, "ready");
    wait_for(&beat, "beat");
    assert!(alive(pid));
    // Kill the outer pid only, by the saved id. Do not wait for
    // the child: the guard must cope with the outer process
    // already being dead (or a zombie) while the agent lives on.
    signal(pid as i32, 9);
    std::thread::sleep(Duration::from_millis(300));
    let before = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        std::fs::metadata(&beat).unwrap().len() > before,
        "agent inside stopped when only the outer bwrap was killed"
    );
    drop(guard);
    let after_drop = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        after_drop,
        std::fs::metadata(&beat).unwrap().len(),
        "agent inside survived dropping the guard"
    );
    assert!(!alive(pid), "outer bwrap pid {pid} still present");
}

#[tokio::test]
async fn check_reports_missing_and_failing_bwrap() {
    assert_eq!(
        check_process_only(Path::new("/definitely/not/bwrap")).await,
        Err(ProcessOnlyCheck::ProgramMissing(
            "/definitely/not/bwrap".into()
        ))
    );
    let dir = scratch();
    let fake = dir.path().join("bwrap");
    write_script(&fake, "#!/bin/sh\nexit 1\n");
    assert!(matches!(
        check_process_only(&fake).await,
        Err(ProcessOnlyCheck::BwrapFailed(_))
    ));
}

#[tokio::test]
async fn server_walk_finds_a_child_through_the_wrapper() {
    let Some(iso) = host().await else { return };
    let wt = scratch();
    // A stand-in `opencode serve --stdio`: argv[0] ends in
    // `opencode`, argv[1] is `serve`, and it stays alive.
    let fake = wt.path().join("opencode");
    // A real binary, so its cmdline[0] is the `opencode` path (a
    // shebang script's cmdline[0] is the interpreter instead).
    if !Command::new("cc")
        .args(["-o", &fake.to_string_lossy(), "-x", "c", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok_and(|mut c| {
            use std::io::Write;
            let _ = c
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"#include <unistd.h>\nint main(void){ sleep(30); return 0; }\n");
            c.wait().is_ok_and(|s| s.success())
        })
    {
        eprintln!("SKIPPED server_walk: cc missing or failed");
        return;
    }
    let ready = wt.path().join("ready");
    let script = format!(
        "{fake} serve --stdio & echo ready > {ready}; wait",
        fake = fake.display(),
        ready = ready.display()
    );
    let mut child = spawn_wrap(&iso, &spec(wt.path(), &script), true);
    wait_for(&ready, "ready");
    // Walk the host /proc from the outer pid, as the OpenCode
    // server check does from the session's pid: the child inside
    // the namespace must be reachable by ppid through bwrap.
    // The host pid of the server child, when one is found.
    let server_pid = |root: u32| -> Option<u32> {
        let mut by_pid = std::collections::HashMap::new();
        for e in std::fs::read_dir("/proc").unwrap() {
            let Ok(e) = e else { continue };
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
                continue;
            };
            let Some(rest) = stat.rsplit_once(')') else {
                continue;
            };
            let Some(ppid) = rest
                .1
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let argv = std::fs::read(e.path().join("cmdline"))
                .map(|b| {
                    b.split(|x| *x == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            by_pid.insert(pid, (ppid, argv));
        }
        let mut stack = vec![root];
        let mut seen = std::collections::HashSet::new();
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            for (child_pid, (ppid, argv)) in &by_pid {
                if *ppid == pid {
                    if argv.first().is_some_and(|a| a.ends_with("opencode"))
                        && argv.get(1).is_some_and(|a| a == "serve")
                        && argv.iter().any(|a| a == "--stdio")
                    {
                        return Some(*child_pid);
                    }
                    stack.push(*child_pid);
                }
            }
        }
        None
    };
    let Some(server) = server_pid(child.id()) else {
        panic!("server child not found through the wrapper");
    };
    assert!(alive(server), "server child {server} not running");
    child.signal_group(9);
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    // The remembered host pid itself must be gone (a zombie counts
    // as gone: a PID 1 that does not reap orphans leaves the entry).
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let gone = std::fs::read_to_string(format!("/proc/{server}/status"))
            .map(|s| s.lines().any(|l| l.starts_with("State:\tZ")))
            .unwrap_or(true);
        if gone {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("server child {server} survived the group kill");
}
