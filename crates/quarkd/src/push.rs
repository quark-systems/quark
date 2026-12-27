//! Notifications on the owner's iPhone and iPad (`docs/engine/push.md`).
//!
//! What the away policy says to tell the person now also goes to their
//! devices: through Quark Cloud from a runtime of its, else straight to Apple
//! when this quarkd has a push key ([`crate::own_push`]). Each notification is
//! sealed here to one device's key, so nobody on the way can read it. An
//! answered decision takes its notification away again.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeS, Serializable};
use quark_apns::{Kind, Message, Sent, MAX_SEALED};
use quark_core::ProjectId;
use quark_systems::{AwayOccasion, Decision, DecisionState, Event, EventType, Notice, NoticeKind};
use quark_triggers::{Occasion, Reach};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use crate::api::AppState;
use crate::remote_core::Core;

/// Binds what is sealed to this use of the key; the app says the same.
const INFO: &[u8] = b"quark push v1";

/// Buttons a notification can carry.
const MAX_OPTIONS: usize = 4;
/// A longer option doesn't fit a button: that question is answered in the app.
const MAX_OPTION: usize = 120;
const MAX_TITLE: usize = 120;
const MAX_BODY: usize = 600;

/// How long a list of devices is good for.
const DEVICES_FOR: Duration = Duration::from_secs(60);
const RETRY_AFTER: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(60),
];

/// One of the person's devices.
#[derive(Clone, Deserialize)]
pub struct Device {
    pub id: String,
    /// X25519, base64url.
    pub public_key: String,
}

/// How sealed notifications get to Apple.
#[async_trait]
pub trait Carrier: Send + Sync + 'static {
    /// The devices to seal for.
    async fn devices(&self) -> anyhow::Result<Vec<Device>>;
    /// Sends them, and says what became of each, in order.
    async fn push(&self, messages: &[Message]) -> anyhow::Result<Vec<Sent>>;
}

/// Through Quark Cloud, which knows the owner's devices.
#[async_trait]
impl Carrier for Core {
    async fn devices(&self) -> anyhow::Result<Vec<Device>> {
        Core::devices(self).await
    }
    async fn push(&self, messages: &[Message]) -> anyhow::Result<Vec<Sent>> {
        Core::push(self, messages).await
    }
}

/// What the phone opens. Every field but `about` is optional there.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Note {
    /// `decision`, `worker`, `digest`, or `clear`: take away the notifications
    /// about `id`.
    pub about: &'static str,
    /// The decision's or the worker's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub project: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// Answers to offer, the recommended one first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The first option is the one recommended.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
    /// The worker failed, and can be started again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

/// A note and how to send it.
#[derive(Debug, Clone, PartialEq)]
struct Out {
    note: Note,
    kind: Kind,
    collapse: String,
}

/// At most `max` characters.
fn cut(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let short: String = s.chars().take(max - 1).collect();
    format!("{}…", short.trim_end())
}

fn decision(d: &Decision, project: &str) -> Out {
    let b = &d.brief;
    let mut options: Vec<String> = b.options.iter().map(|o| o.label.clone()).collect();
    let first = b
        .recommended
        .as_ref()
        .and_then(|r| options.iter().position(|o| o == r));
    if let Some(i) = first {
        let o = options.remove(i);
        options.insert(0, o);
    }
    // A cut answer is another answer: offer all of them whole, or none.
    let fits =
        options.len() <= MAX_OPTIONS && options.iter().all(|o| o.chars().count() <= MAX_OPTION);
    if !fits {
        options.clear();
    }
    Out {
        note: Note {
            about: "decision",
            id: Some(d.id.clone()),
            project: d.project_id.clone(),
            title: cut(project, MAX_TITLE),
            body: cut(&d.question, MAX_BODY),
            recommended: first.is_some() && !options.is_empty(),
            options,
            failed: false,
        },
        kind: Kind::Urgent,
        collapse: collapse(&d.id),
    }
}

fn cleared(d: &Decision) -> Out {
    Out {
        note: Note {
            about: "clear",
            id: Some(d.id.clone()),
            project: d.project_id.clone(),
            title: String::new(),
            body: String::new(),
            options: Vec::new(),
            recommended: false,
            failed: false,
        },
        kind: Kind::Background,
        // The question's own: a phone that was off never shows a question
        // that is already settled.
        collapse: collapse(&d.id),
    }
}

