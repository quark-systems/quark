//! Secrets on a Linux machine (`quarkd::secrets::local`): which store a
//! secret goes to, how it is read when the system keyring changes, and the
//! whole path through a hosted quarkd. Every test has a bus of its own
//! (`dbus-daemon`) with a fake Secret Service, or none: never the keyring of
//! the person running them.
#![cfg(target_os = "linux")]

#[path = "../../quark-supervisor/tests/common/mod.rs"]
mod common;
#[path = "../../quark-gh/tests/fake/mod.rs"]
mod fake;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use fake::{Bus, FakeKeyring};
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::Secrets as _;
use quark_systems::{KeyringState, SecretPlace};
use quarkd::secrets::keyring::Keyring;
use quarkd::secrets::local::LocalSecrets;
use quarkd::secrets::SecretStore as _;
use serde_json::{json, Value};

const A: &str = "quark/projects/p/secrets/sec_a00001";
const B: &str = "quark/projects/p/secrets/sec_b00001";

fn open(home: &Path, bus: &str) -> LocalSecrets {
    LocalSecrets::new(
        home,
        Keyring::at(bus).with_timeout(Duration::from_millis(1500)),
    )
}

/// No bus at all.
fn no_bus(home: &Path) -> String {
    format!("unix:path={}", home.join("no-bus").display())
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// The files under `dir` that hold `text`.
fn holding(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let (path, kind) = (e.path(), e.file_type().unwrap());
        if kind.is_dir() {
            out.extend(holding(&path, text));
        } else if kind.is_file() {
            let raw = std::fs::read(&path).unwrap();
            if raw.windows(text.len()).any(|w| w == text.as_bytes()) {
                out.push(path);
            }
        }
    }
    out
}

#[tokio::test]
async fn an_unlocked_keyring_keeps_the_secret() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let s = open(home.path(), &bus.address);

    s.set(A, "made up-1").await.unwrap();
    assert_eq!(keyring.values(), ["made up-1"]);
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::Keyring);
    assert!(holding(home.path(), "made up-1").is_empty());
    assert!(!home.path().join("secrets/key").exists(), "nothing sealed");

    // Replacing leaves one value; another start reads it.
    s.set(A, "made-up-2").await.unwrap();
    assert_eq!(keyring.values(), ["made-up-2"]);
    assert!(!s.kept(A).unwrap().old_copy);
    let again = open(home.path(), &bus.address);
    assert_eq!(again.get(A).await.unwrap(), "made-up-2");

    // Another home on the same keyring has its own.
    let other_home = tempfile::tempdir().unwrap();
    let other = open(other_home.path(), &bus.address);
    other.set(A, "other").await.unwrap();
    other.delete(A).await.unwrap();
    assert_eq!(s.get(A).await.unwrap(), "made-up-2");

    s.delete(A).await.unwrap();
    assert!(keyring.values().is_empty());
    assert!(s.get(A).await.is_err());
    let now = s.storage().await;
    assert_eq!(now.place, Some(SecretPlace::Keyring));
    assert_eq!((now.in_keyring, now.old_copies), (0, 0));
}

/// A keyring that is missing, locked, empty, silent or that locks between
/// the check and the write is not usable: the file takes the secret.
#[tokio::test]
async fn an_unusable_keyring_leaves_the_file() {
    let bus = Bus::start();
    let empty_bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let gone = tempfile::tempdir().unwrap();
    type Change = fn(&mut fake::State);
    let cases: [(&str, &str, Change, KeyringState); 6] = [
        ("no bus", &no_bus(gone.path()), |_| {}, KeyringState::Absent),
        (
            "no service",
            &empty_bus.address,
            |_| {},
            KeyringState::Absent,
        ),
        (
            "locked",
            &bus.address,
            |k| k.locked = true,
            KeyringState::Locked,
        ),
        (
            "no default",
            &bus.address,
            |k| k.no_default = true,
            KeyringState::Absent,
        ),
        (
            "silent",
            &bus.address,
            |k| k.silent = true,
            KeyringState::Failing,
        ),
        (
            "locks",
            &bus.address,
            |k| k.locks_on_create = true,
            KeyringState::Locked,
        ),
    ];
    for (what, address, change, state) in cases {
        keyring.change(|k| *k = fake::State::default());
        keyring.change(change);
        let home = tempfile::tempdir().unwrap();
        let s = open(home.path(), address);
        let started = std::time::Instant::now();
        s.set(A, "made-up").await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(8), "{what}");
        assert_eq!(s.kept(A).unwrap().place, SecretPlace::File, "{what}");
        assert_eq!(s.get(A).await.unwrap(), "made-up", "{what}");
        assert!(keyring.values().is_empty(), "{what}");
        assert_eq!(keyring.prompts_shown(), 0, "{what}: nobody was asked");
        let now = s.storage().await;
        assert_eq!(now.keyring, Some(state), "{what}");
        assert_eq!(now.place, Some(SecretPlace::File), "{what}");
        assert_eq!(now.problem, None, "{what}");
        assert!(holding(home.path(), "made-up").is_empty(), "{what}: sealed");
        assert_eq!(mode(&home.path().join("secrets")), 0o700);
        assert_eq!(mode(&home.path().join("secrets/key")), 0o600);
        assert_eq!(mode(&home.path().join("secrets/secrets.json")), 0o600);
    }
}

