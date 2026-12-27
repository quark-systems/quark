//! Secrets quarkd keeps for accounts and Projects: in the macOS Keychain; on
//! Linux in the system keyring or a sealed file ([`local`]); in AWS Secrets
//! Manager when quarkd runs as a data-plane core
//! (`docs/engine/remote-core.md`), or in a sealed file on the home when the
//! core runs in a Kubernetes actor and its key is handed in from outside.
//!
//! A key never reaches the database or the event log. An account records
//! only its service name (`quark/accounts/<id>`), and a worker's environment
//! carries a reference the supervisor resolves when it starts the session
//! ([`quark_supervisor::secrets`]). Every caller takes the process's store
//! from [`default_store`], so the same service names work in both places.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_systems::{SecretPlace, SecretStorage, SecretsOff};
use tokio::io::AsyncWriteExt;

pub use quark_gh::keyring;
pub mod local;

/// The Keychain account name every item is stored under.
const KEYCHAIN_ACCOUNT: &str = "quark";
/// Longest a Keychain call may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where account secrets are kept.
#[async_trait]
pub trait SecretStore: quark_supervisor::Secrets {
    /// Store `secret` under `service`, replacing any earlier one.
    async fn set(&self, service: &str, secret: &str) -> Result<(), String>;
    /// Remove `service`'s secret; absent is fine.
    async fn delete(&self, service: &str) -> Result<(), String>;
    /// Where `service`'s secret is, when the store can tell.
    fn kept(&self, _service: &str) -> Option<Kept> {
        None
    }
    /// Where secrets go now, and what is wrong with it.
    async fn storage(&self) -> SecretStorage {
        SecretStorage::default()
    }
}

/// Where one secret is ([`SecretStore::kept`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    pub place: SecretPlace,
    /// An earlier value may still be in the system keyring.
    pub old_copy: bool,
}

impl From<SecretPlace> for Kept {
    fn from(place: SecretPlace) -> Self {
        Self {
            place,
            old_copy: false,
        }
    }
}

/// The login Keychain, through `security`.
#[derive(Debug, Clone)]
pub struct Keychain {
    pub bin: String,
}

impl Default for Keychain {
    fn default() -> Self {
        Self {
            bin: "/usr/bin/security".into(),
        }
    }
}

/// `cmd.spawn()`, tried again briefly on `ETXTBSY`: a helper written just
/// now (as tests do) can be busy while another thread's freshly forked
/// child still holds its write handle, until that child execs.
async fn spawn_retrying_busy(
    cmd: &mut tokio::process::Command,
) -> std::io::Result<tokio::process::Child> {
    const TEXT_FILE_BUSY: i32 = 26;
    let mut tries = 0u64;
    loop {
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) && tries < 20 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(10 * tries)).await;
            }
            r => return r,
        }
    }
}

