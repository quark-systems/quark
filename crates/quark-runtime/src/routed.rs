//! Sessions on several hosts behind one [`SessionBackend`].
//!
//! The supervisor keeps one session backend. [`RoutedSessions`] is that
//! backend once workers run on more than this machine: a spec naming a
//! worker host ([`SessionSpec::host`]) goes to that host's backend (tmux
//! over its relay), everything else to the local one. A remote session's id
//! carries its host (`<host>~<id>`), so every later call routes by id alone.
//!
//! A host out of reach is not a host whose sessions ended: when its
//! [`SessionBackend::list`] fails, its sessions from the last good listing
//! are reported again, and any of its ids is [`SessionBackend::unknown`]
//! until it answers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use quark_core::session::{
    OutputStream, SessionBackend, SessionId, SessionInfo, SessionSpec, Snapshot, TermSize,
};
use quark_core::{CoreError, HostId, Result};

const SEP: char = '~';

/// Routes sessions to this machine's backend or a worker host's.
pub struct RoutedSessions {
    local: Arc<dyn SessionBackend>,
    hosts: RwLock<BTreeMap<HostId, Arc<dyn SessionBackend>>>,
    /// Each host's sessions at its last good listing.
    last: Mutex<BTreeMap<HostId, Vec<SessionInfo>>>,
    /// Hosts whose last listing failed, or that have no backend yet.
    dark: Mutex<BTreeSet<HostId>>,
}

impl RoutedSessions {
    pub fn new(local: Arc<dyn SessionBackend>) -> Self {
        Self {
            local,
            hosts: RwLock::default(),
            last: Mutex::default(),
            dark: Mutex::default(),
        }
    }

    /// Serve `host`'s sessions through `backend` (again, after a reconnect).
    pub fn set_host(&self, host: HostId, backend: Arc<dyn SessionBackend>) {
        self.hosts.write().unwrap().insert(host, backend);
    }

    /// Stop serving `host`. Its sessions count as unknown, not ended, until
    /// it is set again.
    pub fn unset_host(&self, host: &HostId) {
        self.hosts.write().unwrap().remove(host);
        self.dark.lock().unwrap().insert(host.clone());
    }

    /// A host that will be served but is not connected yet, such as one
    /// registered at start before its link is up: its sessions are unknown
    /// until then.
    pub fn expect_host(&self, host: HostId) {
        if !self.hosts.read().unwrap().contains_key(&host) {
            self.dark.lock().unwrap().insert(host);
        }
    }

    pub fn local(&self) -> &Arc<dyn SessionBackend> {
        &self.local
    }

    fn known(&self, host: &HostId) -> bool {
        self.hosts.read().unwrap().contains_key(host) || self.dark.lock().unwrap().contains(host)
    }

    /// The host and the host backend's own id, for a remote session's id.
    fn split(&self, id: &SessionId) -> Option<(HostId, SessionId)> {
        let (h, rest) = id.0.split_once(SEP)?;
        let host = HostId::from(h);
        self.known(&host)
            .then(|| (host, SessionId(rest.to_string())))
    }

    fn backend(&self, host: &HostId) -> Result<Arc<dyn SessionBackend>> {
        self.hosts
            .read()
            .unwrap()
            .get(host)
            .cloned()
            .ok_or_else(|| CoreError::Backend(format!("worker host {host} is not connected")))
    }

    fn route(&self, id: &SessionId) -> Result<(Arc<dyn SessionBackend>, SessionId)> {
        match self.split(id) {
            Some((host, inner)) => Ok((self.backend(&host)?, inner)),
            None => Ok((self.local.clone(), id.clone())),
        }
    }
}

fn outer(host: &HostId, mut info: SessionInfo) -> SessionInfo {
    info.id = SessionId(format!("{host}{SEP}{}", info.id.0));
    info
}

