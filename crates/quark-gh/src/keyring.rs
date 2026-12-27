//! The system keyring: the freedesktop Secret Service (GNOME Keyring,
//! KeePassXC, KWallet) over the session bus. One of the two places quarkd
//! keeps a secret on Linux, and where `gh` keeps its logins.
//!
//! It never waits for a person. The Secret Service unlocks a collection by
//! showing a prompt, which a quarkd nobody is looking at would wait on
//! forever, so this client only uses a collection that is unlocked already
//! and dismisses any prompt it is handed. It doesn't start the service
//! either: a name that could be activated is not a keyring in use. Every
//! operation has a time limit.
//!
//! It speaks D-Bus itself (`zbus`) rather than running `secret-tool`, which
//! is often not installed, or using the `keyring` or `secret-service`
//! crates, which answer a locked collection by prompting. Values cross the
//! session bus in the protocol's `plain` form: the bus is a socket only this
//! user can open, and any program of this user can ask an unlocked keyring
//! for its items anyway.

use std::time::Duration;

/// Longest an operation may take, from connecting to the last answer.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Why the keyring can't be used now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// No session bus, no Secret Service on it, or no keyring in it.
    Absent(String),
    Locked,
    /// It is there and unlocked, but did not do what was asked.
    Failing(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absent(why) => write!(f, "the system keyring isn't running here ({why})"),
            Self::Locked => write!(f, "the system keyring is locked"),
            Self::Failing(why) => {
                write!(f, "the system keyring didn't answer as it should ({why})")
            }
        }
    }
}

/// Which items an operation is about: this Quark home's `service`. Homes
/// share a person's keyring, so each marks its items with its own id.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    pub home: &'a str,
    pub service: &'a str,
}

/// The keyring on the session bus, or on the bus at `address`.
#[derive(Debug, Clone, Default)]
pub struct Keyring {
    address: Option<String>,
    timeout: Option<Duration>,
}

impl Keyring {
    /// The keyring on the bus at `address` (tests).
    pub fn at(address: impl Into<String>) -> Self {
        Self {
            address: Some(address.into()),
            timeout: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    async fn limited<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, Trouble>>,
    ) -> Result<T, Trouble> {
        let limit = self.timeout.unwrap_or(TIMEOUT);
        tokio::time::timeout(limit, work)
            .await
            .unwrap_or_else(|_| Err(Trouble::Failing(format!("no answer in {limit:?}"))))
    }

    /// Whether a secret can be kept here now: the service answers and its
    /// default collection is unlocked.
    pub async fn check(&self) -> Result<(), Trouble> {
        self.limited(async {
            let bus = dbus::Service::connect(self.address.as_deref()).await?;
            bus.collection().await.map(|_| ())
        })
        .await
    }

    /// Whether `gh` can read its logins here now without anyone being asked
    /// for a password. It keeps them in the collection named `login`, else
    /// in the default one (go-keyring's `GetLoginCollection`), which can be
    /// locked while the other isn't.
    pub async fn check_gh(&self) -> Result<(), Trouble> {
        self.limited(async {
            let bus = dbus::Service::connect(self.address.as_deref()).await?;
            bus.login_unlocked().await
        })
        .await
    }

    /// Keep `secret` as `version` of `item`, and read it back.
    pub async fn put(&self, item: Item<'_>, version: &str, secret: &str) -> Result<(), Trouble> {
        self.limited(async {
            let bus = dbus::Service::connect(self.address.as_deref()).await?;
            bus.create(item, version, secret).await?;
            match bus.read(item, version).await? {
                Some(kept) if kept == secret => Ok(()),
                _ => Err(Trouble::Failing("it didn't keep the secret".into())),
            }
        })
        .await
    }

    /// `version` of `item`; `None` when an unlocked keyring doesn't have it.
    pub async fn get(&self, item: Item<'_>, version: &str) -> Result<Option<String>, Trouble> {
        self.limited(async {
            let bus = dbus::Service::connect(self.address.as_deref()).await?;
            bus.read(item, version).await
        })
        .await
    }

    /// Delete every version of `item` but `keep`. `Ok` only when none is left.
    pub async fn clear(&self, item: Item<'_>, keep: Option<&str>) -> Result<(), Trouble> {
        self.limited(async {
            let bus = dbus::Service::connect(self.address.as_deref()).await?;
            bus.clear(item, keep).await
        })
        .await
    }
}

#[cfg(target_os = "linux")]
mod dbus {
    use std::collections::HashMap;