impl Keychain {
    /// Like [`Self::run`], but keeps the exit code: `security` reports a
    /// missing item with code 44, which a lookup needs to tell apart
    /// from a failure.
    async fn run_status(
        &self,
        args: &[&str],
        stdin: Option<String>,
    ) -> Result<(bool, i32, String, String), String> {
        let mut cmd = tokio::process::Command::new(&self.bin);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = spawn_retrying_busy(&mut cmd)
            .await
            .map_err(|e| format!("the Keychain is not available here ({}: {e})", self.bin))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(text.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
        }
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| "the Keychain did not answer".to_string())?
            .map_err(|e| e.to_string())?;
        Ok((
            out.status.success(),
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    async fn run(&self, args: &[&str], stdin: Option<String>) -> Result<String, String> {
        let mut cmd = tokio::process::Command::new(&self.bin);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = spawn_retrying_busy(&mut cmd)
            .await
            .map_err(|e| format!("the Keychain is not available here ({}: {e})", self.bin))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(text.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
        }
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| "the Keychain did not answer".to_string())?
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(err
                .lines()
                .next()
                .unwrap_or("Keychain call failed")
                .trim()
                .into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[async_trait]
impl quark_supervisor::Secrets for Keychain {
    async fn get(&self, service: &str) -> Result<String, String> {
        let out = self
            .run(
                &[
                    "find-generic-password",
                    "-a",
                    KEYCHAIN_ACCOUNT,
                    "-s",
                    service,
                    "-w",
                ],
                None,
            )
            .await?;
        let secret = out.trim_end_matches(['\r', '\n']).to_string();
        if secret.is_empty() {
            return Err(format!("no Keychain item for {service}"));
        }
        Ok(secret)
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        use quark_supervisor::Lookup;
        let (ok, code, stdout, stderr) = match self
            .run_status(
                &[
                    "find-generic-password",
                    "-a",
                    KEYCHAIN_ACCOUNT,
                    "-s",
                    service,
                    "-w",
                ],
                None,
            )
            .await
        {
            Ok(r) => r,
            Err(e) => return Lookup::Failed(e),
        };
        if !ok {
            return if code == 44 {
                Lookup::Absent
            } else {
                Lookup::Failed(
                    stderr
                        .lines()
                        .next()
                        .unwrap_or("Keychain call failed")
                        .trim()
                        .to_string(),
                )
            };
        }
        let secret = stdout.trim_end_matches(['\r', '\n']).to_string();
        if secret.is_empty() {
            Lookup::Absent
        } else {
            Lookup::Found(secret)
        }
    }
}

#[async_trait]
impl SecretStore for Keychain {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        check_plain(service)?;
        check_plain(secret)?;
        // Through `security -i` on stdin, so the secret is never on a
        // command line other processes can read.
        let line = format!(
            "add-generic-password -U -a {KEYCHAIN_ACCOUNT} -s \"{service}\" -w \"{secret}\"\n"
        );
        self.run(&["-i"], Some(line)).await.map(|_| ())
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        match self
            .run(
                &[
                    "delete-generic-password",
                    "-a",
                    KEYCHAIN_ACCOUNT,
                    "-s",
                    service,
                ],
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.contains("could not be found") => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Text safe inside a `security -i` double-quoted argument.
fn check_plain(s: &str) -> Result<(), String> {
    if s.is_empty()
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return Err("must be non-empty with no spaces, quotes or backslashes".into());
    }
    Ok(())
}

/// The store this process keeps secrets in, selected by the daemon at startup.
pub fn default_store() -> DefaultStore {
    DEFAULT
        .get()
        .cloned()
        .unwrap_or_else(|| DefaultStore::Keychain(Keychain::default()))
}

static DEFAULT: OnceLock<DefaultStore> = OnceLock::new();

/// Select the secret store before anything in the daemon reads a secret.
pub(crate) fn set_default_store(store: DefaultStore) -> Result<(), String> {
    DEFAULT
        .set(store)
        .map_err(|_| "the secret store was already chosen".to_string())
}

/// Secret storage available to daemon components.
#[derive(Debug, Clone)]
pub enum DefaultStore {
    Keychain(Keychain),
    Aws(SecretsManager),
    File(std::sync::Arc<FileSecrets>),
    Local(std::sync::Arc<local::LocalSecrets>),
    Disabled(SecretsOff),
}

#[async_trait]
impl quark_supervisor::Secrets for DefaultStore {
    async fn get(&self, service: &str) -> Result<String, String> {
        let got = match self {
            DefaultStore::Keychain(k) => k.get(service).await,
            DefaultStore::Aws(a) => a.get(service).await,
            DefaultStore::File(f) => f.get(service).await,
            DefaultStore::Local(l) => l.get(service).await,
            DefaultStore::Disabled(why) => Err(why.to_string()),
        };
        // Whatever the store holds never reaches a log.
        if let Ok(secret) = &got {
            quark_redact::remember(secret);
        }
        got
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        use quark_supervisor::Lookup;
        let found = match self {
            DefaultStore::Keychain(k) => k.lookup(service).await,
            DefaultStore::Aws(a) => a.lookup(service).await,
            DefaultStore::File(f) => f.lookup(service).await,
            DefaultStore::Local(l) => l.lookup(service).await,
            DefaultStore::Disabled(why) => Lookup::Failed(why.to_string()),
        };
        if let Lookup::Found(secret) = &found {
            quark_redact::remember(secret);
        }
        found
    }
}

#[async_trait]
impl SecretStore for DefaultStore {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        quark_redact::remember(secret);
        match self {
            DefaultStore::Keychain(k) => k.set(service, secret).await,
            DefaultStore::Aws(a) => a.set(service, secret).await,
            DefaultStore::File(f) => f.set(service, secret).await,
            DefaultStore::Local(l) => l.set(service, secret).await,
            DefaultStore::Disabled(why) => Err(why.to_string()),
        }
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        match self {
            DefaultStore::Keychain(k) => k.delete(service).await,
            DefaultStore::Aws(a) => a.delete(service).await,
            DefaultStore::File(f) => f.delete(service).await,
            DefaultStore::Local(l) => l.delete(service).await,
            DefaultStore::Disabled(_) => Ok(()),
        }
    }

    fn kept(&self, service: &str) -> Option<Kept> {
        match self {
            DefaultStore::Keychain(_) => Some(SecretPlace::Keychain.into()),
            DefaultStore::Aws(_) | DefaultStore::File(_) => Some(SecretPlace::Managed.into()),
            DefaultStore::Local(l) => l.kept(service),
            DefaultStore::Disabled(_) => None,
        }
    }

    async fn storage(&self) -> SecretStorage {
        let at = |place| SecretStorage {
            place: Some(place),
            ..Default::default()
        };
        match self {
            DefaultStore::Keychain(_) => at(SecretPlace::Keychain),
            DefaultStore::Aws(_) | DefaultStore::File(_) => at(SecretPlace::Managed),
            DefaultStore::Local(l) => l.storage().await,
            DefaultStore::Disabled(why) => SecretStorage {
                off: Some(*why),
                ..Default::default()
            },
        }
    }
}

/// AWS Secrets Manager, through the `aws` CLI and the instance's role.
///
/// Service `quark/<rest>` is secret `quark/<data plane>/<rest>`, so one
/// data plane's role, scoped to `quark/<data plane>/*`, reaches only its
/// own secrets. New secrets are encrypted with the data plane's KMS key
/// and tagged with its id. Values go to the CLI on stdin, never on its
/// command line. Reads are cached for a minute.
#[derive(Debug, Clone)]
pub struct SecretsManager {
    pub bin: String,
    pub region: String,
    pub data_plane: String,
    /// The KMS key new secrets are encrypted with; the account default
    /// when `None`.
    pub kms_key: Option<String>,
    cache: std::sync::Arc<Mutex<HashMap<String, (Instant, String)>>>,
}

const CACHE_FOR: Duration = Duration::from_secs(60);

impl SecretsManager {
    pub fn new(region: &str, data_plane: &str, kms_key: Option<String>) -> Self {
        Self {
            bin: "aws".into(),
            region: region.into(),
            data_plane: data_plane.into(),
            kms_key,
            cache: Default::default(),
        }
    }

    /// The secret id for a service name.
    pub fn secret_id(&self, service: &str) -> Result<String, String> {
        let rest = service
            .strip_prefix("quark/")
            .filter(|r| {
                !r.is_empty() && !r.contains("..") && !r.starts_with('/') && !r.contains("//")
            })
            .ok_or_else(|| format!("not a Quark secret name: {service}"))?;
        if !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_+=.@-".contains(c))
        {
            return Err(format!("not a Quark secret name: {service}"));
        }
        Ok(format!("quark/{}/{rest}", self.data_plane))
    }

    async fn run(&self, args: &[&str], stdin: Option<String>) -> Result<String, String> {
        let mut argv: Vec<String> = [&self.bin, "--region", &self.region, "--output", "json"]
            .into_iter()
            .chain(["secretsmanager"])
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        if stdin.is_some() {
            argv = quark_backends::aws_stdin_via_file(argv);
        }
        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = spawn_retrying_busy(&mut cmd)
            .await
            .map_err(|e| format!("Secrets Manager is not reachable ({}: {e})", self.bin))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(text.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
        }
        let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
            .await
            .map_err(|_| "Secrets Manager did not answer".to_string())?
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Secrets Manager call failed");
            return Err(line.trim().into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn not_found(e: &str) -> bool {
        e.contains("ResourceNotFoundException")
    }
}

#[async_trait]
impl quark_supervisor::Secrets for SecretsManager {
    async fn get(&self, service: &str) -> Result<String, String> {
        use quark_supervisor::Lookup;
        match self.lookup(service).await {
            Lookup::Found(v) => Ok(v),
            Lookup::Absent => Err(format!("no secret for {service}")),
            Lookup::Failed(e) => Err(e),
        }
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        use quark_supervisor::Lookup;
        if let Some((at, v)) = self.cache.lock().unwrap().get(service) {
            if at.elapsed() < CACHE_FOR {
                return Lookup::Found(v.clone());
            }
        }
        let id = match self.secret_id(service) {
            Ok(id) => id,
            Err(e) => return Lookup::Failed(e),
        };
        let out = match self
            .run(&["get-secret-value", "--secret-id", &id], None)
            .await
        {
            Ok(out) => out,
            Err(e) => {
                return if Self::not_found(&e) {
                    Lookup::Absent
                } else {
                    Lookup::Failed(e)
                };
            }
        };
        let secret = serde_json::from_str::<serde_json::Value>(&out)
            .ok()
            .and_then(|v| v["SecretString"].as_str().map(str::to_string))
            .filter(|s| !s.is_empty());
        let Some(secret) = secret else {
            return Lookup::Failed("unreadable Secrets Manager answer".into());
        };
        self.cache
            .lock()
            .unwrap()
            .insert(service.into(), (Instant::now(), secret.clone()));
        Lookup::Found(secret)
    }
}

#[async_trait]
impl SecretStore for SecretsManager {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("must be non-empty".into());
        }
        let id = self.secret_id(service)?;
        self.cache.lock().unwrap().remove(service);
        let put = serde_json::json!({"SecretId": id, "SecretString": secret});
        match self
            .run(
                &["put-secret-value", "--cli-input-json", "file:///dev/stdin"],
                Some(put.to_string()),
            )
            .await
        {
            Ok(_) => return Ok(()),
            Err(e) if Self::not_found(&e) => {}
            Err(e) => return Err(e),
        }
        let mut create = serde_json::json!({
            "Name": id,
            "SecretString": secret,
            "Tags": [
                {"Key": "quark:data-plane", "Value": self.data_plane},
                {"Key": "quark:managed-by", "Value": "quarkd"},
            ],
        });
        if let Some(k) = &self.kms_key {
            create["KmsKeyId"] = k.clone().into();
        }
        self.run(
            &["create-secret", "--cli-input-json", "file:///dev/stdin"],
            Some(create.to_string()),
        )
        .await
        .map(|_| ())
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        let id = self.secret_id(service)?;
        self.cache.lock().unwrap().remove(service);
        match self
            .run(
                &[
                    "delete-secret",
                    "--secret-id",
                    &id,
                    "--recovery-window-in-days",
                    "7",
                ],
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if Self::not_found(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Seals values with ChaCha20-Poly1305 under one 32-byte key, each for its
/// service name (the associated data): under another name it doesn't open.
#[derive(Debug)]
struct Sealer {
    key: ring::aead::LessSafeKey,
}

impl Sealer {
    fn new(key: &[u8]) -> Result<Self, String> {
        let unbound = ring::aead::UnboundKey::new(&ring::aead::CHACHA20_POLY1305, key)
            .map_err(|_| "the secrets key must be 32 bytes".to_string())?;
        Ok(Self {
            key: ring::aead::LessSafeKey::new(unbound),
        })
    }

    fn seal(&self, service: &str, secret: &str) -> Result<String, String> {
        use base64::Engine as _;
        let mut nonce = [0u8; 12];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| "no randomness".to_string())?;
        let mut buf = secret.as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(
                ring::aead::Nonce::assume_unique_for_key(nonce),
                ring::aead::Aad::from(service.as_bytes()),
                &mut buf,
            )
            .map_err(|_| "sealing failed".to_string())?;
        let mut out = nonce.to_vec();
        out.extend(buf);
        Ok(base64::engine::general_purpose::STANDARD.encode(out))
    }

    fn open(&self, service: &str, sealed: &str) -> Result<String, String> {
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(sealed)
            .map_err(|_| format!("{service}: not sealed"))?;
        if raw.len() < 12 {
            return Err(format!("{service}: not sealed"));
        }
        let (nonce, rest) = raw.split_at(12);
        let mut buf = rest.to_vec();
        let nonce = ring::aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| "nonce")?;
        let plain = self
            .key
            .open_in_place(nonce, ring::aead::Aad::from(service.as_bytes()), &mut buf)
            .map_err(|_| format!("{service}: can't be opened with this key"))?;
        String::from_utf8(plain.to_vec()).map_err(|_| format!("{service}: not text"))
    }
}

/// Secrets sealed in one file, for a core in a Kubernetes actor
/// (`docs/engine/remote-core.md`). Each value is sealed with
/// ChaCha20-Poly1305 under a 32-byte key that lives outside the actor and is
/// handed in on every boot (a file on tmpfs), with its service name as
/// associated data, so a value can't be moved to another name. The file sits
/// on the durable home; without the key it is unreadable.
#[derive(Debug)]
pub struct FileSecrets {
    path: std::path::PathBuf,
    sealer: Sealer,
    lock: Mutex<()>,
}

impl FileSecrets {
    /// `path`: the sealed file (made on first write). `key`: 32 bytes.
    pub fn new(path: std::path::PathBuf, key: &[u8]) -> Result<Self, String> {
        Ok(Self {
            path,
            sealer: Sealer::new(key)?,
            lock: Mutex::new(()),
        })
    }

    /// The key from a file holding 32 raw bytes or their base64.
    pub fn read_key(path: &std::path::Path) -> Result<Vec<u8>, String> {
        use base64::Engine as _;
        let raw = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        if raw.len() == 32 {
            return Ok(raw);
        }
        let text =
            String::from_utf8(raw).map_err(|_| "the secrets key is not 32 bytes or base64")?;
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|_| "the secrets key is not 32 bytes or base64".to_string())
    }

    fn load(&self) -> Result<HashMap<String, String>, String> {
        match std::fs::read(&self.path) {
            Ok(b) => {
                serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", self.path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(format!("reading {}: {e}", self.path.display())),
        }
    }

    fn save(&self, items: &HashMap<String, String>) -> Result<(), String> {
        use std::io::Write as _;
        let dir = self.path.parent().unwrap_or(std::path::Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        tmp.write_all(&serde_json::to_vec(items).map_err(|e| e.to_string())?)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        tmp.persist(&self.path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[async_trait]
impl quark_supervisor::Secrets for FileSecrets {
    async fn get(&self, service: &str) -> Result<String, String> {
        let _held = self.lock.lock().unwrap();
        let items = self.load()?;
        let sealed = items
            .get(service)
            .ok_or_else(|| format!("no secret for {service}"))?;
        self.sealer.open(service, sealed)
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        use quark_supervisor::Lookup;
        let _held = self.lock.lock().unwrap();
        let items = match self.load() {
            Ok(i) => i,
            Err(e) => return Lookup::Failed(e),
        };
        let Some(sealed) = items.get(service) else {
            return Lookup::Absent;
        };
        match self.sealer.open(service, sealed) {
            Ok(v) => Lookup::Found(v),
            Err(e) => Lookup::Failed(e),
        }
    }
}

#[async_trait]
impl SecretStore for FileSecrets {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        let _held = self.lock.lock().unwrap();
        let mut items = self.load()?;
        items.insert(service.into(), self.sealer.seal(service, secret)?);
        self.save(&items)
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        let _held = self.lock.lock().unwrap();
        let mut items = self.load()?;
        if items.remove(service).is_some() {
            self.save(&items)?;
        }
        Ok(())
    }
}

/// Secrets in memory, for tests.
#[derive(Debug, Default)]
pub struct MemorySecrets {
    items: Mutex<HashMap<String, String>>,
}

impl MemorySecrets {
    pub fn new() -> Self {
        Self::default()
    }

    /// The service names held.
    pub fn services(&self) -> Vec<String> {
        let mut s: Vec<String> = self.items.lock().unwrap().keys().cloned().collect();
        s.sort();
        s
    }
}

#[async_trait]
impl quark_supervisor::Secrets for MemorySecrets {
    async fn get(&self, service: &str) -> Result<String, String> {
        self.items
            .lock()
            .unwrap()
            .get(service)
            .cloned()
            .ok_or_else(|| format!("no Keychain item for {service}"))
    }

    async fn lookup(&self, service: &str) -> quark_supervisor::Lookup {
        use quark_supervisor::Lookup;
        match self.items.lock().unwrap().get(service) {
            Some(v) => Lookup::Found(v.clone()),
            None => Lookup::Absent,
        }
    }
}

#[async_trait]
impl SecretStore for MemorySecrets {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        check_plain(secret)?;
        self.items
            .lock()
            .unwrap()
            .insert(service.into(), secret.into());
        Ok(())
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        self.items.lock().unwrap().remove(service);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_secrets_are_sealed_per_name_and_key() {
        use quark_supervisor::Secrets as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.sealed");
        let f = FileSecrets::new(path.clone(), &[7u8; 32]).unwrap();
        f.set("quark/accounts/a/key", "sk-123").await.unwrap();
        f.set("quark/accounts/b/key", "sk-456").await.unwrap();
        assert_eq!(f.get("quark/accounts/a/key").await.unwrap(), "sk-123");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("sk-123"));
        // A value moved to another name doesn't open.
        let mut items: HashMap<String, String> = serde_json::from_str(&on_disk).unwrap();
        let a = items["quark/accounts/a/key"].clone();
        items.insert("quark/accounts/b/key".into(), a);
        std::fs::write(&path, serde_json::to_vec(&items).unwrap()).unwrap();
        assert!(f.get("quark/accounts/b/key").await.is_err());
        // Another key opens nothing.
        let other = FileSecrets::new(path.clone(), &[8u8; 32]).unwrap();
        assert!(other.get("quark/accounts/a/key").await.is_err());
        f.delete("quark/accounts/a/key").await.unwrap();
        assert!(f.get("quark/accounts/a/key").await.is_err());
        assert!(FileSecrets::new(path, &[1u8; 16]).is_err());
    }

    #[test]
    fn secrets_manager_names_stay_under_the_data_plane() {
        let sm = SecretsManager::new("us-west-2", "dp_1", None);
        assert_eq!(
            sm.secret_id("quark/accounts/a/host-token").unwrap(),
            "quark/dp_1/accounts/a/host-token"
        );
        for bad in [
            "accounts/a",
            "quark/",
            "quark/../dp_2/x",
            "quark//x",
            "quark/a b",
        ] {
            assert!(sm.secret_id(bad).is_err(), "{bad}");
        }
    }

    /// A fake `aws` that keeps each secret as a file, so the CLI calls are
    /// checked end to end. A deleted secret's file is emptied.
    #[cfg(unix)]
    #[tokio::test]
    async fn secrets_manager_through_a_fake_cli() {
        use quark_supervisor::Secrets;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("aws");
        let store = dir.path().join("store");
        std::fs::create_dir(&store).unwrap();
        // args: --region R --output json secretsmanager VERB ...
        let script = format!(
            r#"#!/bin/sh
store={store}
verb=$6
key() {{ printf '%s' "$1" | tr '/' '_'; }}
missing() {{ echo "An error occurred (ResourceNotFoundException)" >&2; exit 254; }}
case "$verb" in
  get-secret-value)
    f="$store/$(key "$8")"
    [ -s "$f" ] || missing
    printf '{{"SecretString": "%s"}}' "$(cat "$f")" ;;
  put-secret-value|create-secret)
    # Like the real CLI, read the input file (stdin arrives as a file).
    body=$(cat "${{8#file://}}")
    id=$(printf '%s' "$body" | sed -n 's/.*"SecretId":"\([^"]*\)".*/\1/p')
    [ -n "$id" ] || id=$(printf '%s' "$body" | sed -n 's/.*"Name":"\([^"]*\)".*/\1/p')
    f="$store/$(key "$id")"
    if [ "$verb" = put-secret-value ] && [ ! -s "$f" ]; then missing; fi
    printf '%s' "$body" | sed -n 's/.*"SecretString":"\([^"]*\)".*/\1/p' > "$f"
    echo '{{}}' ;;
  delete-secret)
    f="$store/$(key "$8")"
    [ -s "$f" ] || missing
    : > "$f"; echo '{{}}' ;;
esac
"#,
            store = store.display()
        );
        std::fs::write(&bin, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut sm = SecretsManager::new("us-west-2", "dp_1", Some("alias/k".into()));
        sm.bin = bin.display().to_string();
        assert!(sm
            .get("quark/accounts/a")
            .await
            .unwrap_err()
            .contains("no secret"));
        sm.set("quark/accounts/a", "first").await.unwrap(); // create
        assert!(store.join("quark_dp_1_accounts_a").exists());
        sm.set("quark/accounts/a", "second").await.unwrap(); // put
        assert_eq!(sm.get("quark/accounts/a").await.unwrap(), "second");
        sm.delete("quark/accounts/a").await.unwrap();
        sm.delete("quark/accounts/a").await.unwrap(); // absent is fine
        assert!(sm.get("quark/accounts/a").await.is_err());
    }

    #[test]
    fn only_plain_text_goes_into_a_keychain_command() {
        assert!(check_plain("bob_ak_123-abc.DEF").is_ok());
        for bad in ["", "a b", "a\"b", "a\\b", "a\nb"] {
            assert!(check_plain(bad).is_err(), "{bad:?}");
        }
    }
}
