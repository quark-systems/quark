//! One secret per account: a Quark Cloud refresh token (`cloud:<control>`)
//! or a hosted workspace's device token (the connection id).
//!
//! Release builds keep them in the login Keychain, generic-password items
//! with service [`SERVICE`] and no access group, which both the app and
//! QuarkBar can read when signed by the same team. A build run from source
//! gets a new signature on every rebuild, so macOS would ask again each
//! time; with `QUARK_DEV_SECRETS=file` a development build keeps them in
//! `dev-secrets.json` (0600) beside the connection list instead.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

pub const SERVICE: &str = "Quark connection";
/// The desktop app's item before connections, one per control plane URL.
pub const LEGACY_SERVICE: &str = "Quark remote";
pub const DEV_FILE: &str = "dev-secrets.json";

pub trait Secrets: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The login Keychain (Credential Manager on Windows; in memory elsewhere).
#[derive(Default)]
pub struct KeychainSecrets;

impl KeychainSecrets {
    fn entry(service: &str, account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(service, account).map_err(|e| e.to_string())
    }

    /// Moves the desktop app's old per-control-plane item to `account`.
    pub fn adopt_legacy(&self, control: &str, account: &str) -> Result<Option<String>, String> {
        let old = Self::entry(LEGACY_SERVICE, control)?;
        let Ok(secret) = old.get_password() else {
            return Ok(None);
        };
        self.set(account, &secret)?;
        let _ = old.delete_credential();
        Ok(Some(secret))
    }
}

impl Secrets for KeychainSecrets {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match Self::entry(SERVICE, account)?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        Self::entry(SERVICE, account)?
            .set_password(secret)
            .map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match Self::entry(SERVICE, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Development only: `<dir>/dev-secrets.json`, mode 0600. Callers hold the
/// store's lock around a read-modify-write that must not race.
pub struct FileSecrets {
    path: PathBuf,
}

impl FileSecrets {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            path: dir.into().join(DEV_FILE),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, String>, String> {
        match fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(&self, m: &BTreeMap<String, String>) -> Result<(), String> {
        let dir = self.path.parent().expect("has a folder");
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!(".{DEV_FILE}.{}.tmp", std::process::id()));
        let mut opts = fs::OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(&tmp).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(f, m).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

impl Secrets for FileSecrets {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.read()?.remove(account))
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let mut m = self.read()?;
        m.insert(account.to_string(), secret.to_string());
        self.write(&m)
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let mut m = self.read()?;
        if m.remove(account).is_some() {
            self.write(&m)?;
        }
        Ok(())
    }
}

/// The Keychain, or the dev file when `dev_build` and `QUARK_DEV_SECRETS=file`.
/// Pass `cfg!(debug_assertions)` so release builds ignore the variable.
pub fn default_secrets(store_dir: impl Into<PathBuf>, dev_build: bool) -> Box<dyn Secrets> {
    let wants_file = std::env::var("QUARK_DEV_SECRETS").is_ok_and(|v| v == "file");
    if dev_build && wants_file {
        Box::new(FileSecrets::new(store_dir))
    } else {
        Box::new(KeychainSecrets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_file_secrets_round_trip_privately() {
        let d = tempfile::tempdir().unwrap();
        let s = FileSecrets::new(d.path());
        assert_eq!(s.get("cloud:https://cp").unwrap(), None);
        s.set("cloud:https://cp", "rt_1").unwrap();
        s.set("hosted:https://w", "dt_1").unwrap();
        assert_eq!(s.get("cloud:https://cp").unwrap().as_deref(), Some("rt_1"));
        s.delete("cloud:https://cp").unwrap();
        assert_eq!(s.get("cloud:https://cp").unwrap(), None);
        assert_eq!(s.get("hosted:https://w").unwrap().as_deref(), Some("dt_1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.path().join(DEV_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn release_builds_ignore_the_dev_switch() {
        // Only the type is observable; a release build never picks the file.
        let d = tempfile::tempdir().unwrap();
        let s = default_secrets(d.path(), false);
        s.set("x", "y").ok();
        assert!(!d.path().join(DEV_FILE).exists());
    }
}
