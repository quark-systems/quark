//! Secrets quarkd keeps for accounts: API keys, in the macOS Keychain, or in
//! AWS Secrets Manager when quarkd runs as a data-plane core
//! (`docs/engine/remote-core.md`).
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
use tokio::io::AsyncWriteExt;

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

impl Keychain {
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
        let mut child = cmd
            .spawn()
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
    Disabled,
}

#[async_trait]
impl quark_supervisor::Secrets for DefaultStore {
    async fn get(&self, service: &str) -> Result<String, String> {
        match self {
            DefaultStore::Keychain(k) => k.get(service).await,
            DefaultStore::Aws(a) => a.get(service).await,
            DefaultStore::Disabled => Err(format!(
                "local Keychain storage is disabled in this environment (requested {service})"
            )),
        }
    }
}

#[async_trait]
impl SecretStore for DefaultStore {
    async fn set(&self, service: &str, secret: &str) -> Result<(), String> {
        match self {
            DefaultStore::Keychain(k) => k.set(service, secret).await,
            DefaultStore::Aws(a) => a.set(service, secret).await,
            DefaultStore::Disabled => {
                Err("local Keychain storage is disabled in this environment".into())
            }
        }
    }

    async fn delete(&self, service: &str) -> Result<(), String> {
        match self {
            DefaultStore::Keychain(k) => k.delete(service).await,
            DefaultStore::Aws(a) => a.delete(service).await,
            DefaultStore::Disabled => Ok(()),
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
        let mut child = cmd
            .spawn()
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
        if let Some((at, v)) = self.cache.lock().unwrap().get(service) {
            if at.elapsed() < CACHE_FOR {
                return Ok(v.clone());
            }
        }
        let id = self.secret_id(service)?;
        let out = self
            .run(&["get-secret-value", "--secret-id", &id], None)
            .await
            .map_err(|e| {
                if Self::not_found(&e) {
                    format!("no secret for {service}")
                } else {
                    e
                }
            })?;
        let v: serde_json::Value =
            serde_json::from_str(&out).map_err(|_| "unreadable Secrets Manager answer")?;
        let secret = v["SecretString"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("no secret for {service}"))?
            .to_string();
        self.cache
            .lock()
            .unwrap()
            .insert(service.into(), (Instant::now(), secret.clone()));
        Ok(secret)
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
