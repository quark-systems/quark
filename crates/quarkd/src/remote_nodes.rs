//! A core's cloud nodes dial in (`docs/engine/remote-nodes.md`).
//!
//! Nodes sit on a private subnet with no carrier quarkd can start, so each
//! node's `quark-relay dial` connects to the core's node listener and knocks
//! (`quark_relay::dial`). The [`Gate`] admits a knock in one of two ways:
//!
//! - **A node token** the core minted earlier: signed with the core's key,
//!   audience this data plane, kind `node`, and bound to the knocking
//!   instance, which must also pass the instance checks below.
//! - **A one-time nonce** from [`Enrolments`], issued for one machine just
//!   before the backend launched or started it and written into its user
//!   data. The instance must carry that machine's `Name` tag and this data
//!   plane's tag, and its private address must be the connection's peer.
//!
//! An admitted node gets a fresh node token and its connection becomes the
//! machine's relay link, waiting in [`DialIns`] for the worker host to take
//! it. The core pushes a renewed token every [`RENEW_EVERY`].

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use quark_auth::{Issuer, Jwks, TokenKind, Verifier};
use quark_backends::ec2::{Ec2, Instance};
use quark_backends::{Enrol, MachineState};
use quark_relay::dial::{read_line, write_line, Answer, Knock};
use quark_relay::Link;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream};

/// How long a node token lives.
pub const NODE_TOKEN_TTL: Duration = Duration::from_secs(3600);
/// How often a linked node gets a fresh token.
pub const RENEW_EVERY: Duration = Duration::from_secs(30 * 60);
/// How long an unspent nonce stays good: a launch or start plus boot.
pub const NONCE_TTL: Duration = Duration::from_secs(3600);
/// How long after its node token expired a node may still re-enter with
/// it, if the instance checks pass as for a nonce: a node that slept or
/// lost its core for longer than the token lives keeps its sessions.
pub const EXPIRED_TOKEN_GRACE: Duration = Duration::from_secs(14 * 24 * 3600);

// ---- nonces --------------------------------------------------------------

/// One-time nonces, kept by hash in `<home>/remote/enrolments.json` so a
/// core that restarts while a node boots still knows it.
pub struct Enrolments {
    path: PathBuf,
    /// sha256(nonce) hex → (machine, issued at unix seconds).
    entries: Mutex<BTreeMap<String, (String, i64)>>,
}

fn hash(nonce: &str) -> String {
    Sha256::digest(nonce.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

impl Enrolments {
    pub fn open(home: &Path) -> anyhow::Result<Self> {
        let path = home.join("remote").join("enrolments.json");
        let entries = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).context("reading enrolments.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).context("reading enrolments.json"),
        };
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    fn save(&self, entries: &BTreeMap<String, (String, i64)>) -> std::io::Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(entries)?)?;
        std::fs::rename(tmp, &self.path)
    }

    fn live(entries: &mut BTreeMap<String, (String, i64)>) {
        let oldest = now() - NONCE_TTL.as_secs() as i64;
        entries.retain(|_, (_, at)| *at >= oldest);
    }

    /// The machine an unspent nonce was issued for.
    pub fn peek(&self, nonce: &str) -> Option<String> {
        let mut e = self.entries.lock().unwrap();
        Self::live(&mut e);
        e.get(&hash(nonce)).map(|(m, _)| m.clone())
    }

    /// Drop every outstanding nonce for `machine`: it got in another way.
    pub fn forget(&self, machine: &str) {
        let mut e = self.entries.lock().unwrap();
        let before = e.len();
        e.retain(|_, (m, _)| m != machine);
        if e.len() != before {
            if let Err(err) = self.save(&e) {
                tracing::warn!(error = %err, "could not drop a node nonce");
            }
        }
    }

    /// Spend a nonce.
    pub fn redeem(&self, nonce: &str) -> Option<String> {
        let mut e = self.entries.lock().unwrap();
        Self::live(&mut e);
        let m = e.remove(&hash(nonce)).map(|(m, _)| m);
        if m.is_some() {
            if let Err(err) = self.save(&e) {
                tracing::warn!(error = %err, "could not record a spent node nonce");
            }
        }
        m
    }
}

