//! Secrets on a Linux machine: in the system keyring when it is usable, else
//! sealed in a file in the Quark home (`docs/engine/credentials.md`).
//!
//! A saved secret goes to the keyring when that is running and unlocked at
//! that moment ([`Keyring::check`]), else to the file. `<home>/secrets/`
//! holds:
//!
//! - `secrets.json`: which store has each secret, and the sealed values
//!   (ChaCha20-Poly1305, the service name as associated data). One file, so
//!   where a secret is and its value change in one atomic write.
//! - `key`: the 32-byte key that opens them, made with the first one.
//!
//! Reading goes only to the store the record names. A keyring that is locked
//! or gone is an error that says so, never a missing secret, and nothing is
//! copied from the keyring to the file. A replaced secret goes where a new
//! one would; when that leaves a value in a keyring that can't be reached,
//! the record keeps its name in `old_copies` until it is deleted there.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use quark_systems::{KeyringState, SecretPlace, SecretStorage};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::keyring::{Item, Keyring, Trouble};
use super::{Kept, Sealer, SecretStore};

const DIR: &str = "secrets";
const RECORD: &str = "secrets.json";
const KEY: &str = "key";
const FORMAT: u32 = 1;

/// The secrets of the Quark home at `home`.
#[derive(Debug)]
pub struct LocalSecrets {
    dir: PathBuf,
    keyring: Keyring,
    /// Held to write by a change, so a read never sees one half done.
    turn: tokio::sync::RwLock<()>,
}

/// Where one secret is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Place {
    /// In the keyring, as this version of the item.
    Keyring(String),
    /// Here, sealed.
    Sealed(String),
}

/// `secrets.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    format: u32,
    /// What this home's items in the keyring are marked with.
    home: String,
    /// Which key sealed the values here ([`key_id`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default)]
    secrets: BTreeMap<String, Place>,
    /// Services the keyring may hold a replaced or removed value of.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    old_copies: BTreeSet<String>,
}

impl Record {
    fn new() -> Self {
        Self {
            format: FORMAT,
            home: uuid::Uuid::new_v4().to_string(),
            key: None,
            secrets: BTreeMap::new(),
            old_copies: BTreeSet::new(),
        }
    }

    fn sealed(&self) -> usize {
        self.count(|p| matches!(p, Place::Sealed(_)))
    }

    fn in_keyring(&self) -> usize {
        self.count(|p| matches!(p, Place::Keyring(_)))
    }

    fn count(&self, which: impl Fn(&Place) -> bool) -> usize {
        self.secrets.values().filter(|p| which(p)).count()
    }

    fn item<'a>(&'a self, service: &'a str) -> Item<'a> {
        Item {
            home: &self.home,
            service,
        }
    }
}

