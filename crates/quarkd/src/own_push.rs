//! Notifications sent straight to Apple, with this quarkd's own push key
//! (`docs/engine/push.md`), for a Quark reached at its own address. A quarkd
//! that is a runtime of Quark Cloud's goes through Quark Cloud instead.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use quark_apns::{Apns, Message, Push, Sent};

use crate::push::{Carrier, Device};
use crate::store::Store;

/// Apple's push key, as the start command names it. The key itself stays in
/// its file.
#[derive(Debug, Clone, Default)]
pub struct PushKey {
    /// The `.p8` file Apple gave.
    pub file: Option<PathBuf>,
    pub id: Option<String>,
    pub team: Option<String>,
    /// The app's bundle id.
    pub app: String,
}

impl PushKey {
    /// Apple's push service with this key; `None` when none is set.
    pub fn load(&self) -> Result<Option<Apns>> {
        let given = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
        let (file, id, team) = match (&self.file, given(&self.id), given(&self.team)) {
            (None, None, None) => return Ok(None),
            (Some(f), Some(id), Some(team)) => (f, id, team),
            _ => bail!("set --apns-key-file, --apns-key-id and --apns-team, or none of them"),
        };
        let key = std::fs::read_to_string(file)
            .with_context(|| format!("the push key can't be read from {}", file.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(file).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
                tracing::warn!(file = %file.display(), "others on this machine can read the push key: run chmod 600 on it");
            }
        }
        Apns::new(&key, id.trim(), team.trim(), &self.app).map(Some)
    }
}

/// Sends to the devices registered here (`POST /v1/devices`).
pub struct Own {
    pub store: Arc<Store>,
    pub push: Arc<dyn Push>,
}

#[async_trait]
impl Carrier for Own {
    async fn devices(&self) -> Result<Vec<Device>> {
        let to = self.registered().await?;
        Ok(to
            .into_iter()
            .map(|d| Device {
                id: d.id,
                public_key: d.public_key,
            })
            .collect())
    }

    async fn push(&self, messages: &[Message]) -> Result<Vec<Sent>> {
        let to = self.registered().await?;
        let mut results = Vec::with_capacity(messages.len());
        for m in messages {
            let Some(d) = to.iter().find(|d| d.id == m.device) else {
                results.push(Sent::Gone);
                continue;
            };
            let sent = self.push.send(d, m).await;
            if sent == Sent::Gone {
                let (store, d) = (self.store.clone(), d.clone());
                tokio::task::spawn_blocking(move || store.drop_device(&d.id, &d.push_token))
                    .await??;
            }
            results.push(sent);
        }
        Ok(results)
    }
}

impl Own {
    async fn registered(&self) -> Result<Vec<quark_apns::Device>> {
        let store = self.store.clone();
        Ok(tokio::task::spawn_blocking(move || store.push_devices()).await??)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_push_key_is_whole_or_not_set() {
        let mut k = PushKey {
            app: "systems.quark.ios".into(),
            ..PushKey::default()
        };
        assert!(k.load().unwrap().is_none());
        k.id = Some("KEY1".into());
        assert!(k.load().is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key.p8");
        std::fs::write(&file, "hunter2hunter2").unwrap();
        k.file = Some(file);
        k.team = Some("TEAM1".into());
        let e = k.load().err().unwrap();
        assert!(!format!("{e:?}").contains("hunter2"));
    }

    /// Apple, who no longer knows the token `bb…`.
    struct Apple;

    #[async_trait]
    impl Push for Apple {
        fn ready(&self) -> bool {
            true
        }
        async fn send(&self, to: &quark_apns::Device, _m: &Message) -> Sent {
            if to.push_token.starts_with('b') {
                Sent::Gone
            } else {
                Sent::Sent
            }
        }
    }

    #[tokio::test]
    async fn a_phone_is_told_until_its_app_is_gone() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let device = |token: &str, key: &str| quark_systems::RegisterDevice {
            push_token: token.repeat(32),
            sandbox: false,
            public_key: key.into(),
            name: "Sam's iPhone".into(),
        };
        let first = store.register_device(&device("a", "one"), None).unwrap();
        // Again at a new token, and once more after the app was installed again.
        assert_eq!(
            store.register_device(&device("c", "one"), None).unwrap(),
            first
        );
        let second = store.register_device(&device("c", "two"), None).unwrap();
        let gone = store.register_device(&device("b", "three"), None).unwrap();
        let own = Own {
            store: store.clone(),
            push: Arc::new(Apple),
        };
        let ids: Vec<String> = own
            .devices()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&second) && ids.contains(&gone));
        let to = |id: &str| Message {
            device: id.into(),
            sealed: "c2VhbGVk".into(),
            collapse: None,
            kind: Default::default(),
        };
        let sent = own
            .push(&[to(&second), to(&gone), to(&first)])
            .await
            .unwrap();
        assert_eq!(sent, [Sent::Sent, Sent::Gone, Sent::Gone]);
        assert_eq!(own.devices().await.unwrap().len(), 1);
    }
    #[test]
    fn ending_a_sign_in_ends_its_notifications() {
        let store = Store::open_in_memory().unwrap();
        let device = |key: &str| quark_systems::RegisterDevice {
            push_token: key.repeat(32),
            sandbox: false,
            public_key: key.into(),
            name: "Phone".into(),
        };
        for id in ["pd_1", "pd_2"] {
            store.add_pairing_code(id, "9", "0").unwrap();
            let row = crate::store::pairing::DeviceRow {
                id: id.into(),
                name: "Phone".into(),
                kind: "phone".into(),
                paired_at: "1".into(),
                last_seen_at: "1".into(),
            };
            assert!(store.pair_device(id, &row, id).unwrap());
        }
        // Registered before it signed in, then with its first sign-in.
        store.register_device(&device("a"), None).unwrap();
        store.register_device(&device("a"), Some("pd_1")).unwrap();
        let other = store.register_device(&device("b"), None).unwrap();
        // It signed in again since: the old sign-in no longer matters to it.
        let again = store.register_device(&device("c"), Some("pd_1")).unwrap();
        store.register_device(&device("c"), Some("pd_2")).unwrap();
        assert!(store.delete_paired_device("pd_1").unwrap());
        let left: Vec<String> = store
            .push_devices()
            .unwrap()
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&other) && left.contains(&again));
    }
}