#[tokio::test]
async fn a_keyring_that_locks_after_saving_is_named_not_worked_around() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let s = open(home.path(), &bus.address);
    s.set(A, "made-up").await.unwrap();

    for hides in [false, true] {
        keyring.change(|k| (k.locked, k.hides_locked) = (true, hides));
        let e = s.get(A).await.unwrap_err();
        assert!(e.contains("keyring is locked"), "{e}");
        assert!(e.contains("Unlock it"), "says what to do: {e}");
    }
    let now = s.storage().await;
    assert_eq!(now.in_keyring, 1);
    assert!(now.problem.unwrap().contains("locked"));
    // Not lost, and not copied to the file.
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::Keyring);
    assert!(!home.path().join("secrets/key").exists());

    keyring.change(|k| k.locked = false);
    assert_eq!(s.get(A).await.unwrap(), "made-up");
    assert_eq!(s.storage().await.problem, None);

    // Gone altogether, as after a restart nobody signed in after.
    let later = open(home.path(), &no_bus(home.path()));
    let e = later.get(A).await.unwrap_err();
    assert!(e.contains("isn't running here"), "{e}");

    // Deleted in the keyring behind Quark's back: that is what it says.
    keyring.change(|k| k.items.clear());
    let e = s.get(A).await.unwrap_err();
    assert!(e.contains("no longer has this secret"), "{e}");
    assert_eq!(keyring.prompts_shown(), 0);
}

#[tokio::test]
async fn replacing_moves_a_secret_and_removes_the_old_copy() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let s = open(home.path(), &bus.address);
    s.set(A, "in-keyring").await.unwrap();

    // To the file while the keyring is locked: it still has the old value,
    // and Quark says so.
    keyring.change(|k| k.locked = true);
    s.set(A, "in-file").await.unwrap();
    let kept = s.kept(A).unwrap();
    assert_eq!((kept.place, kept.old_copy), (SecretPlace::File, true));
    assert_eq!(s.get(A).await.unwrap(), "in-file");
    assert_eq!(keyring.values(), ["in-keyring"]);
    assert_eq!(s.storage().await.old_copies, 1);

    // Deleted once the keyring is unlocked. The secret stays in the file.
    keyring.change(|k| k.locked = false);
    assert_eq!(s.storage().await.old_copies, 0);
    assert!(keyring.values().is_empty());
    let kept = s.kept(A).unwrap();
    assert_eq!((kept.place, kept.old_copy), (SecretPlace::File, false));

    // Back to the keyring with the next value: the sealed one goes.
    s.set(A, "in-keyring-again").await.unwrap();
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::Keyring);
    assert_eq!(keyring.values(), ["in-keyring-again"]);
    let record = std::fs::read_to_string(home.path().join("secrets/secrets.json")).unwrap();
    assert!(!record.contains("sealed"), "{record}");
}

#[tokio::test]
async fn removing_from_a_locked_keyring_finishes_when_it_unlocks() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let s = open(home.path(), &bus.address);
    s.set(A, "made-up-a").await.unwrap();
    s.set(B, "made-up-b").await.unwrap();

    for hides in [false, true] {
        keyring.change(|k| (k.locked, k.hides_locked) = (true, hides));
        s.delete(A).await.unwrap();
        assert!(s.kept(A).is_none());
        assert_eq!(s.storage().await.old_copies, 1, "still there, and said so");
    }

    // The next start finishes it, and leaves the other secret alone.
    keyring.change(|k| k.locked = false);
    let later = open(home.path(), &bus.address);
    later.clear_old_copies().await;
    assert_eq!(keyring.values(), ["made-up-b"]);
    assert_eq!(later.storage().await.old_copies, 0);
    assert_eq!(later.get(B).await.unwrap(), "made-up-b");
}

