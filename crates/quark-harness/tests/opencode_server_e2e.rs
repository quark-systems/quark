//! Real-OpenCode proof for the `serve --stdio` sign: a `mini`
//! worker stays alive when its server child is stopped, and
//! [`quark_harness::opencode::server_state`] says `gone`.
//!
//! Ignored: needs `opencode` 2.6.7 and `script` on `PATH`. Uses only
//! a temporary HOME/XDG home and a cleared environment. Only the
//! saved serve pid and the saved script pid are ever killed.
//! Run with
//! `cargo test -p quark-harness --test opencode_server_e2e -- --ignored`.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

fn descendants(root: u32) -> HashMap<u32, u32> {
    let mut parent: HashMap<u32, u32> = HashMap::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_str().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some(rest) = stat.rsplit_once(')') {
            if let Some(ppid) = rest.1.split_whitespace().nth(1) {
                if let Ok(ppid) = ppid.parse() {
                    parent.insert(pid, ppid);
                }
            }
        }
    }
    let mut out = HashMap::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for (child, ppid) in &parent {
            if *ppid == pid {
                out.insert(*child, *ppid);
                stack.push(*child);
            }
        }
    }
    out
}

/// Quark's own configuration, as `wire()` hands it to a launch, is
/// seen by a real OpenCode 2.6.7 with web search off: the last
/// document `debug config --standalone` lists is the
/// `OPENCODE_CONFIG_CONTENT` one. Ignored: needs `opencode` 2.6.7.
/// Uses only a temporary HOME/XDG home and a cleared environment.
#[test]
#[ignore = "needs opencode 2.6.7; uses only a temporary home"]
fn quark_configuration_turns_web_search_off_for_real_opencode() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let reg = quark_harness::ManifestRegistry::builtin();
    let m = reg.get("opencode").unwrap();
    let wiring = quark_harness::opencode::wire(
        m,
        &tmp.path().join("tools"),
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeSet::new(),
        false,
    )
    .expect("OpenCode is wired")
    .unwrap();
    let content = &wiring.env["OPENCODE_CONFIG_CONTENT"];
    let mut env: std::collections::HashMap<String, String> = [
        ("PATH".to_string(), std::env::var("PATH").unwrap()),
        ("HOME".to_string(), home.to_str().unwrap().into()),
    ]
    .into_iter()
    .collect();
    for (k, v) in [
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local/state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
    ] {
        env.insert(k.into(), v.to_str().unwrap().into());
    }
    env.insert("OPENCODE_CONFIG_CONTENT".into(), content.clone());
    let out = std::process::Command::new("opencode")
        .args(["debug", "config", "--standalone"])
        .env_clear()
        .envs(&env)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sources: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("debug config lists sources");
    let docs: Vec<&serde_json::Value> = sources
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["type"] == "document")
        .collect();
    let last = docs.last().expect("a document source");
    assert_eq!(last["info"]["websearch"], false, "{last}");
}

fn argv(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| {
            b.split(|x| *x == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn wait_for<F: FnMut() -> bool>(mut f: F, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

#[test]
#[ignore = "needs opencode 2.6.7 and script on PATH; uses only a temporary home"]
fn killing_the_serve_child_leaves_mini_alive_and_server_state_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        home.join(".config/opencode/opencode.json"),
        r#"{"providers":{"fake":{"name":"Fake","package":"@ai-sdk/openai-compatible",
          "settings":{"baseURL":"http://127.0.0.1:9/v1","apiKey":"test"},
          "models":{"test":{"name":"test","limit":{"context":1000,"output":100}}}}}}"#,
    )
    .unwrap();
    let mut env: HashMap<String, String> = [
        ("PATH".to_string(), std::env::var("PATH").unwrap()),
        ("HOME".to_string(), home.to_str().unwrap().into()),
        ("TERM".to_string(), "xterm-256color".into()),
    ]
    .into_iter()
    .collect();
    for (k, v) in [
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local/state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
    ] {
        env.insert(k.into(), v.to_str().unwrap().into());
    }
    let inner = "opencode mini --standalone --model fake/test --session ses_e2e --prompt=hello";
    let mut child = std::process::Command::new("script")
        .args(["-qec", inner, "/dev/null"])
        .current_dir(&work)
        .env_clear()
        .envs(&env)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let root = child.id();
    let present = wait_for(
        || {
            quark_harness::opencode::server_state(root)
                == quark_harness::opencode::ServerState::Present
        },
        30,
    );
    assert!(present, "the serve --stdio child never appeared");
    std::thread::sleep(Duration::from_secs(1));
    let serve_pid = descendants(root)
        .keys()
        .copied()
        .find(|pid| {
            let a = argv(*pid);
            a.get(1).is_some_and(|x| x == "serve") && a.iter().any(|x| x == "--stdio")
        })
        .expect("no serve --stdio descendant to stop");
    // Stop only a descendant of the process this test started, and
    // only while that root is still running: never search the whole
    // process list for a command line.
    assert!(
        child.try_wait().unwrap().is_none(),
        "the root process this test started has exited; stopping nothing"
    );
    assert!(
        descendants(root).contains_key(&serve_pid),
        "the target is no longer a descendant of the root this test started"
    );
    assert!(std::process::Command::new("kill")
        .args(["-TERM", &serve_pid.to_string()])
        .status()
        .unwrap()
        .success());
    let gone = wait_for(
        || {
            quark_harness::opencode::server_state(root)
                == quark_harness::opencode::ServerState::Gone
        },
        2,
    );
    assert!(gone, "server_state never reported gone");
    // The mini process itself (not the `script` wrapper) stays alive.
    let mini_alive = descendants(root).keys().any(|pid| {
        let a = argv(*pid);
        a.first().is_some_and(|x| x.ends_with("opencode")) && a.get(1).is_some_and(|x| x == "mini")
    });
    assert!(mini_alive, "mini exited with its server");
    // Stop only the saved pids we started: the script wrapper, and
    // any mini descendant still alive.
    let minis: Vec<u32> = descendants(root)
        .keys()
        .copied()
        .filter(|pid| {
            let a = argv(*pid);
            a.first().is_some_and(|x| x.ends_with("opencode"))
                && a.get(1).is_some_and(|x| x == "mini")
        })
        .collect();
    for pid in minis {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &root.to_string()])
        .status();
    let _ = child.wait();
}