#[async_trait]
impl Enrol for Enrolments {
    async fn nonce(&self, machine: &str) -> quark_core::Result<String> {
        let nonce = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let mut e = self.entries.lock().unwrap();
        Self::live(&mut e);
        // One outstanding nonce per machine: a newer launch spends the old.
        e.retain(|_, (m, _)| m != machine);
        e.insert(hash(&nonce), (machine.to_string(), now()));
        self.save(&e).map_err(|err| {
            quark_core::CoreError::Backend(format!("recording a node nonce: {err}"))
        })?;
        Ok(nonce)
    }
}

// ---- what a knocking instance is ----------------------------------------

/// Looks an instance up by id, to check a nonce knock against.
#[async_trait]
pub trait Instances: Send + Sync {
    async fn instance(&self, id: &str) -> quark_core::Result<Option<Instance>>;

    /// Whether a knock must come from the instance's private address. A
    /// Quark Cluster's worker hosts reach the core only through its gateway,
    /// which connects on the core's loopback ([`crate::cluster_machines`]),
    /// so there is no address to check: the nonce or token is the check.
    fn checks_address(&self) -> bool {
        true
    }
}

#[async_trait]
impl Instances for Ec2 {
    async fn instance(&self, id: &str) -> quark_core::Result<Option<Instance>> {
        Ec2::instance(self, id).await
    }
}

// ---- links waiting for their worker host ---------------------------------

/// Each machine's latest dial-in link, until its worker host takes it.
#[derive(Default)]
pub struct DialIns {
    slots: Mutex<HashMap<String, Arc<Link>>>,
    notify: tokio::sync::Notify,
}

impl DialIns {
    /// `machine`'s new link; one still waiting from before is closed.
    pub fn put(&self, machine: &str, link: Arc<Link>) {
        if let Some(old) = self.slots.lock().unwrap().insert(machine.into(), link) {
            old.close();
        }
        self.notify.notify_waiters();
    }

    fn take(&self, machine: &str) -> Option<Arc<Link>> {
        let mut s = self.slots.lock().unwrap();
        match s.remove(machine) {
            Some(l) if !l.is_closed() => Some(l),
            _ => None,
        }
    }

    /// Wait up to `wait` for `machine` to dial in.
    pub async fn wait(&self, machine: &str, wait: Duration) -> Option<Arc<Link>> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(l) = self.take(machine) {
                return Some(l);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    /// Close and drop `machine`'s waiting link, as its machine goes to sleep.
    pub fn clear(&self, machine: &str) {
        if let Some(l) = self.slots.lock().unwrap().remove(machine) {
            l.close();
        }
    }

    /// Machines with a link waiting.
    pub fn waiting(&self) -> usize {
        self.slots.lock().unwrap().len()
    }
}

// ---- the gate ------------------------------------------------------------

/// Admits knocking nodes and turns their connections into relay links.
pub struct Gate {
    issuer: Issuer,
    verifier: Verifier,
    data_plane: String,
    enrolments: Arc<Enrolments>,
    instances: Arc<dyn Instances>,
    dial_ins: Arc<DialIns>,
    /// quarkd's loopback address, which workers reach through each link.
    upstream: SocketAddr,
}

impl Gate {
    pub fn new(
        issuer: Issuer,
        data_plane: &str,
        enrolments: Arc<Enrolments>,
        instances: Arc<dyn Instances>,
        dial_ins: Arc<DialIns>,
        upstream: SocketAddr,
    ) -> Self {
        let verifier = Verifier {
            issuer: issuer.iss().to_string(),
            audience: data_plane.to_string(),
            kind: TokenKind::Node,
            jwks: Jwks::of(&[issuer.key()]),
        };
        Self {
            issuer,
            verifier,
            data_plane: data_plane.to_string(),
            enrolments,
            instances,
            dial_ins,
            upstream,
        }
    }