/// `None` for what another event already tells: a question is its decision.
fn notice(n: &Notice, project: &str) -> Option<Out> {
    let (about, kind) = match (n.kind, n.occasion) {
        (NoticeKind::Now, Some(AwayOccasion::Decision)) => return None,
        (NoticeKind::Now, Some(AwayOccasion::Done)) => ("worker", Kind::Quiet),
        (NoticeKind::Now, _) => ("worker", Kind::Normal),
        (NoticeKind::Digest, _) => ("digest", Kind::Quiet),
        // They are back, and read it where they came back to.
        (NoticeKind::Return, _) => return None,
    };
    let body = match n.items.as_slice() {
        [] => n.text.clone(),
        items => {
            let lines: Vec<&str> = items.iter().map(|i| i.summary.as_str()).collect();
            lines.join("\n")
        }
    };
    let id = n.task_id.clone();
    let what = id.clone().unwrap_or_else(|| n.project_id.clone());
    Some(Out {
        note: Note {
            about,
            failed: id.is_some() && n.occasion == Some(AwayOccasion::Failed),
            id,
            project: n.project_id.clone(),
            title: cut(project, MAX_TITLE),
            body: cut(&body, MAX_BODY),
            options: Vec::new(),
            recommended: false,
        },
        kind,
        collapse: collapse(&what),
    })
}

/// Apple takes 64 bytes, and whoever passes it on sees it: a hash, so it
/// says nothing.
fn collapse(id: &str) -> String {
    use sha2::{Digest, Sha256};
    B64.encode(&Sha256::digest(id.as_bytes())[..16])
}

/// Seals `note` to a device: the sender's one-time key, then the ciphertext.
/// `None` for a key that is none.
fn seal(note: &Note, public_key: &str) -> Option<String> {
    let key = B64.decode(public_key).ok()?;
    let key = <X25519HkdfSha256 as Kem>::PublicKey::from_bytes(&key).ok()?;
    let plain = serde_json::to_vec(note).ok()?;
    let (one_time, sealed) =
        hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeS::Base,
            &key,
            INFO,
            &plain,
            b"",
        )
        .ok()?;
    let mut all = one_time.to_bytes().to_vec();
    all.extend(sealed);
    Some(B64.encode(all))
}

/// `note` for one device, shortened until it fits.
fn sealed_to(out: &Out, d: &Device) -> Option<Message> {
    let mut note = out.note.clone();
    let mut sealed = seal(&note, &d.public_key)?;
    if sealed.len() > MAX_SEALED {
        // Text outside Latin takes up to four bytes a character.
        note.body = cut(&note.body, MAX_BODY / 4);
        note.options.clear();
        note.recommended = false;
        sealed = seal(&note, &d.public_key)?;
    }
    (sealed.len() <= MAX_SEALED).then(|| Message {
        device: d.id.clone(),
        sealed,
        collapse: Some(out.collapse.clone()),
        kind: out.kind,
    })
}

/// Which decisions were sent, and as what: a decision is announced again when
/// it asks something else, not whenever its record changes.
#[derive(Default)]
struct Told(HashMap<String, u64>);

impl Told {
    /// Those open when quarkd started: the one before it may have sent them.
    fn before(open: &[Decision]) -> Self {
        let mut told = Told::default();
        for d in open {
            told.is_new(d);
        }
        told
    }

    fn is_new(&mut self, d: &Decision) -> bool {
        let mut h = DefaultHasher::new();
        d.question.hash(&mut h);
        for o in &d.brief.options {
            o.label.hash(&mut h);
        }
        self.0.insert(d.id.clone(), h.finish()) != Some(h.finish())
    }

    /// Whether a notification about it may still show. Apple holds back
    /// silent ones an app gets too many of, so only these are cleared.
    fn settled(&mut self, id: &str) -> bool {
        self.0.remove(id).is_some()
    }
}

/// What `ev` tells the person's devices.
async fn out(state: &AppState, told: &mut Told, ev: Event) -> Option<Out> {
    match ev.event_type {
        EventType::DecisionOpened => {
            let d: Decision = serde_json::from_value(ev.payload).ok()?;
            if d.state != DecisionState::Open {
                return None;
            }
            let reach = match &state.triggers {
                Some(engine) => {
                    let project = ProjectId::new(d.project_id.clone());
                    engine.route(&project, Occasion::Decision).await.user
                }
                None => Reach::Notify,
            };
            if reach != Reach::Notify || !told.is_new(&d) {
                return None;
            }
            Some(decision(&d, &project_name(state, &d.project_id).await?))
        }
        EventType::DecisionAnswered => {
            let d: Decision = serde_json::from_value(ev.payload).ok()?;
            told.settled(&d.id).then(|| cleared(&d))
        }
        EventType::NoticePosted => {
            let n: Notice = serde_json::from_value(ev.payload).ok()?;
            notice(&n, &project_name(state, &n.project_id).await?)
        }
        _ => None,
    }
}

