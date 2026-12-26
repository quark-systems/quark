//! A private D-Bus with a fake Secret Service on it, or a real GNOME Keyring
//! in a throwaway home.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{fdo, interface, ObjectServer};

const ROOT: &str = "/org/freedesktop/secrets";
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
const PROMPT: &str = "/org/freedesktop/secrets/prompt/p1";

/// A session bus only the test knows; it goes when dropped.
pub struct Bus {
    daemon: Child,
    pub address: String,
    _dir: tempfile::TempDir,
}

impl Bus {
    pub fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // No service files: nothing on this bus can be started by a call.
        let config = dir.path().join("bus.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path={}</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/>
<allow user="*"/></policy></busconfig>"#,
                dir.path().join("bus").display()
            ),
        )
        .unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("these tests need dbus-daemon (the `dbus` package)");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().into(),
            _dir: dir,
        }
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[derive(Default)]
pub struct State {
    pub locked: bool,
    /// Locked items aren't listed, as some services do.
    pub hides_locked: bool,
    pub no_default: bool,
    pub silent: bool,
    /// Locks as it is asked to keep something, and wants to prompt.
    pub locks_on_create: bool,
    pub items: BTreeMap<u32, (HashMap<String, String>, String)>,
    made: u32,
    prompts: usize,
}

type Shared = Arc<Mutex<State>>;

pub struct FakeKeyring {
    state: Shared,
    _bus: zbus::Connection,
}

impl FakeKeyring {
    pub async fn start(bus: &Bus) -> Self {
        let state = Shared::default();
        let conn = zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .serve_at(ROOT, Service(state.clone()))
            .unwrap()
            .serve_at(LOGIN, Collection(state.clone()))
            .unwrap()
            .serve_at(PROMPT, Prompt(state.clone()))
            .unwrap()
            .name("org.freedesktop.secrets")
            .unwrap()
            .build()
            .await
            .unwrap();
        Self { state, _bus: conn }
    }

    pub fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap())
    }

    pub fn values(&self) -> Vec<String> {
        let s = self.state.lock().unwrap();
        s.items.values().map(|(_, v)| v.clone()).collect()
    }

    pub fn prompts_shown(&self) -> usize {
        self.state.lock().unwrap().prompts
    }
}

fn path(p: &str) -> OwnedObjectPath {
    ObjectPath::try_from(p).unwrap().into()
}

fn item_path(id: u32) -> OwnedObjectPath {
    path(&format!("{LOGIN}/{id}"))
}

struct Service(Shared);

#[interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    async fn open_session(
        &self,
        algorithm: String,
        _input: OwnedValue,
    ) -> fdo::Result<(OwnedValue, OwnedObjectPath)> {
        assert_eq!(algorithm, "plain");
        let out = Value::from("").try_to_owned().unwrap();
        Ok((out, path("/org/freedesktop/secrets/session/s1")))
    }

    async fn read_alias(&self, name: String) -> OwnedObjectPath {
        assert_eq!(name, "default");
        if self.0.lock().unwrap().silent {
            std::future::pending::<()>().await;
        }
        match self.0.lock().unwrap().no_default {
            true => path("/"),
            false => path(LOGIN),
        }
    }

    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let s = self.0.lock().unwrap();
        let found = s
            .items
            .iter()
            .filter(|(_, (a, _))| attributes.iter().all(|(k, v)| a.get(k) == Some(v)))
            .map(|(id, _)| item_path(*id))
            .collect();
        match (s.locked, s.hides_locked) {
            (false, _) => (found, vec![]),
            (true, false) => (vec![], found),
            (true, true) => (vec![], vec![]),
        }
    }

    async fn unlock(&self, _objects: Vec<OwnedObjectPath>) -> fdo::Result<()> {
        panic!("Quark never asks to unlock a keyring");
    }
}

struct Collection(Shared);

#[interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    #[zbus(property)]
    async fn locked(&self) -> bool {
        self.0.lock().unwrap().locked
    }

    async fn create_item(
        &self,
        properties: HashMap<String, OwnedValue>,
        secret: Secret,
        _replace: bool,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        let attributes: HashMap<String, String> = properties
            ["org.freedesktop.Secret.Item.Attributes"]
            .try_clone()
            .unwrap()
            .try_into()
            .unwrap();
        let id = {
            let mut s = self.0.lock().unwrap();
            s.locked |= s.locks_on_create;
            if s.locked {
                return Ok((path("/"), path(PROMPT)));
            }
            s.made += 1;
            let id = s.made;
            s.items
                .insert(id, (attributes, String::from_utf8(secret.2).unwrap()));
            id
        };
        server
            .at(item_path(id), Item(self.0.clone(), id))
            .await
            .unwrap();
        Ok((item_path(id), path("/")))
    }
}

struct Item(Shared, u32);

#[interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    async fn get_secret(&self, session: OwnedObjectPath) -> fdo::Result<(Secret,)> {
        let s = self.0.lock().unwrap();
        if s.locked {
            return Err(fdo::Error::Failed("locked".into()));
        }
        let value = s.items[&self.1].1.clone().into_bytes();
        Ok(((session, vec![], value, "text/plain".into()),))
    }

    async fn delete(&self) -> OwnedObjectPath {
        let mut s = self.0.lock().unwrap();
        if s.locked {
            return path(PROMPT);
        }
        s.items.remove(&self.1);
        path("/")
    }
}

struct Prompt(Shared);

#[interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(&self, _window: String) {
        self.0.lock().unwrap().prompts += 1;
    }

    async fn dismiss(&self) {}
}

/// `gnome-keyring-daemon`, unlocked with a made-up password.
pub struct Gnome(Child);

impl Gnome {
    pub fn start(bus: &Bus, home: &Path) -> Self {
        let run = home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let mut child = Command::new("gnome-keyring-daemon")
            .args(["--foreground", "--unlock", "--components=secrets"])
            .arg(format!("--control-directory={}", run.display()))
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", &run)
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"made up").unwrap();
        Self(child)
    }

    pub async fn lock(&self, bus: &Bus) {
        zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
            .call_method(
                Some("org.freedesktop.secrets"),
                ROOT,
                Some("org.freedesktop.Secret.Service"),
                "Lock",
                &(vec![path(LOGIN)],),
            )
            .await
            .unwrap();
    }
}

impl Drop for Gnome {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