#[tokio::test]
async fn the_file_refuses_a_missing_wrong_or_open_key() {
    let home = tempfile::tempdir().unwrap();
    let s = open(home.path(), &no_bus(home.path()));
    let (key, record) = (
        home.path().join("secrets/key"),
        home.path().join("secrets/secrets.json"),
    );
    s.set(A, "made-up").await.unwrap();
    let good = std::fs::read(&key).unwrap();

    // Missing: refused, and never made anew while something is sealed.
    std::fs::remove_file(&key).unwrap();
    assert!(s.get(A).await.unwrap_err().contains("missing"));
    assert!(s.set(B, "another").await.unwrap_err().contains("missing"));
    assert!(!key.exists());
    assert!(s.storage().await.problem.unwrap().contains("backup"));

    // Another key: refused before it seals anything.
    let write = |raw: &[u8]| {
        std::fs::write(&key, raw).unwrap();
        chmod(&key, 0o600);
    };
    write(&[9; 32]);
    assert!(s.get(A).await.unwrap_err().contains("isn't the key"));
    assert!(s.set(B, "another").await.is_err());
    write(b"short");
    assert!(s.get(A).await.unwrap_err().contains("32 bytes"));

    // Open to others: refused, with the fix.
    write(&good);
    for path in [&key, &record] {
        for open in [0o640, 0o604, 0o620] {
            chmod(path, open);
            let e = s.get(A).await.unwrap_err();
            assert!(e.contains("other users can open"), "{e}");
            assert!(e.contains("chmod 600"), "{e}");
            assert!(s.set(B, "another").await.is_err());
        }
        chmod(path, 0o600);
    }
    assert_eq!(s.get(A).await.unwrap(), "made-up");

    // A damaged record is not an empty one.
    let raw = std::fs::read(&record).unwrap();
    std::fs::write(&record, &raw[..raw.len() / 2]).unwrap();
    assert!(s.get(A).await.unwrap_err().contains("damaged"));
    assert!(s.set(A, "another").await.is_err());
    std::fs::write(&record, &raw).unwrap();

    // With the key lost for good, removing what it sealed makes room for a
    // new one.
    std::fs::remove_file(&key).unwrap();
    s.delete(A).await.unwrap();
    s.set(A, "made-up-again").await.unwrap();
    assert_eq!(s.get(A).await.unwrap(), "made-up-again");
}

/// A worker gets the variable, and with the keyring locked it does not
/// start at all, for a reason that says so.
#[tokio::test]
async fn a_worker_gets_the_variable_or_does_not_start() {
    let env = common::Env::new();
    let script = std::fs::read_to_string(&env.agent).unwrap();
    std::fs::write(
        &env.agent,
        script.replace(
            "echo \"args: $*\"",
            "echo \"HF_TOKEN=$HF_TOKEN\" >> \"$dir/received\"\necho \"args: $*\"",
        ),
    )
    .unwrap();
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let secrets = Arc::new(open(home.path(), &bus.address));
    secrets.set(A, "made-up-value").await.unwrap();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_secrets(secrets.clone());

    let request = |task: &str| {
        let mut r = env.request(task);
        let (k, v) = quark_supervisor::secrets::reference("HF_TOKEN", A);
        r.assignment.env.insert(k, v);
        r
    };
    let w = sup.spawn(request("t1")).await.unwrap();
    let generation = w.current.unwrap().id;
    common::eventually("the agent's environment", async || {
        common::received(&env, "t1", &generation)
            .iter()
            .any(|l| l == "HF_TOKEN=made-up-value")
    })
    .await;
    // The event log has the reference only.
    let log: Vec<_> = holding(env.dir.path(), "made-up-value")
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("events.db"))
        .collect();
    assert!(log.is_empty(), "{log:?}");

    keyring.change(|k| k.locked = true);
    let e = sup.spawn(request("t2")).await.unwrap_err().to_string();
    assert!(e.contains("HF_TOKEN") && e.contains("locked"), "{e}");
}

