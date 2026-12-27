//! One secret per account: a Quark Cloud refresh token (`cloud:<control>`)
//! or a hosted workspace's device token (the connection id).
//!
//! Builds signed by a team keep them in the login Keychain, generic-password
//! items with service [`SERVICE`] and no access group, which both the app and
//! QuarkBar can read when signed by the same team.
//!
//! On macOS a build without a team (one from source, ad-hoc signed) keeps them
//! in `dev-secrets.json` (0600) beside the connection list instead. macOS ties
//! a Keychain item to whichever such build wrote it last, and a Quark Cloud
//! refresh token is rewritten every few minutes, so the app and QuarkBar would
//! take turns locking each other out and macOS would ask for the login
//! password each time, "Always Allow" or not.
//!
//! On Linux they are always in that file: a machine reached over SSH often has
//! no keyring that is unlocked, and the CLI has nobody to ask.
//!
//! `QUARK_DEV_SECRETS` overrides that for development: `keychain` or `file`.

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

/// The login Keychain (Credential Manager on Windows; on Linux in memory
/// only, so [`default_secrets`] uses the file there).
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

/// `<dir>/dev-secrets.json`, mode 0600: for macOS builds no team signed, and
/// on Linux. Callers hold the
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

/// Whether to use the dev file: a build without a team's signature does unless
/// told `keychain`; a team-signed one only when it is a dev build told `file`.
fn use_file(wanted: Option<&str>, dev_build: bool, team_signed: bool) -> bool {
    match wanted {
        Some("keychain") => false,
        Some("file") => dev_build || !team_signed,
        _ => !team_signed,
    }
}

/// Whether a team signed this build. True when macOS cannot say, so a failed
/// check never moves a release build's secrets out of the Keychain.
#[cfg(target_os = "macos")]
fn team_signed() -> bool {
    use core_foundation::base::{CFRelease, CFTypeRef, OSStatus, TCFType};
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::CFStringRef;

    const SIGNING_INFORMATION: u32 = 1 << 1; // kSecCSSigningInformation

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecCodeInfoTeamIdentifier: CFStringRef;
        fn SecCodeCopySelf(flags: u32, code: *mut CFTypeRef) -> OSStatus;
        fn SecCodeCopySigningInformation(
            code: CFTypeRef,
            flags: u32,
            info: *mut CFDictionaryRef,
        ) -> OSStatus;
    }

    // SAFETY: both calls follow the Create rule, so each non-null result is
    // released exactly once: `code` here, `info` by the CFDictionary.
    unsafe {
        let mut code: CFTypeRef = std::ptr::null();
        if SecCodeCopySelf(0, &mut code) != 0 || code.is_null() {
            return true;
        }
        let mut info: CFDictionaryRef = std::ptr::null();
        let status = SecCodeCopySigningInformation(code, SIGNING_INFORMATION, &mut info);
        CFRelease(code);
        if status != 0 || info.is_null() {
            return true;
        }
        let info: CFDictionary = CFDictionary::wrap_under_create_rule(info);
        info.contains_key(&kSecCodeInfoTeamIdentifier.cast())
    }
}

/// Only macOS ties a stored secret to the signature of the build that wrote it.
#[cfg(not(target_os = "macos"))]
fn team_signed() -> bool {
    true
}

/// Whether [`KeychainSecrets`] outlives the process here.
const HAS_KEYCHAIN: bool = cfg!(any(target_os = "macos", windows));

/// The Keychain, or the file on Linux and for a macOS build no team signed (see the
/// module's notes). Pass `cfg!(debug_assertions)` as `dev_build`, so signed
/// release builds ignore `QUARK_DEV_SECRETS=file`.
pub fn default_secrets(store_dir: impl Into<PathBuf>, dev_build: bool) -> Box<dyn Secrets> {
    let wanted = std::env::var("QUARK_DEV_SECRETS").ok();
    if !HAS_KEYCHAIN || use_file(wanted.as_deref(), dev_build, team_signed()) {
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

    /// The `keyring` crate's Linux store is in memory: a sign-in would be lost
    /// when the command that made it ends.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sign_in_on_linux_outlives_the_process() {
        let d = tempfile::tempdir().unwrap();
        default_secrets(d.path(), false).set("a", "s").unwrap();
        assert!(d.path().join(DEV_FILE).exists());
        let again = default_secrets(d.path(), false);
        assert_eq!(again.get("a").unwrap().as_deref(), Some("s"));
    }

    // These never open the real Keychain: a test binary is a new signature
    // each time, so macOS would ask for the login password.
    #[test]
    fn signed_release_builds_ignore_the_file_switch() {
        assert!(!use_file(None, false, true));
        assert!(!use_file(Some("file"), false, true));
        assert!(use_file(Some("file"), true, true));
        assert!(!use_file(None, true, true));
    }

    #[test]
    fn builds_without_a_team_use_the_file_unless_told_keychain() {
        for dev_build in [true, false] {
            assert!(use_file(None, dev_build, false));
            assert!(use_file(Some("file"), dev_build, false));
            assert!(!use_file(Some("keychain"), dev_build, false));
        }
    }

    /// Cargo's test binaries are ad-hoc signed by the linker.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn a_test_binary_has_no_team() {
        assert!(!team_signed());
    }
}