async fn project_name(state: &AppState, id: &str) -> Option<String> {
    let (store, id) = (state.store.clone(), id.to_string());
    tokio::task::spawn_blocking(move || store.get_project(&id))
        .await
        .ok()?
        .ok()
        .map(|p| p.name)
}

/// Sends the person's devices what happens from now on.
pub fn spawn(state: AppState, carrier: Arc<dyn Carrier>) -> tokio::task::JoinHandle<()> {
    // Sending waits on the network; the stream doesn't wait for it.
    let (tx, mut rx) = mpsc::channel::<Out>(256);
    let open = state.store.list_decisions(Some(DecisionState::Open));
    let mut events = state.store.subscribe();
    let mut told = Told::before(&open.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the open decisions can't be read");
        Vec::new()
    }));
    tokio::spawn(async move {
        let read = async {
            loop {
                match events.recv().await {
                    Ok(ev) => {
                        if let Some(o) = out(&state, &mut told, ev).await {
                            if tx.try_send(o).is_err() {
                                tracing::warn!("too many notifications wait; one is dropped");
                            }
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        tracing::warn!(missed = n, "events went by without a notification")
                    }
                    Err(RecvError::Closed) => return,
                }
            }
        };
        let send = async {
            let mut devices: Option<(tokio::time::Instant, Vec<Device>)> = None;
            while let Some(o) = rx.recv().await {
                if devices
                    .as_ref()
                    .is_none_or(|(at, _)| at.elapsed() > DEVICES_FOR)
                {
                    // An old list is better than none.
                    if let Some(d) = read_devices(&*carrier).await {
                        devices = Some((tokio::time::Instant::now(), d));
                    }
                }
                let Some((_, to)) = &devices else { continue };
                let messages: Vec<Message> = to.iter().filter_map(|d| sealed_to(&o, d)).collect();
                if deliver(&*carrier, messages).await {
                    devices = None;
                }
            }
        };
        tokio::select! {
            () = read => {}
            () = send => {}
        }
    })
}

/// The devices, asked for again while they can't be read.
async fn read_devices(carrier: &dyn Carrier) -> Option<Vec<Device>> {
    let mut waits = RETRY_AFTER.iter();
    loop {
        match carrier.devices().await {
            Ok(d) => return Some(d),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "the devices to notify can't be read")
            }
        }
        tokio::time::sleep(*waits.next()?).await;
    }
}