/// GNOME Keyring itself, in a home of its own. Run where it is installed:
/// `cargo test -p quarkd --test group_process -- secrets:: --ignored`.
#[tokio::test]
#[ignore = "needs gnome-keyring-daemon"]
async fn gnome_keyring_keeps_locks_and_forgets() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let gnome = fake::Gnome::start(&bus, home.path());
    let s = LocalSecrets::new(home.path(), Keyring::at(&bus.address));
    common::eventually("the keyring", async || {
        s.storage().await.keyring == Some(KeyringState::Unlocked)
    })
    .await;
    s.set(A, "made-up-1").await.unwrap();
    s.set(A, "made-up-2").await.unwrap();
    assert_eq!(s.get(A).await.unwrap(), "made-up-2");
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::Keyring);

    gnome.lock(&bus).await;
    assert_eq!(s.storage().await.keyring, Some(KeyringState::Locked));
    assert!(s.get(A).await.unwrap_err().contains("locked"));
    s.set(A, "made-up-3").await.unwrap();
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::File);
    s.set(B, "made-up-4").await.unwrap();
    assert!(s.kept(A).unwrap().old_copy);
    drop(gnome);

    // It comes back unlocked at the next sign-in.
    let _gnome = fake::Gnome::start(&bus, home.path());
    common::eventually("the old copy to go", async || {
        s.storage().await.old_copies == 0
    })
    .await;
    assert_eq!(s.get(A).await.unwrap(), "made-up-3");
    s.set(A, "made-up-5").await.unwrap();
    assert_eq!(s.kept(A).unwrap().place, SecretPlace::Keyring);
    s.delete(A).await.unwrap();
    assert_eq!(s.storage().await.old_copies, 0);
}

/// A lookup racing a save must finish: `lookup` takes the read lock
/// once and reads under it, so a writer queued behind it cannot jump
/// the queue ahead of a second acquisition and deadlock the pair.
#[tokio::test]
async fn a_lookup_races_a_save_without_deadlocking() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::start();
    let _keyring = FakeKeyring::start(&bus).await;
    let s = Arc::new(open(home.path(), &bus.address));
    s.set(A, "made-up-1").await.unwrap();
    let (s1, s2) = (s.clone(), s.clone());
    let (look, save) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(10), async move { s1.lookup(A).await }),
        tokio::time::timeout(Duration::from_secs(10), async move {
            s2.set(A, "made-up-2").await
        }),
    );
    assert!(look.is_ok(), "lookup must finish");
    assert!(save.is_ok(), "save must finish");
    assert!(matches!(
        look.unwrap(),
        quark_supervisor::Lookup::Found(_) | quark_supervisor::Lookup::Failed(_)
    ));
    assert_eq!(s.get(A).await.unwrap(), "made-up-2");
}

/// `quarkd` itself, hosted behind a gateway, in a home of its own.
struct Quarkd {
    child: Child,
    url: String,
    log: PathBuf,
}

