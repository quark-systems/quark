//! The connection list on disk, shared by the desktop app and QuarkBar.
//!
//! `<dir>/connections.json` holds names, kinds, addresses and last-known
//! state, never a secret. Writers take an exclusive `flock` on
//! `<dir>/connections.lock`, re-read, change, write a temporary file and
//! rename it over the old one (so readers never see half a file), then post
//! the Darwin notification [`NOTIFY_NAME`]. Readers need no lock. Fields this
//! version does not know are kept, so an older and a newer client can share
//! the file.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const FILE: &str = "connections.json";
pub const LOCK_FILE: &str = "connections.lock";
/// Posted (`notify_post`) after every write; QuarkKit listens for it too.
pub const NOTIFY_NAME: &str = "systems.quark.connections";
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    Local,
    Hosted,
    Cloud,
}

/// One named way to reach a quarkd.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    /// `local`, `daemon:<url>`, `hosted:<origin>` or `cloud:<control>|<cluster>`.
    pub id: String,
    pub kind: ConnectionKind,
    pub name: String,
    /// The daemon's address (Local, Hosted) or the Cluster's last known one (Cloud).
    pub address: String,
    /// Quark Cloud's URL, for Cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    /// The Cluster's id in Quark Cloud, for Cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    /// RFC 3339; the most recent first in [`Store::list`].
    #[serde(default)]
    pub last_used: String,
    /// What a client last saw of it, for the other clients to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ConnectionState>,
    /// Fields from a newer client, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConnectionState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asleep: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Connection {
    /// The secret's account in the Keychain: one per Quark Cloud (its sign-in
    /// covers every Cluster), otherwise one per connection.
    pub fn secret_account(&self) -> String {
        match (&self.kind, &self.control) {
            (ConnectionKind::Cloud, Some(control)) => cloud_account(control),
            _ => self.id.clone(),
        }
    }
}

/// The Keychain account of a Quark Cloud sign-in.
pub fn cloud_account(control: &str) -> String {
    format!("cloud:{control}")
}

#[derive(Default, Serialize, Deserialize)]
struct FileBody {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    connections: Vec<Connection>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// The store in one folder.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

/// Held while a writer (or a token refresh) owns the store; dropping it unlocks.
pub struct StoreLock {
    #[cfg_attr(not(unix), allow(dead_code))]
    file: fs::File,
}

#[cfg(unix)]
impl Drop for StoreLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: the fd is open for as long as `self.file` lives.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `QUARK_CONNECTIONS_DIR`, else `~/Library/Application Support/Quark` on
    /// a Mac, `%APPDATA%\Quark` on Windows, `$XDG_CONFIG_HOME/quark` (or
    /// `~/.config/quark`) elsewhere.
    pub fn default_dir() -> PathBuf {
        if let Some(d) = std::env::var_os("QUARK_CONNECTIONS_DIR").filter(|d| !d.is_empty()) {
            return PathBuf::from(d);
        }
        let home = || {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
        };
        if cfg!(target_os = "macos") {
            home().join("Library/Application Support/Quark")
        } else if cfg!(windows) {
            std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(home)
                .join("Quark")
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home().join(".config"))
                .join("quark")
        }
    }

    pub fn open_default() -> Self {
        Self::new(Self::default_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// Every connection, most recently used first. A missing file is an empty list.
    pub fn list(&self) -> io::Result<Vec<Connection>> {
        let mut list = self.read()?.connections;
        list.sort_by(|a, b| b.last_used.cmp(&a.last_used));
        Ok(list)
    }

    pub fn get(&self, id: &str) -> io::Result<Option<Connection>> {
        Ok(self.read()?.connections.into_iter().find(|c| c.id == id))
    }

    /// Adds `c` or replaces the connection with its id, keeping fields `c`
    /// does not set (another client's state, newer fields).
    pub fn upsert(&self, c: Connection) -> io::Result<()> {
        self.change(|list| match list.iter_mut().find(|x| x.id == c.id) {
            Some(old) => {
                let mut extra = std::mem::take(&mut old.extra);
                extra.extend(c.extra.clone());
                let state = c.state.clone().or_else(|| old.state.take());
                *old = Connection {
                    extra,
                    state,
                    ..c.clone()
                };
            }
            None => list.push(c.clone()),
        })
    }

    /// Records what a client saw of a connection (signed in, asleep, an error).
    pub fn set_state(&self, id: &str, state: ConnectionState) -> io::Result<bool> {
        let mut found = false;
        self.change(|list| {
            if let Some(c) = list.iter_mut().find(|x| x.id == id) {
                found = true;
                let mut merged = c.state.take().unwrap_or_default();
                if state.signed_in.is_some() {
                    merged.signed_in = state.signed_in;
                }
                if state.asleep.is_some() {
                    merged.asleep = state.asleep;
                }
                merged.last_error = state.last_error.clone();
                merged.updated_at = state.updated_at.clone().or(merged.updated_at);
                merged.extra.extend(state.extra.clone());
                c.state = Some(merged);
            }
        })?;
        Ok(found)
    }

    pub fn remove(&self, id: &str) -> io::Result<bool> {
        let mut found = false;
        self.change(|list| {
            let before = list.len();
            list.retain(|c| c.id != id);
            found = list.len() != before;
        })?;
        Ok(found)
    }

    /// Takes the store's exclusive lock, waiting for another process to let go.
    pub fn lock(&self) -> io::Result<StoreLock> {
        fs::create_dir_all(&self.dir)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK_FILE))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            loop {
                // SAFETY: a plain flock on an fd we own.
                let r = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
                if r == 0 {
                    break;
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
        Ok(StoreLock { file })
    }

    fn read(&self) -> io::Result<FileBody> {
        match fs::read(self.path()) {
            Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(FileBody::default()),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(FileBody::default()),
            Err(e) => Err(e),
        }
    }

    fn change(&self, f: impl FnOnce(&mut Vec<Connection>)) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut body = self.read()?;
        f(&mut body.connections);
        body.version = VERSION;
        self.write(&body)?;
        drop(_lock);
        notify_changed();
        Ok(())
    }

    fn write(&self, body: &FileBody) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
        {
            let mut opts = fs::OpenOptions::new();
            opts.create(true).truncate(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            serde_json::to_writer_pretty(&mut f, body)?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, self.path())
    }
}