/// Sends them, again those that failed. Whether a device is gone.
async fn deliver(carrier: &dyn Carrier, mut messages: Vec<Message>) -> bool {
    let mut gone = false;
    let mut waits = RETRY_AFTER.iter();
    while !messages.is_empty() {
        match carrier.push(&messages).await {
            Ok(results) => {
                gone |= results.contains(&Sent::Gone);
                let mut r = results.into_iter();
                messages.retain(|_| r.next() == Some(Sent::Failed));
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "no notifications were taken")
            }
        }
        match waits.next() {
            Some(w) if !messages.is_empty() => tokio::time::sleep(*w).await,
            _ => break,
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use hpke::OpModeR;
    use quark_systems::{DecisionBrief, DecisionOption, NoticeItem};

    fn asked(labels: &[&str], recommended: Option<&str>) -> Decision {
        Decision {
            id: "dec_1".into(),
            number: 1,
            project_id: "prj_1".into(),
            task_id: None,
            question: "Ship it today?".into(),
            state: DecisionState::Open,
            brief: DecisionBrief {
                options: labels
                    .iter()
                    .map(|l| DecisionOption {
                        label: l.to_string(),
                        consequence: None,
                    })
                    .collect(),
                recommended: recommended.map(str::to_string),
                ..DecisionBrief::default()
            },
            answer: None,
            answered_by: None,
            answered_via: None,
            answer_why: None,
            opened_at: String::new(),
            answered_at: None,
            outcome: None,
            acted_at: None,
            rule_id: None,
            made_rule_id: None,
            bead_id: None,
        }
    }

    fn told(occasion: AwayOccasion, text: &str) -> Notice {
        Notice {
            project_id: "prj_1".into(),
            kind: NoticeKind::Now,
            text: text.into(),
            task_id: Some("tsk_1".into()),
            worker: None,
            occasion: Some(occasion),
            items: Vec::new(),
        }
    }

    fn opened(sealed: &str, secret: &<X25519HkdfSha256 as Kem>::PrivateKey) -> serde_json::Value {
        let all = B64.decode(sealed).unwrap();
        let one_time = <X25519HkdfSha256 as Kem>::EncappedKey::from_bytes(&all[..32]).unwrap();
        let plain = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeR::Base,
            secret,
            &one_time,
            INFO,
            &all[32..],
            b"",
        )
        .unwrap();
        serde_json::from_slice(&plain).unwrap()
    }

    fn device() -> (Device, <X25519HkdfSha256 as Kem>::PrivateKey) {
        let (secret, public) = X25519HkdfSha256::gen_keypair();
        let d = Device {
            id: "dev_1".into(),
            public_key: B64.encode(public.to_bytes()),
        };
        (d, secret)
    }

    #[test]
    fn a_decision_reaches_only_its_device_with_the_recommended_answer_first() {
        let o = decision(&asked(&["Wait", "Ship"], Some("Ship")), "Orchard");
        let (d, secret) = device();
        let m = sealed_to(&o, &d).unwrap();
        assert_eq!(m.kind, Kind::Urgent);
        assert!(!m.collapse.unwrap().contains("dec_1"));
        let v = opened(&m.sealed, &secret);
        assert_eq!(v["about"], "decision");
        assert_eq!(v["title"], "Orchard");
        assert_eq!(v["body"], "Ship it today?");
        assert_eq!(v["options"], serde_json::json!(["Ship", "Wait"]));
        assert_eq!(v["recommended"], true);
    }

    #[test]
    fn answers_that_dont_fit_are_left_to_the_app() {
        let long = "x".repeat(MAX_OPTION + 1);
        assert!(decision(&asked(&["Yes", &long], None), "O")
            .note
            .options
            .is_empty());
        let five = asked(&["1", "2", "3", "4", "5"], Some("5"));
        let o = decision(&five, "O");
        assert!(o.note.options.is_empty() && !o.note.recommended);
    }

    #[test]
    fn the_longest_text_still_fits() {
        let mut d = asked(&["a", "b", "c", "d"], None);
        d.question = "🦊".repeat(5000);
        for o in &mut d.brief.options {
            o.label = "🦊".repeat(MAX_OPTION);
        }
        let (to, secret) = device();
        let m = sealed_to(&decision(&d, &"🦊".repeat(500)), &to).unwrap();
        assert!(m.sealed.len() <= MAX_SEALED);
        assert!(opened(&m.sealed, &secret)["options"].is_null());
    }

    #[test]
    fn a_wrong_device_key_gets_nothing() {
        let d = Device {
            id: "dev_1".into(),
            public_key: "AAAA".into(),
        };
        assert!(sealed_to(&decision(&asked(&[], None), "O"), &d).is_none());
    }

    #[test]
    fn a_decision_is_told_once_until_it_asks_something_else() {
        let mut t = Told::default();
        let mut d = asked(&["Yes"], None);
        assert!(t.is_new(&d));
        d.bead_id = Some("b-1".into());
        assert!(!t.is_new(&d));
        d.question = "Ship it tomorrow?".into();
        assert!(t.is_new(&d));
        assert!(t.settled(&d.id));
        assert!(!t.settled(&d.id));
        assert!(t.is_new(&d));
    }

    #[test]
    fn notices_are_as_loud_as_what_happened() {
        assert!(notice(&told(AwayOccasion::Decision, "t: asks"), "O").is_none());
        let done = notice(&told(AwayOccasion::Done, "t: done"), "O").unwrap();
        assert_eq!((done.kind, done.note.failed), (Kind::Quiet, false));
        let failed = notice(&told(AwayOccasion::Failed, "t: failed"), "O").unwrap();
        assert_eq!((failed.kind, failed.note.failed), (Kind::Normal, true));
        let mut digest = told(AwayOccasion::Done, "2 updates since the last digest");
        digest.kind = NoticeKind::Digest;
        digest.task_id = None;
        digest.items = ["a: done", "b: done"]
            .map(|s| NoticeItem {
                occasion: AwayOccasion::Done,
                summary: s.into(),
                task_id: None,
                worker: None,
                at: String::new(),
            })
            .to_vec();
        let o = notice(&digest, "O").unwrap();
        assert_eq!(o.note.body, "a: done\nb: done");
        digest.kind = NoticeKind::Return;
        assert!(notice(&digest, "O").is_none());
    }

    #[test]
    fn an_answered_decision_is_taken_away_silently() {
        let d = asked(&[], None);
        let o = cleared(&d);
        assert_eq!((o.kind, o.note.about), (Kind::Background, "clear"));
        assert_eq!(o.collapse, decision(&d, "O").collapse);
    }
}