impl Drop for Quarkd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Quarkd {
    async fn start(dir: &Path, bus: &str, args: &[&str]) -> Self {
        let port = || {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let (local, hosted) = (port(), port());
        // A project needs an agent that is installed and signed in.
        let bin_dir = dir.join(".local/bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(dir.join(".claude/.credentials.json"), "{}").unwrap();
        let claude = bin_dir.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.200 (Claude Code)'\n").unwrap();
        chmod(&claude, 0o755);
        let log = dir.join("quarkd.log");
        let out = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        // QUARKD_TEST_BIN: another build, to see this fail without the fix.
        let bin = std::env::var("QUARKD_TEST_BIN")
            .unwrap_or_else(|_| env!("CARGO_BIN_EXE_quarkd").into());
        let mut cmd = Command::new(bin);
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("QUARK")) {
            cmd.env_remove(k);
        }
        let child = cmd
            .env("HOME", dir)
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .env("XDG_RUNTIME_DIR", dir)
            .arg("--home")
            .arg(dir.join("quark"))
            .args(["--engine", "stub", "--listen", &local.to_string()])
            .args(["--hosted-listen", &hosted.to_string()])
            .args(args)
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let me = Self {
            child,
            url: format!("http://{hosted}"),
            log,
        };
        for _ in 0..200 {
            if reqwest::get(format!("{}/v1/health", me.url)).await.is_ok() {
                return me;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{}", std::fs::read_to_string(&me.log).unwrap());
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut r = reqwest::Client::new()
            .request(method.parse().unwrap(), format!("{}{path}", self.url))
            .header("origin", &self.url);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let res = r.send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

const GATEWAY: &str = "--hosted-trust-gateway";

/// The bug: a hosted quarkd on Linux answered 501 to every one of these.
#[tokio::test]
async fn a_hosted_linux_quark_keeps_project_secrets_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("quark");
    let bus = no_bus(dir.path());
    let q = Quarkd::start(dir.path(), &bus, &[GATEWAY]).await;
    let (_, health) = q.call("GET", "/v1/health", None).await;
    assert_eq!(health["capabilities"]["secrets"], "local", "{health}");
    let (_, p) = q
        .call(
            "POST",
            "/v1/projects",
            Some(json!({"name": "demo", "goal": "g"})),
        )
        .await;
    let pid = p["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{p}"))
        .to_string();
    let path = format!("/v1/projects/{pid}/secrets");
    let hf = |value: &str| {
        Some(json!({"name": "HF", "env": "HF_TOKEN", "mode": "value", "value": value}))
    };
    let (status, added) = q.call("POST", &path, hf("made-up-value-one")).await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["kept_in"], "file");
    let one = format!("{path}/{}", added["id"].as_str().unwrap());
    let (status, v) = q.call("PUT", &one, hf("made-up-value-two")).await;
    assert_eq!(status, 200, "{v}");
    let token = format!("/v1/projects/{pid}/github-token");
    let (status, v) = q
        .call("PUT", &token, Some(json!({"token": "made-up-value-three"})))
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["github_token"]["kept_in"], "file", "{v}");
    drop(q);

    let q = Quarkd::start(dir.path(), &bus, &[GATEWAY]).await;
    let (_, list) = q.call("GET", &path, None).await;
    assert_eq!(list["secrets"][0]["hint"], "-two");
    assert_eq!(list["secrets"][0]["kept_in"], "file");
    assert_eq!(list["storage"]["place"], "file");
    assert_eq!(list["storage"]["keyring"], "absent");
    // What the supervisor reads when it starts a worker.
    let store = open(&home, &bus);
    let service = quarkd::project_secrets::service(&pid, added["id"].as_str().unwrap());
    assert_eq!(store.get(&service).await.unwrap(), "made-up-value-two");

    let (status, _) = q.call("DELETE", &one, None).await;
    assert_eq!(status, 204);
    assert!(store.get(&service).await.is_err());

    // Deleting the Project takes its other secrets along.
    let (_, other) = q.call("POST", &path, hf("made-up-value-four")).await;
    let other = quarkd::project_secrets::service(&pid, other["id"].as_str().unwrap());
    assert!(store.kept(&other).is_some());
    let (status, v) = q
        .call(
            "DELETE",
            &format!("/v1/projects/{pid}"),
            Some(json!({"confirm_name": "demo"})),
        )
        .await;
    assert_eq!(status, 204, "{v}");
    assert!(store.kept(&other).is_none());
    drop(q);

    // Neither the database, the event log, the logs nor the record has one.
    assert_eq!(holding(dir.path(), "made-up-value"), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn storage_that_is_off_says_why() {
    let bus = |d: &Path| no_bus(d);
    for (args, why, words) in [
        (
            &[GATEWAY, "--disable-keychain=true"][..],
            "disabled",
            "--disable-keychain",
        ),
        // No caller check: only the explicit unsafe override starts it,
        // and secrets still stay off.
        (
            &["--hosted-allow-anyone-unsafe"][..],
            "hosted_unchecked",
            "checks no caller",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let q = Quarkd::start(dir.path(), &bus(dir.path()), args).await;
        let (_, health) = q.call("GET", "/v1/health", None).await;
        assert_eq!(health["capabilities"]["keychain"], false);
        assert_eq!(health["capabilities"]["secrets"], "none");
        assert_eq!(health["capabilities"]["secrets_off"], why);
        let (_, p) = q
            .call(
                "POST",
                "/v1/projects",
                Some(json!({"name": "demo", "goal": "g"})),
            )
            .await;
        let path = format!("/v1/projects/{}/secrets", p["id"].as_str().unwrap());
        let (_, list) = q.call("GET", &path, None).await;
        assert_eq!(list["storage"]["off"], why, "{list}");
        let body = json!({"name": "HF", "env": "HF_TOKEN", "mode": "value", "value": "v"});
        let (status, e) = q.call("POST", &path, Some(body)).await;
        assert_eq!(status, 501);
        assert!(
            e["error"]["message"].as_str().unwrap().contains(words),
            "{e}"
        );
        assert!(!dir.path().join("quark/secrets").exists());
    }
}