/// Names a key without giving it away, to tell the right one from another.
fn key_id(key: &[u8]) -> String {
    let digest = Sha256::new()
        .chain_update(b"quark secrets key id\0")
        .chain_update(key)
        .finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// What to do about a keyring that has a secret but won't give it.
fn keyring_help(t: &Trouble) -> String {
    let fix = match t {
        Trouble::Locked => "Unlock it by signing in to this machine's desktop",
        Trouble::Absent(_) => {
            "Start it by signing in to this machine's desktop, and run quarkd as the same user"
        }
        Trouble::Failing(_) => "Check the keyring on this machine",
    };
    format!(
        "{t}. {fix}, or save the secret's value again: Quark then keeps it in its own sealed file"
    )
}

impl LocalSecrets {
    pub fn new(home: &Path, keyring: Keyring) -> Self {
        Self {
            dir: home.join(DIR),
            keyring,
            turn: tokio::sync::RwLock::new(()),
        }
    }

    fn record_path(&self) -> PathBuf {
        self.dir.join(RECORD)
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join(KEY)
    }

    fn load(&self) -> Result<Record, String> {
        let path = self.record_path();
        let Some(raw) = read_private(&path)? else {
            return Ok(Record::new());
        };
        let record: Record = serde_json::from_slice(&raw)
            // Not serde's own words, which can quote the file.
            .map_err(|e| format!("{} is damaged (line {})", path.display(), e.line()))?;
        if record.format != FORMAT {
            return Err(format!(
                "{} is from a newer Quark (format {})",
                path.display(),
                record.format
            ));
        }
        Ok(record)
    }

    fn save(&self, record: &Record) -> Result<(), String> {
        let raw = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
        self.write_private(&self.record_path(), &raw, true)
    }

    /// Writes `path` whole or not at all, readable by this user alone from
    /// the moment it exists. Without `replace`, an existing file stays.
    fn write_private(&self, path: &Path, raw: &[u8], replace: bool) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("writing {}: {e}", path.display());
        private_dir(&self.dir)?;
        // Made with mode 0600.
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(failed)?;
        tmp.write_all(raw)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(failed)?;
        if replace {
            tmp.persist(path).map_err(|e| failed(e.error))?;
        } else {
            tmp.persist_noclobber(path).map_err(|e| failed(e.error))?;
        }
        std::fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(failed)
    }

    /// The key that opens what `record` has sealed.
    fn key(&self, record: &Record) -> Result<Vec<u8>, String> {
        let path = self.key_path();
        let key = read_private(&path)?.ok_or_else(|| {
            format!(
                "the key to Quark's sealed secrets is missing ({}). Put it back from a backup, or \
                 remove the secrets kept in the file and add them again",
                path.display()
            )
        })?;
        if key.len() != 32 {
            return Err(format!(
                "{} isn't a secrets key (it must be 32 bytes)",
                path.display()
            ));
        }
        match &record.key {
            Some(id) if *id != key_id(&key) => Err(format!(
                "{} isn't the key Quark's secrets were sealed with. Put that one back from a backup",
                path.display()
            )),
            _ => Ok(key),
        }
    }

    /// The key to seal with: the one there, or a new one while nothing is
    /// sealed yet.
    fn key_to_seal(&self, record: &mut Record) -> Result<Vec<u8>, String> {
        if record.sealed() == 0 {
            record.key = None;
            if read_private(&self.key_path())?.is_none() {
                let mut key = [0u8; 32];
                ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key)
                    .map_err(|_| "no randomness".to_string())?;
                self.write_private(&self.key_path(), &key, false)?;
            }
        }
        let key = self.key(record)?;
        record.key = Some(key_id(&key));
        Ok(key)
    }

    /// Deletes what the keyring still holds of `service` besides the value
    /// in use. The record keeps the name until that worked.
    async fn clear_old(&self, record: &mut Record, service: &str) -> Result<(), String> {
        if !record.old_copies.contains(service) {
            return Ok(());
        }
        let keep = match record.secrets.get(service) {
            Some(Place::Keyring(v)) => Some(v.as_str()),
            _ => None,
        };
        match self.keyring.clear(record.item(service), keep).await {
            Ok(()) => {
                record.old_copies.remove(service);
                self.save(record)
            }
            Err(e) => {
                tracing::warn!(
                    %service,
                    "an old value of this secret may still be in the system keyring: {e}; \
                     Quark deletes it once it can"
                );
                Ok(())
            }
        }
    }

    /// Deletes the old values left in the keyring, if it can be used now.
    pub async fn clear_old_copies(&self) {
        let _turn = self.turn.write().await;
        let Ok(mut record) = self.load() else { return };
        if record.old_copies.is_empty() || self.keyring.check().await.is_err() {
            return;
        }
        for service in record.old_copies.clone() {
            if let Err(e) = self.clear_old(&mut record, &service).await {
                tracing::warn!(error = %e, "could not record that an old secret is gone");
                return;
            }
        }
    }
}

impl LocalSecrets {
    /// [`quark_supervisor::Secrets::get`] with `turn` already held, so
    /// `lookup` can check the record and read the value under one
    /// read lock. Taking it again would queue a waiting writer ahead
    /// of the second acquisition and deadlock until the timeout.
    async fn get_locked(&self, service: &str) -> Result<String, String> {
        let record = self.load()?;
        match record.secrets.get(service) {
            None => Err(format!("no secret is saved for {service}")),
            Some(Place::Sealed(sealed)) => Sealer::new(&self.key(&record)?)?.open(service, sealed),
            Some(Place::Keyring(version)) => {
                match self.keyring.get(record.item(service), version).await {
                    Ok(Some(secret)) => Ok(secret),
                    Ok(None) => Err(
                        "the system keyring no longer has this secret. Save its value again".into(),
                    ),
                    Err(e) => Err(format!(
                        "it is in the system keyring, but {}",
                        keyring_help(&e)
                    )),
                }
            }
        }
    }
}

#[async_trait]
impl quark_supervisor::Secrets for LocalSecrets {
    async fn get(&self, service: &str) -> Result<String, String> {
        let _turn = self.turn.read().await;
        self.get_locked(service).await
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        // Absent means only that this home's record names no such
        // service. A record naming the keyring that cannot answer is a
        // failure, not absence: the entry may still be there.
        let _turn = self.turn.read().await;
        let record = match self.load() {
            Ok(r) => r,
            Err(e) => return quark_supervisor::Lookup::Failed(e),
        };
        if !record.secrets.contains_key(service) {
            return quark_supervisor::Lookup::Absent;
        }
        match self.get_locked(service).await {
            Ok(v) => quark_supervisor::Lookup::Found(v),
            Err(e) => quark_supervisor::Lookup::Failed(e),
        }
    }
}