#[async_trait]
impl SessionBackend for RoutedSessions {
    /// The local backend's name, so sessions recorded before routing still
    /// match.
    fn name(&self) -> &'static str {
        self.local.name()
    }

    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        match &spec.host {
            None => self.local.create(spec).await,
            Some(host) => {
                if host.as_str().contains(SEP) {
                    return Err(CoreError::Invalid(format!("worker host id {host}")));
                }
                let info = self.backend(host)?.create(spec).await?;
                Ok(outer(host, info))
            }
        }
    }

    async fn attach(&self, id: &SessionId) -> Result<Box<dyn OutputStream>> {
        let (b, inner) = self.route(id)?;
        b.attach(&inner).await
    }

    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        let (b, inner) = self.route(id)?;
        b.input(&inner, bytes).await
    }

    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        let (b, inner) = self.route(id)?;
        b.resize(&inner, size).await
    }

    async fn snapshot(&self, id: &SessionId) -> Result<Snapshot> {
        let (b, inner) = self.route(id)?;
        b.snapshot(&inner).await
    }

    async fn kill(&self, id: &SessionId) -> Result<()> {
        let (b, inner) = self.route(id)?;
        b.kill(&inner).await
    }

    fn unknown(&self, id: &SessionId) -> bool {
        match self.split(id) {
            Some((host, inner)) => {
                self.dark.lock().unwrap().contains(&host)
                    || self
                        .hosts
                        .read()
                        .unwrap()
                        .get(&host)
                        .is_some_and(|b| b.unknown(&inner))
            }
            None => self.local.unknown(id),
        }
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        let mut all = self.local.list().await?;
        let hosts: Vec<_> = self
            .hosts
            .read()
            .unwrap()
            .iter()
            .map(|(h, b)| (h.clone(), b.clone()))
            .collect();
        for (host, b) in hosts {
            match b.list().await {
                Ok(list) => {
                    let list: Vec<_> = list.into_iter().map(|i| outer(&host, i)).collect();
                    self.last.lock().unwrap().insert(host.clone(), list.clone());
                    self.dark.lock().unwrap().remove(&host);
                    all.extend(list);
                }
                Err(e) => {
                    tracing::warn!(%host, error = %e, "worker host unreachable; its sessions are unknown, not ended");
                    self.dark.lock().unwrap().insert(host.clone());
                    if let Some(list) = self.last.lock().unwrap().get(&host) {
                        all.extend(list.iter().cloned());
                    }
                }
            }
        }
        // A host that is not served right now (its link is down) still has
        // its sessions; report them as last seen.
        let served: BTreeSet<HostId> = self.hosts.read().unwrap().keys().cloned().collect();
        let dark: Vec<HostId> = self.dark.lock().unwrap().iter().cloned().collect();
        for host in dark.into_iter().filter(|h| !served.contains(h)) {
            if let Some(list) = self.last.lock().unwrap().get(&host) {
                all.extend(list.iter().cloned());
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use quark_core::fake::FakeSessions;

    use super::*;

    fn spec(name: &str, host: Option<&str>) -> SessionSpec {
        SessionSpec {
            task: Some(quark_core::TaskId::from(name)),
            name: name.into(),
            cwd: "/".into(),
            argv: vec!["sh".into()],
            env: Default::default(),
            size: TermSize::default(),
            host: host.map(HostId::from),
        }
    }

    #[tokio::test]
    async fn specs_go_to_their_host_and_ids_route_back() {
        let local = Arc::new(FakeSessions::new());
        let remote = Arc::new(FakeSessions::new());
        let r = RoutedSessions::new(local.clone());
        r.set_host(HostId::from("m1"), remote.clone());

        let a = r.create(&spec("a", None)).await.unwrap();
        let b = r.create(&spec("b", Some("m1"))).await.unwrap();
        assert!(!a.id.0.contains(SEP));
        assert!(b.id.0.starts_with("m1~"));
        assert_eq!(local.list().await.unwrap().len(), 1);
        assert_eq!(remote.list().await.unwrap().len(), 1);

        r.input(&b.id, b"hi").await.unwrap();
        r.kill(&b.id).await.unwrap();
        assert!(remote.list().await.unwrap().iter().all(|s| !s.alive));
        let ids: Vec<_> = r.list().await.unwrap().into_iter().map(|s| s.id).collect();
        assert!(ids.contains(&a.id) && ids.contains(&b.id));
    }

    #[tokio::test]
    async fn an_unreachable_host_keeps_its_sessions_and_says_unknown() {
        let remote = Arc::new(FakeSessions::new());
        let r = RoutedSessions::new(Arc::new(FakeSessions::new()));
        let m1 = HostId::from("m1");
        r.set_host(m1.clone(), remote.clone());
        let b = r.create(&spec("b", Some("m1"))).await.unwrap();
        assert_eq!(r.list().await.unwrap().len(), 1);
        assert!(!r.unknown(&b.id));

        remote.fail_list(true);
        let after = r.list().await.unwrap();
        assert_eq!(after.iter().map(|s| &s.id).collect::<Vec<_>>(), [&b.id]);
        assert!(r.unknown(&b.id));

        remote.fail_list(false);
        r.list().await.unwrap();
        assert!(!r.unknown(&b.id));

        r.unset_host(&m1);
        assert!(r.unknown(&b.id));
        // Its sessions are still listed while it is away.
        assert!(r.list().await.unwrap().iter().any(|s| s.id == b.id));
        assert!(r.snapshot(&b.id).await.is_err());
    }

    #[tokio::test]
    async fn a_host_expected_at_start_is_unknown_until_connected() {
        let r = RoutedSessions::new(Arc::new(FakeSessions::new()));
        r.expect_host(HostId::from("m1"));
        let id = SessionId("m1~t1".into());
        assert!(r.unknown(&id));
        assert!(r.list().await.unwrap().is_empty());
        // An id that only looks remote stays local.
        assert!(!r.unknown(&SessionId("other~x".into())));
    }
}