    use zbus::names::OwnedUniqueName;
    use zbus::zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value};
    use zbus::Connection;

    use super::{Item, Trouble};

    const NAME: &str = "org.freedesktop.secrets";
    const ROOT: &str = "/org/freedesktop/secrets";
    const SERVICE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION: &str = "org.freedesktop.Secret.Collection";
    const ITEM: &str = "org.freedesktop.Secret.Item";
    const PROMPT: &str = "org.freedesktop.Secret.Prompt";
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
    const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
    /// GNOME Keyring's collection in memory, gone at sign-out.
    const VOLATILE: &str = "/org/freedesktop/secrets/collection/session";

    /// A secret on the bus: session, parameters, value, content type.
    type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

    impl From<zbus::Error> for Trouble {
        fn from(e: zbus::Error) -> Self {
            match &e {
                // Only the error's name: a message could quote what was sent.
                zbus::Error::MethodError(name, _, _) if name.ends_with(".IsLocked") => Self::Locked,
                zbus::Error::MethodError(name, _, _) => Self::Failing(name.to_string()),
                _ => Self::Failing(e.to_string()),
            }
        }
    }

    impl From<zbus::zvariant::Error> for Trouble {
        fn from(e: zbus::zvariant::Error) -> Self {
            Self::Failing(e.to_string())
        }
    }

    /// The Secret Service that owns the name now, and a session with it.
    pub struct Service {
        bus: Connection,
        owner: OwnedUniqueName,
        session: OwnedObjectPath,
    }

    impl Service {
        pub async fn connect(address: Option<&str>) -> Result<Self, Trouble> {
            let builder = match address {
                Some(a) => zbus::connection::Builder::address(a),
                None => zbus::connection::Builder::session(),
            };
            let absent = |e: zbus::Error| Trouble::Absent(format!("no session bus: {e}"));
            let bus = builder.map_err(absent)?.build().await.map_err(absent)?;
            // Calls go to the owner, not the name, so they never start a service.
            let owner = zbus::fdo::DBusProxy::new(&bus)
                .await?
                .get_name_owner(NAME.try_into().map_err(zbus::Error::from)?)
                .await
                .map_err(|e| match e {
                    zbus::fdo::Error::NameHasNoOwner(_) => {
                        Trouble::Absent("no Secret Service on the session bus".into())
                    }
                    e => Trouble::Failing(e.to_string()),
                })?;
            let mut me = Self {
                bus,
                owner,
                session: ObjectPath::try_from("/")?.into(),
            };
            let (_, session): (OwnedValue, OwnedObjectPath) = me
                .call(ROOT, SERVICE, "OpenSession", &("plain", Value::from("")))
                .await?;
            me.session = session;
            Ok(me)
        }

        async fn call<B, R>(
            &self,
            path: &str,
            interface: &str,
            method: &str,
            body: &B,
        ) -> Result<R, Trouble>
        where
            B: serde::Serialize + DynamicType,
            R: serde::de::DeserializeOwned + zbus::zvariant::Type,
        {
            let reply = self
                .bus
                .call_method(Some(&self.owner), path, Some(interface), method, body)
                .await?;
            Ok(reply.body().deserialize()?)
        }

        /// The default collection, when it is unlocked.
        pub async fn collection(&self) -> Result<OwnedObjectPath, Trouble> {
            let path: OwnedObjectPath =
                self.call(ROOT, SERVICE, "ReadAlias", &("default",)).await?;
            if path.as_str() == "/" || path.as_str() == VOLATILE {
                return Err(Trouble::Absent("it has no default keyring".into()));
            }
            self.unlocked(path.as_str()).await?;
            Ok(path)
        }

        async fn unlocked(&self, collection: &str) -> Result<(), Trouble> {
            let locked: OwnedValue = self
                .call(collection, PROPERTIES, "Get", &(COLLECTION, "Locked"))
                .await?;
            match bool::try_from(locked) {
                Ok(false) => Ok(()),
                Ok(true) => Err(Trouble::Locked),
                Err(e) => Err(e.into()),
            }
        }

        /// The collection named `login`, else the default one, is unlocked.
        pub async fn login_unlocked(&self) -> Result<(), Trouble> {
            let all: OwnedValue = self
                .call(ROOT, PROPERTIES, "Get", &(SERVICE, "Collections"))
                .await?;
            let all = Vec::<OwnedObjectPath>::try_from(all)?;
            if all.iter().any(|c| c.as_str() == LOGIN) {
                return self.unlocked(LOGIN).await;
            }
            self.collection().await.map(|_| ())
        }