#[async_trait]
impl SecretStore for LocalSecrets {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("must be non-empty".into());
        }
        let _turn = self.turn.write().await;
        let mut record = self.load()?;
        if self.keyring.check().await.is_ok() {
            // Recorded before the keyring has it: a crash in between leaves
            // a copy Quark knows to delete.
            record.old_copies.insert(service.into());
            self.save(&record)?;
            let version = uuid::Uuid::new_v4().to_string();
            match self
                .keyring
                .put(record.item(service), &version, secret)
                .await
            {
                Ok(()) => {
                    record
                        .secrets
                        .insert(service.into(), Place::Keyring(version));
                    self.save(&record)?;
                    return self.clear_old(&mut record, service).await;
                }
                Err(e) => {
                    tracing::warn!(%service, "{e}; keeping the secret in Quark's sealed file")
                }
            }
        }
        let key = self.key_to_seal(&mut record)?;
        let sealed = Sealer::new(&key)?.seal(service, secret)?;
        let before = record.secrets.insert(service.into(), Place::Sealed(sealed));
        if matches!(before, Some(Place::Keyring(_))) {
            record.old_copies.insert(service.into());
        }
        self.save(&record)?;
        self.clear_old(&mut record, service).await
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        let _turn = self.turn.write().await;
        let mut record = self.load()?;
        match record.secrets.remove(service) {
            None if !record.old_copies.contains(service) => return Ok(()),
            Some(Place::Keyring(_)) => {
                record.old_copies.insert(service.into());
            }
            _ => {}
        }
        self.save(&record)?;
        self.clear_old(&mut record, service).await
    }

    fn kept(&self, service: &str) -> Option<Kept> {
        let record = self.load().ok()?;
        Some(Kept {
            place: match record.secrets.get(service)? {
                Place::Keyring(_) => SecretPlace::Keyring,
                Place::Sealed(_) => SecretPlace::File,
            },
            old_copy: record.old_copies.contains(service),
        })
    }

    async fn storage(&self) -> SecretStorage {
        self.clear_old_copies().await;
        let _turn = self.turn.read().await;
        let checked = self.keyring.check().await;
        let mut out = SecretStorage {
            place: Some(match checked {
                Ok(()) => SecretPlace::Keyring,
                Err(_) => SecretPlace::File,
            }),
            keyring: Some(match checked {
                Ok(()) => KeyringState::Unlocked,
                Err(Trouble::Locked) => KeyringState::Locked,
                Err(Trouble::Absent(_)) => KeyringState::Absent,
                Err(Trouble::Failing(_)) => KeyringState::Failing,
            }),
            file: Some(self.record_path().display().to_string()),
            ..Default::default()
        };
        match self.load() {
            Err(e) => out.problem = Some(e),
            Ok(record) => {
                out.in_keyring = record.in_keyring();
                out.old_copies = record.old_copies.len();
                out.problem = match &checked {
                    Err(t) if out.in_keyring > 0 => Some(keyring_help(t)),
                    _ if record.sealed() > 0 => self.key(&record).err(),
                    _ => None,
                };
            }
        }
        out
    }
}

/// Makes `dir` for this user alone; one others can change is refused.
fn private_dir(dir: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut make = std::fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(dir).map_err(failed)?;
    private(dir, &std::fs::metadata(dir).map_err(failed)?, 0o700)
}

/// What `path` holds; `None` when there is no such file. One that other
/// users can read or change is refused.
fn read_private(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let failed = |e: std::io::Error| format!("reading {}: {e}", path.display());
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    // The open file's, not the path's: it can't be swapped in between.
    private(path, &file.metadata().map_err(failed)?, 0o600)?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(failed)?;
    Ok(Some(raw))
}

#[cfg(unix)]
fn private(path: &Path, meta: &std::fs::Metadata, want: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(format!(
            "{} belongs to another user, so Quark won't use it",
            path.display()
        ));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "other users can open {} (mode {mode:03o}), so Quark won't use it. Run: chmod {want:o} {}",
            path.display(),
            path.display()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn private(_: &Path, _: &std::fs::Metadata, _: u32) -> Result<(), String> {
    Ok(())
}