    /// Accept knocks on `listener` for good.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let gate = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = gate.handle(stream, peer).await {
                            tracing::warn!(peer = %peer, error = %format!("{e:#}"), "node knock failed");
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "node listener");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn handle(&self, stream: TcpStream, peer: SocketAddr) -> anyhow::Result<()> {
        stream.set_nodelay(true)?;
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        let knock: Knock = read_line(&mut r).await.context("reading the knock")?;
        let machine = match self.admit(&knock, peer.ip()).await {
            Ok(m) => m,
            Err(why) => {
                tracing::warn!(peer = %peer, instance = %knock.instance, why = %why, "node refused");
                let _ = write_line(&mut w, &Answer::refuse(why)).await;
                return Ok(());
            }
        };
        let token = self.mint(&machine, &knock.instance)?;
        write_line(&mut w, &Answer::welcome(token)).await?;
        let link = Link::over(r, w, self.upstream, None, Vec::new())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        tracing::info!(machine = %machine, instance = %knock.instance, relay = link.version(), "node dialled in");
        self.spawn_renewals(machine.clone(), knock.instance.clone(), link.clone());
        self.dial_ins.put(&machine, link);
        Ok(())
    }

    fn mint(&self, machine: &str, instance: &str) -> anyhow::Result<String> {
        Ok(self.issuer.node(
            machine,
            &self.data_plane,
            instance,
            None,
            NODE_TOKEN_TTL,
            OffsetDateTime::now_utc(),
        )?)
    }