        /// A call answered with a prompt wants a person: call it off.
        async fn no_prompt(&self, prompt: &OwnedObjectPath) -> Result<(), Trouble> {
            if prompt.as_str() == "/" {
                return Ok(());
            }
            let _: Result<(), _> = self.call(prompt.as_str(), PROMPT, "Dismiss", &()).await;
            Err(Trouble::Locked)
        }

        /// The unlocked and the locked items that match.
        async fn search(
            &self,
            item: Item<'_>,
            version: Option<&str>,
        ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), Trouble> {
            self.call(ROOT, SERVICE, "SearchItems", &(attributes(item, version),))
                .await
        }

        pub async fn create(
            &self,
            item: Item<'_>,
            version: &str,
            secret: &str,
        ) -> Result<(), Trouble> {
            let collection = self.collection().await?;
            let label = format!("Quark: {}", item.service);
            let properties = HashMap::from([
                ("org.freedesktop.Secret.Item.Label", Value::from(label)),
                (
                    "org.freedesktop.Secret.Item.Attributes",
                    Value::from(attributes(item, Some(version))),
                ),
            ]);
            let secret: Secret = (
                self.session.clone(),
                Vec::new(),
                secret.as_bytes().to_vec(),
                "text/plain; charset=utf8".into(),
            );
            let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = self
                .call(
                    collection.as_str(),
                    COLLECTION,
                    "CreateItem",
                    &(properties, secret, true),
                )
                .await?;
            self.no_prompt(&prompt).await
        }

        pub async fn read(&self, item: Item<'_>, version: &str) -> Result<Option<String>, Trouble> {
            let (unlocked, locked) = self.search(item, Some(version)).await?;
            let Some(path) = unlocked.first() else {
                if locked.is_empty() {
                    // Not every service lists what a locked keyring holds.
                    self.collection().await?;
                    return Ok(None);
                }
                return Err(Trouble::Locked);
            };
            let ((_, _, value, _),): (Secret,) = self
                .call(path.as_str(), ITEM, "GetSecret", &(&self.session,))
                .await?;
            String::from_utf8(value)
                .map(Some)
                .map_err(|_| Trouble::Failing("the secret isn't text".into()))
        }

        pub async fn clear(&self, item: Item<'_>, keep: Option<&str>) -> Result<(), Trouble> {
            let (unlocked, locked) = self.search(item, None).await?;
            let kept = match keep {
                Some(v) => {
                    let (a, b) = self.search(item, Some(v)).await?;
                    [a, b].concat()
                }
                None => Vec::new(),
            };
            for path in unlocked.iter().filter(|p| !kept.contains(p)) {
                let prompt: OwnedObjectPath = self.call(path.as_str(), ITEM, "Delete", &()).await?;
                self.no_prompt(&prompt).await?;
            }
            if locked.iter().any(|p| !kept.contains(p)) {
                return Err(Trouble::Locked);
            }
            if unlocked.is_empty() {
                // Nothing listed proves nothing while the keyring is locked.
                self.collection().await?;
            }
            Ok(())
        }
    }

    fn attributes<'a>(item: Item<'a>, version: Option<&'a str>) -> HashMap<&'a str, &'a str> {
        let mut a = HashMap::from([
            ("application", "quark"),
            ("quark-home", item.home),
            ("service", item.service),
        ]);
        if let Some(v) = version {
            a.insert("version", v);
        }
        a
    }
}

/// Quark reads the Secret Service on Linux only.
#[cfg(not(target_os = "linux"))]
mod dbus {
    use super::{Item, Trouble};

    pub enum Service {}

    impl Service {
        pub async fn connect(_: Option<&str>) -> Result<Self, Trouble> {
            Err(Trouble::Absent("Quark uses it on Linux only".into()))
        }
        pub async fn collection(&self) -> Result<(), Trouble> {
            match *self {}
        }
        pub async fn login_unlocked(&self) -> Result<(), Trouble> {
            match *self {}
        }
        pub async fn create(&self, _: Item<'_>, _: &str, _: &str) -> Result<(), Trouble> {
            match *self {}
        }
        pub async fn read(&self, _: Item<'_>, _: &str) -> Result<Option<String>, Trouble> {
            match *self {}
        }
        pub async fn clear(&self, _: Item<'_>, _: Option<&str>) -> Result<(), Trouble> {
            match *self {}
        }
    }
}