/// Tells the other apps on this Mac the list changed. Elsewhere, file
/// watchers are the only signal.
pub fn notify_changed() {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn notify_post(name: *const std::os::raw::c_char) -> u32;
        }
        let name = std::ffi::CString::new(NOTIFY_NAME).expect("no NUL");
        // SAFETY: libSystem's notify_post with a valid C string.
        unsafe { notify_post(name.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: &str, kind: ConnectionKind, used: &str) -> Connection {
        Connection {
            id: id.into(),
            kind,
            name: id.into(),
            address: "http://127.0.0.1:7380".into(),
            control: None,
            cluster: None,
            last_used: used.into(),
            state: None,
            extra: Map::new(),
        }
    }

    #[test]
    fn a_missing_file_is_an_empty_list_and_writes_are_private() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path().join("Quark"));
        assert!(s.list().unwrap().is_empty());
        s.upsert(conn("local", ConnectionKind::Local, "2026-12-11T00:00:00Z"))
            .unwrap();
        assert_eq!(s.list().unwrap().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(s.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn newest_first_and_upsert_replaces_by_id() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        s.upsert(conn("local", ConnectionKind::Local, "2026-12-10T00:00:00Z"))
            .unwrap();
        s.upsert(conn(
            "hosted:https://w.example",
            ConnectionKind::Hosted,
            "2026-12-11T00:00:00Z",
        ))
        .unwrap();
        let ids: Vec<_> = s.list().unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["hosted:https://w.example", "local"]);
        s.upsert(conn("local", ConnectionKind::Local, "2026-12-12T00:00:00Z"))
            .unwrap();
        let list = s.list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "local");
        assert!(s.remove("local").unwrap());
        assert!(!s.remove("local").unwrap());
    }

    #[test]
    fn fields_from_a_newer_client_and_state_survive_an_upsert() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        fs::write(
            s.path(),
            r#"{"version":2,"future":true,"connections":[{"id":"local","kind":"local","name":"This Mac",
            "address":"http://127.0.0.1:7380","last_used":"x","window":"main","state":{"asleep":true,"since":"y"}}]}"#,
        )
        .unwrap();
        s.upsert(conn("local", ConnectionKind::Local, "z")).unwrap();
        let raw: Value = serde_json::from_slice(&fs::read(s.path()).unwrap()).unwrap();
        assert_eq!(raw["future"], true);
        let c = &raw["connections"][0];
        assert_eq!(c["window"], "main");
        assert_eq!(c["last_used"], "z");
        assert_eq!(c["state"]["asleep"], true);
        assert_eq!(c["state"]["since"], "y");
    }

    #[test]
    fn set_state_merges_what_was_seen() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        s.upsert(conn("local", ConnectionKind::Local, "x")).unwrap();
        s.set_state(
            "local",
            ConnectionState {
                signed_in: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        s.set_state(
            "local",
            ConnectionState {
                asleep: Some(true),
                last_error: Some("asleep".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let st = s.get("local").unwrap().unwrap().state.unwrap();
        assert_eq!((st.signed_in, st.asleep), (Some(true), Some(true)));
        assert_eq!(st.last_error.as_deref(), Some("asleep"));
        assert!(!s.set_state("nope", ConnectionState::default()).unwrap());
    }

    #[test]
    fn a_cloud_sign_in_is_one_secret_for_all_its_clusters() {
        let mut a = conn("cloud:https://cp|dp1", ConnectionKind::Cloud, "x");
        a.control = Some("https://cp".into());
        let mut b = a.clone();
        b.id = "cloud:https://cp|dp2".into();
        assert_eq!(a.secret_account(), "cloud:https://cp");
        assert_eq!(a.secret_account(), b.secret_account());
        assert_eq!(
            conn("hosted:https://w", ConnectionKind::Hosted, "x").secret_account(),
            "hosted:https://w"
        );
    }

    #[test]
    fn concurrent_writers_lose_nothing() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    Store::new(dir)
                        .upsert(conn(&format!("daemon:{i}"), ConnectionKind::Local, "x"))
                        .unwrap()
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(Store::new(dir).list().unwrap().len(), 8);
    }

    #[test]
    fn the_shared_test_vector_parses() {
        let s: FileBody =
            serde_json::from_str(include_str!("../tests/vectors/connections.json")).unwrap();
        assert_eq!(s.version, 1);
        let kinds: Vec<_> = s.connections.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [
                ConnectionKind::Local,
                ConnectionKind::Hosted,
                ConnectionKind::Cloud
            ]
        );
        assert_eq!(
            s.connections[2].secret_account(),
            "cloud:https://cloud.quark.example"
        );
    }
}
