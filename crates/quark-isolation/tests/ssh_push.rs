//! `git push` over ssh from inside the process-only wrapper,
//! against an sshd this test starts itself on 127.0.0.1: own host
//! keys, own client key, own bare repository. Skips with a clear
//! message when sshd or the wrapper is not usable here.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// A free high port on 127.0.0.1, so parallel runs never collide
/// on a fixed one (or probe another run's sshd).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

use quark_core::isolation::{Policy, ProcessSpec};
use quark_core::IsolationMode;
use quark_isolation::{HostIsolation, ProcessOnlyOptions};

fn have(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file() || d.join(name).exists()))
        .unwrap_or(false)
}

fn run(args: &[&str], cwd: Option<&Path>, env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(args[0]);
    cmd.args(&args[1..]);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

fn ok(output: &std::process::Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn git_push_over_ssh_from_inside_the_wrapper() {
    if !have("sshd") || !have("ssh-keygen") || !have("ssh") || !have("git") {
        eprintln!("SKIPPED git_push_over_ssh: sshd, ssh-keygen, ssh or git missing");
        return;
    }
    let iso = HostIsolation::detect().await;
    if iso.check_process_only().await.is_err() {
        eprintln!("SKIPPED git_push_over_ssh: process-only check failed on this host");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(root.join("sshd")).unwrap();
    // Host keys and client key, all inside the temp dir.
    ok(
        &run(
            &[
                "ssh-keygen",
                "-t",
                "ed25519",
                "-f",
                &root.join("sshd/ssh_host_ed25519_key").to_string_lossy(),
                "-N",
                "",
                "-q",
            ],
            None,
            &[],
        ),
        "host key",
    );
    let client = home.join(".ssh/id_ed25519");
    ok(
        &run(
            &[
                "ssh-keygen",
                "-t",
                "ed25519",
                "-f",
                &client.to_string_lossy(),
                "-N",
                "",
                "-q",
            ],
            None,
            &[],
        ),
        "client key",
    );
    std::fs::copy(
        home.join(".ssh/id_ed25519.pub"),
        home.join(".ssh/authorized_keys"),
    )
    .unwrap();
    let bare = root.join("bare.git");
    ok(
        &run(
            &["git", "init", "-q", "--bare", &bare.to_string_lossy()],
            None,
            &[],
        ),
        "bare repo",
    );
    // Start sshd on a free port, trying another when it cannot bind
    // the first (a race with another run taking the port between the
    // probe and the bind). Its stderr goes to a file in the temp
    // dir: a DEBUG1 pipe nobody reads would fill and block sshd.
    let sshd_exe = if Path::new("/usr/sbin/sshd").is_file() {
        "/usr/sbin/sshd"
    } else {
        "sshd"
    };
    let sshd_log = root.join("sshd/sshd.log");
    let mut sshd = None;
    for _attempt in 0..5 {
        let port = free_port();
        std::fs::write(
            home.join(".ssh/config"),
            format!(
                "Host testhost\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  IdentityFile {key}\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  GlobalKnownHostsFile /dev/null\n",
                user = whoami(),
                key = client.display(),
            ),
        )
        .unwrap();
        let sshd_config = root.join("sshd/sshd_config");
        std::fs::write(
            &sshd_config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nPidFile {pid}\nHostKey {hostkey}\nAuthorizedKeysFile {auth}\nPasswordAuthentication no\nPubkeyAuthentication yes\nChallengeResponseAuthentication no\nUsePAM no\nPermitRootLogin no\nStrictModes no\nLogLevel DEBUG1\n",
                pid = root.join("sshd/sshd.pid").display(),
                hostkey = root.join("sshd/ssh_host_ed25519_key").display(),
                auth = home.join(".ssh/authorized_keys").display(),
            ),
        )
        .unwrap();
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&sshd_log)
            .unwrap();
        let mut cmd = Command::new(sshd_exe);
        cmd.arg("-D")
            .arg("-e")
            .arg("-f")
            .arg(&sshd_config)
            .stdout(Stdio::null())
            .stderr(log_file);
        // Die with the test process: if the test is killed or
        // interrupted, its Drop never runs, so ask the kernel to
        // SIGKILL sshd when its parent dies (same spirit as
        // PR 928's guards, which only cover panics). The getppid
        // check covers a parent that died before pre_exec ran.
        // SAFETY: prctl and getppid are single syscalls, safe in
        // pre_exec.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() == 1 {
                    return Err(std::io::Error::other("parent already dead"));
                }
                Ok(())
            });
        }
        let mut candidate = cmd.spawn().expect("spawn sshd");
        // Bounded poll for the listener; an sshd that has already
        // exited (cannot bind) is retried on another port at once.
        let mut up = false;
        for _ in 0..40 {
            if candidate.try_wait().is_ok_and(|s| s.is_some()) {
                break;
            }
            let probe = Command::new("ssh")
                .args([
                    "-F",
                    &home.join(".ssh/config").to_string_lossy(),
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=1",
                    "testhost",
                    "true",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if probe.is_ok_and(|s| s.success()) {
                up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if up {
            sshd = Some(Sshd(candidate));
            break;
        }
        let _ = candidate.kill();
        let _ = candidate.wait();
    }
    // Kept alive only by its Drop, which kills the sshd on scope exit.
    let Some(_sshd) = sshd else {
        panic!(
            "sshd did not listen on any of 5 free ports; sshd log:\n{}",
            std::fs::read_to_string(&sshd_log).unwrap_or_default()
        );
    };
    // A worktree to push from, with one commit.
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let env: &[(&str, &str)] = &[
        ("HOME", home.to_str().unwrap()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    ok(
        &run(
            &["git", "init", "-q", "-b", "main", &work.to_string_lossy()],
            None,
            env,
        ),
        "init work",
    );
    ok(
        &run(
            &["git", "config", "user.email", "t@example.com"],
            Some(&work),
            env,
        ),
        "user.email",
    );
    ok(
        &run(&["git", "config", "user.name", "t"], Some(&work), env),
        "user.name",
    );
    std::fs::write(work.join("file"), "x\n").unwrap();
    ok(&run(&["git", "add", "."], Some(&work), env), "add");
    ok(
        &run(&["git", "commit", "-qm", "x"], Some(&work), env),
        "commit",
    );
    let url = format!("ssh://{}@testhost{}", whoami(), bare.display());
    ok(
        &run(&["git", "remote", "add", "origin", &url], Some(&work), env),
        "remote add",
    );
    // Push from inside the wrapper, with the same HOME the outside
    // command uses: the ssh client configuration must survive the
    // namespace, and the push must land in the bare repository.
    let spec = ProcessSpec {
        argv: vec![
            "git".into(),
            "push".into(),
            "origin".into(),
            "HEAD:main".into(),
        ],
        cwd: work.clone(),
        env: BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            // ssh reads its user config from the passwd entry, not
            // $HOME, so the test's own config is named explicitly.
            (
                "GIT_SSH_COMMAND".into(),
                format!(
                    "ssh -F {} -v -o BatchMode=yes",
                    home.join(".ssh/config").display()
                ),
            ),
        ]),
        mode: IsolationMode::Native,
        policy: Policy::default(),
    };
    let (argv, wenv) = iso
        .wrap_process_only(&spec, ProcessOnlyOptions::default())
        .unwrap();
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(&work).envs(&wenv);
    let pushed = cmd.output().unwrap();
    assert!(
        pushed.status.success(),
        "push inside the wrapper failed: {}\nsshd log:\n{}",
        String::from_utf8_lossy(&pushed.stderr),
        std::fs::read_to_string(root.join("sshd/sshd.log")).unwrap_or_default()
    );
    let refs = run(
        &["git", "--git-dir", &bare.to_string_lossy(), "show-ref"],
        None,
        &[],
    );
    assert!(
        String::from_utf8_lossy(&refs.stdout).contains("refs/heads/main"),
        "push did not land in the bare repository: {}",
        String::from_utf8_lossy(&refs.stdout)
    );
}

/// Kills the sshd it owns when the test ends, even on a panic.
struct Sshd(Child);
impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn whoami() -> String {
    String::from_utf8(
        Command::new("id")
            .arg("-un")
            .output()
            .expect("run id -un")
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string()
}