    fn spawn_renewals(&self, machine: String, instance: String, link: Arc<Link>) {
        let issuer = self.issuer.clone();
        let dp = self.data_plane.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = link.closed() => return,
                    _ = tokio::time::sleep(RENEW_EVERY) => {}
                }
                let t = issuer.node(
                    &machine,
                    &dp,
                    &instance,
                    None,
                    NODE_TOKEN_TTL,
                    OffsetDateTime::now_utc(),
                );
                match t {
                    Ok(t) if link.send_token(&t).is_ok() => {}
                    Ok(_) => return,
                    Err(e) => {
                        tracing::warn!(machine = %machine, error = %e, "could not renew a node token")
                    }
                }
            }
        });
    }

    /// The machine a knock is from, or why it is refused.
    async fn admit(&self, knock: &Knock, peer: IpAddr) -> Result<String, String> {
        if knock.protocol != quark_relay::frame::PROTOCOL {
            return Err(format!(
                "relay protocol {} (the core speaks {})",
                knock.protocol,
                quark_relay::frame::PROTOCOL
            ));
        }
        let now = OffsetDateTime::now_utc();
        if let Some(token) = &knock.token {
            match self.verifier.verify(token, now) {
                Ok(c) => {
                    if c.instance.as_deref() != Some(knock.instance.as_str()) {
                        return Err("the node token is for another instance".into());
                    }
                    // Workers on the node can read its token; checking the
                    // address makes a copy useless anywhere else.
                    self.check_instance(&knock.instance, &c.sub, peer).await?;
                    // A wake wrote a nonce the node did not need; it must
                    // not stay usable from the node.
                    self.enrolments.forget(&c.sub);
                    return Ok(c.sub);
                }
                Err(quark_auth::AuthError::Expired) => {
                    // Asleep or cut off longer than a token lives: let it
                    // back in on the instance checks a nonce gets.
                    let c = self
                        .verifier
                        .verify_expired_within(token, now, EXPIRED_TOKEN_GRACE)
                        .map_err(|e| format!("node token: {e}"))?;
                    if c.instance.as_deref() != Some(knock.instance.as_str()) {
                        return Err("the node token is for another instance".into());
                    }
                    self.check_instance(&knock.instance, &c.sub, peer).await?;
                    self.enrolments.forget(&c.sub);
                    return Ok(c.sub);
                }
                Err(e) => return Err(format!("node token: {e}")),
            }
        }
        let nonce = knock.nonce.as_deref().ok_or("neither token nor nonce")?;
        let machine = self
            .enrolments
            .peek(nonce)
            .ok_or("unknown or spent nonce")?;
        self.check_instance(&knock.instance, &machine, peer).await?;
        self.enrolments
            .redeem(nonce)
            .ok_or_else(|| "the nonce was spent meanwhile".to_string())
    }

    /// The knocking instance is `machine` in this data plane, up, and the
    /// connection comes from its private address.
    async fn check_instance(&self, id: &str, machine: &str, peer: IpAddr) -> Result<(), String> {
        let i = self
            .instances
            .instance(id)
            .await
            .map_err(|e| format!("looking the instance up: {e}"))?
            .ok_or("no such instance")?;
        if i.name != machine || i.data_plane != self.data_plane {
            return Err("the instance is another machine".into());
        }
        if !matches!(i.state, MachineState::Running | MachineState::Starting) {
            return Err(format!("the instance is {:?}", i.state));
        }
        let ip = peer.to_canonical().to_string();
        if self.instances.checks_address() && i.private_ip.as_deref() != Some(ip.as_str()) {
            return Err("the knock did not come from the instance's address".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use quark_auth::KeyPair;
    use quark_relay::frame::PROTOCOL;
    use quark_runtime::Cmd;

    use super::*;

    struct OneInstance(Instance);

    #[async_trait]
    impl Instances for OneInstance {
        async fn instance(&self, id: &str) -> quark_core::Result<Option<Instance>> {
            Ok((id == self.0.id).then(|| self.0.clone()))
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        enrolments: Arc<Enrolments>,
        dial_ins: Arc<DialIns>,
        addr: SocketAddr,
        issuer: Issuer,
    }

    async fn fixture(ip: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let enrolments = Arc::new(Enrolments::open(dir.path()).unwrap());
        let dial_ins = Arc::new(DialIns::default());
        let issuer = Issuer::new("quark-core:dp1", KeyPair::generate().unwrap());
        let gate = Arc::new(Gate::new(
            issuer.clone(),
            "dp1",
            enrolments.clone(),
            Arc::new(OneInstance(Instance {
                id: "i-0node".into(),
                name: "w1".into(),
                data_plane: "dp1".into(),
                private_ip: Some(ip.into()),
                state: MachineState::Running,
            })),
            dial_ins.clone(),
            "127.0.0.1:9".parse().unwrap(),
        ));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(gate.serve(l));
        Fixture {
            _dir: dir,
            enrolments,
            dial_ins,
            addr,
            issuer,
        }
    }

    /// Knock as a node; on welcome, serve the relay on the connection.
    async fn knock(addr: SocketAddr, k: Knock) -> Answer {
        let s = TcpStream::connect(addr).await.unwrap();
        let (r, mut w) = s.into_split();
        let mut r = BufReader::new(r);
        write_line(&mut w, &k).await.unwrap();
        let a: Answer = read_line(&mut r).await.unwrap();
        if a.ok {
            tokio::spawn(quark_relay::server::serve(r, w, 0));
        }
        a
    }

    fn by_nonce(n: &str) -> Knock {
        Knock {
            protocol: PROTOCOL,
            instance: "i-0node".into(),
            token: None,
            nonce: Some(n.into()),
        }
    }

    #[tokio::test]
    async fn a_nonce_admits_its_machine_once_and_the_link_works() {
        let f = fixture("127.0.0.1").await;
        let n = f.enrolments.nonce("w1").await.unwrap();
        let a = knock(f.addr, by_nonce(&n)).await;
        assert!(a.ok, "{a:?}");
        let link = f.dial_ins.wait("w1", Duration::from_secs(5)).await.unwrap();
        let out = link.exec(&Cmd::new(["echo", "up"])).await.unwrap();
        assert_eq!(out.stdout_str().trim(), "up");

        // The token it got opens the door next time, from the node's own
        // address; the nonce does not.
        let token = a.token.unwrap();
        assert!(!knock(f.addr, by_nonce(&n)).await.ok);
        let again = Knock {
            token: Some(token.clone()),
            nonce: None,
            ..by_nonce("")
        };
        assert!(knock(f.addr, again).await.ok);
        let other = Knock {
            instance: "i-0other".into(),
            token: Some(token),
            nonce: None,
            protocol: PROTOCOL,
        };
        assert!(!knock(f.addr, other).await.ok);
    }

    #[tokio::test]
    async fn a_nonce_from_the_wrong_address_or_machine_is_refused() {
        let f = fixture("10.0.1.5").await;
        let n = f.enrolments.nonce("w1").await.unwrap();
        let a = knock(f.addr, by_nonce(&n)).await;
        assert!(!a.ok);
        assert!(a.error.unwrap().contains("address"));
        // Not spent by the failed knock.
        assert_eq!(f.enrolments.peek(&n).as_deref(), Some("w1"));

        let f = fixture("127.0.0.1").await;
        let n = f.enrolments.nonce("w2").await.unwrap();
        assert!(!knock(f.addr, by_nonce(&n)).await.ok);
    }

    #[tokio::test]
    async fn a_token_from_another_key_or_kind_is_refused() {
        let f = fixture("127.0.0.1").await;
        let stranger = Issuer::new("quark-core:dp1", KeyPair::generate().unwrap());
        let now = OffsetDateTime::now_utc();
        let forged = stranger
            .node("w1", "dp1", "i-0node", None, NODE_TOKEN_TTL, now)
            .unwrap();
        let core = f
            .issuer
            .core("dp1", "https://cp", "org", Duration::from_secs(60), now)
            .unwrap();
        for t in [forged, core] {
            let k = Knock {
                token: Some(t),
                nonce: None,
                ..by_nonce("")
            };
            assert!(!knock(f.addr, k).await.ok);
        }
    }

    #[tokio::test]
    async fn a_token_knock_spends_the_wake_nonce_and_an_expired_token_needs_the_instance() {
        let f = fixture("127.0.0.1").await;
        let long_ago = OffsetDateTime::now_utc() - time::Duration::hours(5);
        let mint = |at| {
            f.issuer
                .node("w1", "dp1", "i-0node", None, NODE_TOKEN_TTL, at)
                .unwrap()
        };
        // A node woken with a nonce that knocks with its live token.
        let n = f.enrolments.nonce("w1").await.unwrap();
        let k = Knock {
            token: Some(mint(OffsetDateTime::now_utc())),
            nonce: None,
            ..by_nonce("")
        };
        assert!(knock(f.addr, k).await.ok);
        assert!(f.enrolments.peek(&n).is_none());

        // An expired token gets in from the instance's own address...
        let k = Knock {
            token: Some(mint(long_ago)),
            nonce: None,
            ..by_nonce("")
        };
        assert!(knock(f.addr, k.clone()).await.ok);
        // ...but not from elsewhere.
        let f2 = fixture("10.0.1.5").await;
        let k2 = Knock {
            token: Some(
                f2.issuer
                    .node("w1", "dp1", "i-0node", None, NODE_TOKEN_TTL, long_ago)
                    .unwrap(),
            ),
            nonce: None,
            ..by_nonce("")
        };
        assert!(!knock(f2.addr, k2).await.ok);
    }

    #[tokio::test]
    async fn nonces_survive_a_restart_and_a_newer_one_replaces_the_old() {
        let dir = tempfile::tempdir().unwrap();
        let e = Enrolments::open(dir.path()).unwrap();
        let first = e.nonce("w1").await.unwrap();
        let second = e.nonce("w1").await.unwrap();
        let e = Enrolments::open(dir.path()).unwrap();
        assert!(e.peek(&first).is_none());
        assert_eq!(e.redeem(&second).as_deref(), Some("w1"));
        assert!(e.redeem(&second).is_none());
    }
}
