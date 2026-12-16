//! Opt-in product telemetry, sent to PostHog.
//!
//! Nothing is sent unless the person chose a [`TelemetryLevel`] above `off`,
//! this build has a key (release builds set `QUARK_POSTHOG_KEY` at compile
//! time; `QUARK_TELEMETRY_KEY` sets one at run time), and neither
//! `DO_NOT_TRACK` nor `QUARK_TELEMETRY` lowers it.
//!
//! Events are built only by the constructors in [`events`], from typed
//! values, so what can leave the machine is fixed in code and listed in
//! `docs/configuration/telemetry.md`. Every event that passes the level check is also
//! appended to `<home>/telemetry/recent.jsonl`, sent or not, so
//! `quarkd telemetry show` prints exactly what left.
//!
//! One process-wide instance: [`init`] once at start, [`capture`] anywhere.
//! Before [`init`] (and in tests) [`capture`] does nothing.

pub mod events;
mod recent;
pub mod scrub;
mod sender;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use quark_systems::{TelemetryEvent, TelemetryLevel, TelemetryLimit, TelemetryStatus};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

pub use events::Event;
pub use recent::read_recent;

/// PostHog's US cloud ingestion host.
pub const DEFAULT_HOST: &str = "https://us.i.posthog.com";

/// How many events wait to be sent before new ones are dropped.
const QUEUE: usize = 2048;

/// Where telemetry goes and what the environment allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// PostHog project key; `None` sends nothing.
    pub key: Option<String>,
    pub host: String,
    /// A ceiling the environment sets, and why.
    pub ceiling: Option<(TelemetryLevel, TelemetryLimit)>,
    /// What this process is, sent as `$lib` (`quarkd`, `quark-cloud`).
    pub lib: String,
    pub version: String,
}

impl Config {
    /// Reads the key, host and ceiling from the environment, falling back
    /// to the key compiled into release builds.
    pub fn from_env(lib: &str, version: &str) -> Self {
        Self::from_vars(
            lib,
            version,
            |k| std::env::var(k).ok(),
            option_env!("QUARK_POSTHOG_KEY"),
        )
    }

    fn from_vars(
        lib: &str,
        version: &str,
        var: impl Fn(&str) -> Option<String>,
        built_in: Option<&str>,
    ) -> Self {
        let nonempty = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let key = nonempty(var("QUARK_TELEMETRY_KEY")).or(nonempty(built_in.map(str::to_owned)));
        let host = nonempty(var("QUARK_TELEMETRY_HOST"))
            .map(|h| h.trim_end_matches('/').to_owned())
            .unwrap_or_else(|| DEFAULT_HOST.to_owned());
        // DO_NOT_TRACK (https://consoledonottrack.com) wins over everything.
        let dnt = nonempty(var("DO_NOT_TRACK")).is_some_and(|v| v != "0" && v != "false");
        let ceiling = if dnt {
            Some((TelemetryLevel::Off, TelemetryLimit::DoNotTrack))
        } else {
            nonempty(var("QUARK_TELEMETRY"))
                .and_then(|v| TelemetryLevel::parse(&v))
                .map(|l| (l, TelemetryLimit::Environment))
        };
        Self {
            key,
            host,
            ceiling,
            lib: lib.to_owned(),
            version: version.to_owned(),
        }
    }
}

/// The level in effect for `chosen`, and why it differs.
pub fn effective(
    config: &Config,
    chosen: TelemetryLevel,
) -> (TelemetryLevel, Option<TelemetryLimit>) {
    effective_in_org(config, chosen, None)
}

/// [`effective`], on a Quark Cloud runtime whose org's policy sets `org`.
pub fn effective_in_org(
    config: &Config,
    chosen: TelemetryLevel,
    org: Option<TelemetryLevel>,
) -> (TelemetryLevel, Option<TelemetryLimit>) {
    let (level, limit) = resolve(config, chosen, org);
    if config.key.is_none() && level > TelemetryLevel::Off {
        return (TelemetryLevel::Off, Some(TelemetryLimit::NoKey));
    }
    (level, limit)
}

/// The level allowed before a missing key is counted, and why it differs
/// from `chosen`.
fn resolve(
    config: &Config,
    chosen: TelemetryLevel,
    org: Option<TelemetryLevel>,
) -> (TelemetryLevel, Option<TelemetryLimit>) {
    match (config.ceiling, org) {
        // QUARK_TELEMETRY sets the level outright, so a deploy needs no
        // stored choice.
        (Some((ceiling, TelemetryLimit::Environment)), _) => {
            (ceiling, Some(TelemetryLimit::Environment))
        }
        // DO_NOT_TRACK is the person's own wish, except on a Quark Cloud
        // runtime: there the image sets it for the tools inside, and the
        // org's policy, which the person agreed to, decides for Quark.
        (Some((ceiling, why)), None) if chosen > ceiling => (ceiling, Some(why)),
        // On Quark Cloud the org's policy, with the member's own choice
        // inside it, decides.
        (_, Some(o)) => (o, (o != chosen).then_some(TelemetryLimit::Org)),
        _ => (chosen, None),
    }
}

struct Inner {
    config: Config,
    install_id: String,
    dir: PathBuf,
    chosen: Mutex<TelemetryLevel>,
    /// Set by the org's policy on a Quark Cloud runtime.
    org: Mutex<Option<TelemetryLevel>>,
    /// A Quark Cloud runtime's owner and org: (user id, org id).
    owner: Mutex<Option<(String, String)>>,
    tx: Mutex<Option<mpsc::Sender<sender::Outgoing>>>,
    /// The key and host Quark Cloud gave a runtime, over the build's own.
    deployed: Mutex<Option<(String, String)>>,
}

/// A telemetry client. Cheap to clone.
#[derive(Clone)]
pub struct Telemetry {
    inner: Arc<Inner>,
}

static GLOBAL: OnceLock<Telemetry> = OnceLock::new();

/// Starts the process-wide client under `home`, at the level the person
/// chose. Must run inside a Tokio runtime. A second call is ignored.
pub fn init(home: &Path, config: Config, chosen: TelemetryLevel) -> std::io::Result<Telemetry> {
    let t = Telemetry::start(home, config, chosen)?;
    let _ = GLOBAL.set(t.clone());
    Ok(GLOBAL.get().cloned().unwrap_or(t))
}

/// The process-wide client, once [`init`] ran.
pub fn global() -> Option<&'static Telemetry> {
    GLOBAL.get()
}

/// Records `event` on the process-wide client, if there is one.
pub fn capture(event: Event) {
    if let Some(t) = GLOBAL.get() {
        t.capture(event);
    }
}

/// The level in effect on the process-wide client; `off` before [`init`].
pub fn level() -> TelemetryLevel {
    GLOBAL
        .get()
        .map_or(TelemetryLevel::Off, |t| t.status().effective)
}

/// The level events are recorded at on the process-wide client (see
/// [`Telemetry::allowed`]); `off` before [`init`].
pub fn recording() -> TelemetryLevel {
    GLOBAL.get().map_or(TelemetryLevel::Off, Telemetry::allowed)
}

impl Telemetry {
    /// A client under `home`. Spawns the sender when there is a key.
    pub fn start(home: &Path, config: Config, chosen: TelemetryLevel) -> std::io::Result<Self> {
        let dir = home.join("telemetry");
        std::fs::create_dir_all(&dir)?;
        let install_id = install_id(&dir)?;
        let tx = config.key.clone().map(|key| {
            let (tx, rx) = mpsc::channel(QUEUE);
            tokio::spawn(sender::run(rx, config.host.clone(), key));
            tx
        });
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                install_id,
                dir,
                chosen: Mutex::new(chosen),
                org: Mutex::new(None),
                owner: Mutex::new(None),
                tx: Mutex::new(tx),
                deployed: Mutex::new(None),
            }),
        })
    }

    pub fn set_level(&self, level: TelemetryLevel) {
        *self.inner.chosen.lock().unwrap() = level;
    }

    pub fn status(&self) -> TelemetryStatus {
        let chosen = *self.inner.chosen.lock().unwrap();
        let org = *self.inner.org.lock().unwrap();
        let config = self.config();
        let (effective, limit) = effective_in_org(&config, chosen, org);
        TelemetryStatus {
            level: chosen,
            effective,
            limit,
            host: config.host,
            install_id: self.inner.install_id.clone(),
            key: self
                .inner
                .deployed
                .lock()
                .unwrap()
                .as_ref()
                .map(|(k, _)| k.clone()),
        }
    }

    /// The configuration in effect: the build's, with the key and host
    /// Quark Cloud gave a runtime in their place.
    fn config(&self) -> Config {
        let mut c = self.inner.config.clone();
        if let Some((key, host)) = self.inner.deployed.lock().unwrap().clone() {
            c.key = Some(key);
            c.host = host;
        }
        c
    }

    /// The PostHog key and host the Quark Cloud this runtime belongs to was
    /// deployed with. They replace the build's own and start sending; `None`
    /// keeps the build's.
    pub fn set_deployed_key(&self, deployed: Option<(String, String)>) {
        let mut cur = self.inner.deployed.lock().unwrap();
        if *cur == deployed {
            return;
        }
        let mut tx = self.inner.tx.lock().unwrap();
        *tx = match &deployed {
            Some((key, host)) => {
                let (t, rx) = mpsc::channel(QUEUE);
                tokio::spawn(sender::run(rx, host.clone(), key.clone()));
                Some(t)
            }
            None => self.inner.config.key.clone().map(|key| {
                let (t, rx) = mpsc::channel(QUEUE);
                tokio::spawn(sender::run(rx, self.inner.config.host.clone(), key));
                t
            }),
        };
        *cur = deployed;
    }

    /// What the person allowed, before a missing key: a build without one
    /// still records locally, so `telemetry show` works in dev.
    pub fn allowed(&self) -> TelemetryLevel {
        let chosen = *self.inner.chosen.lock().unwrap();
        let org = *self.inner.org.lock().unwrap();
        resolve(&self.config(), chosen, org).0
    }

    /// Sends events as this Quark Cloud user, grouped under their org,
    /// rather than as an anonymous install.
    pub fn set_owner(&self, owner: Option<(String, String)>) {
        *self.inner.owner.lock().unwrap() = owner;
    }

    /// The level the org's policy sets for this runtime's owner, on Quark
    /// Cloud; `None` elsewhere. It wins over the stored choice.
    pub fn set_org_level(&self, level: Option<TelemetryLevel>) {
        *self.inner.org.lock().unwrap() = level;
    }

    /// Records `event` when the level in effect allows it, and queues it to
    /// send. Never blocks: a full queue drops the event.
    pub fn capture(&self, event: Event) {
        let allowed = self.allowed();
        if event.level > allowed || allowed == TelemetryLevel::Off {
            return;
        }
        let at = now_rfc3339();
        let mut properties = event.properties;
        if allowed >= TelemetryLevel::Content {
            properties.extend(event.content);
        }
        properties.insert("$lib".into(), Value::from(self.inner.config.lib.clone()));
        properties.insert(
            "$lib_version".into(),
            Value::from(self.inner.config.version.clone()),
        );
        properties.insert("os".into(), Value::from(std::env::consts::OS));
        properties.insert("arch".into(), Value::from(std::env::consts::ARCH));
        properties.insert("telemetry_level".into(), Value::from(allowed.as_str()));
        // No location from the sender's address; the PostHog project also
        // discards client IPs.
        properties.insert("$geoip_disable".into(), Value::Bool(true));
        properties.insert("$ip".into(), Value::Null);
        // On a Quark Cloud runtime, events are its owner's, in their org.
        let owner = self.inner.owner.lock().unwrap().clone();
        let distinct_id = match (event.distinct_id, owner) {
            (Some(id), _) => id,
            (None, Some((user, org))) => {
                properties
                    .entry("$groups")
                    .or_insert_with(|| serde_json::json!({ "org": org }));
                user
            }
            (None, None) => {
                // An install is not a person: keep no person profile for it.
                properties.insert("$process_person_profile".into(), Value::Bool(false));
                self.inner.install_id.clone()
            }
        };
        let sent = match &*self.inner.tx.lock().unwrap() {
            Some(tx) => tx
                .try_send(sender::Outgoing {
                    event: event.name.to_owned(),
                    distinct_id,
                    timestamp: at.clone(),
                    properties: properties.clone(),
                })
                .is_ok(),
            None => false,
        };
        recent::append(
            &self.inner.dir,
            &TelemetryEvent {
                event: event.name.to_owned(),
                at,
                properties,
                sent,
            },
        );
    }

    /// The events recorded most recently, oldest first.
    pub fn recent(&self, limit: usize) -> Vec<TelemetryEvent> {
        read_recent(self.inner.dir.parent().unwrap_or(&self.inner.dir), limit)
    }
}

/// The random id this install sends under, made on first use.
fn install_id(dir: &Path) -> std::io::Result<String> {
    let path = dir.join("install-id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if !id.is_empty() {
            return Ok(id.to_owned());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::write(&path, format!("{id}\n"))?;
    Ok(id)
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// A property map, for the event constructors.
pub(crate) fn props<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(vars: &[(&str, &str)], built_in: Option<&str>) -> Config {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_vars(
            "quarkd",
            "0.0.0",
            |k| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
            built_in,
        )
    }

    #[test]
    fn source_builds_have_no_key_and_send_nothing() {
        let c = cfg(&[], None);
        assert_eq!(c.key, None);
        assert_eq!(
            effective(&c, TelemetryLevel::Content),
            (TelemetryLevel::Off, Some(TelemetryLimit::NoKey))
        );
        assert_eq!(
            effective(&c, TelemetryLevel::Off),
            (TelemetryLevel::Off, None)
        );
    }

    #[test]
    fn the_chosen_level_holds_with_a_key() {
        let c = cfg(&[], Some("phc_x"));
        assert_eq!(c.host, DEFAULT_HOST);
        assert_eq!(
            effective(&c, TelemetryLevel::Usage),
            (TelemetryLevel::Usage, None)
        );
    }

    #[test]
    fn do_not_track_turns_everything_off() {
        let c = cfg(
            &[("DO_NOT_TRACK", "1"), ("QUARK_TELEMETRY", "content")],
            Some("k"),
        );
        assert_eq!(
            effective(&c, TelemetryLevel::Content),
            (TelemetryLevel::Off, Some(TelemetryLimit::DoNotTrack))
        );
        let c = cfg(&[("DO_NOT_TRACK", "0")], Some("k"));
        assert_eq!(
            effective(&c, TelemetryLevel::Usage).0,
            TelemetryLevel::Usage
        );
    }

    #[test]
    fn quark_telemetry_sets_the_level_outright() {
        let c = cfg(&[("QUARK_TELEMETRY", "off")], Some("k"));
        assert_eq!(
            effective(&c, TelemetryLevel::Content),
            (TelemetryLevel::Off, Some(TelemetryLimit::Environment))
        );
        let c = cfg(&[("QUARK_TELEMETRY", "usage")], Some("k"));
        assert_eq!(effective(&c, TelemetryLevel::Off).0, TelemetryLevel::Usage);
    }

    #[test]
    fn a_run_time_key_and_host_win() {
        let c = cfg(
            &[
                ("QUARK_TELEMETRY_KEY", "phc_mine"),
                ("QUARK_TELEMETRY_HOST", "https://ph.example.com/"),
            ],
            Some("phc_built"),
        );
        assert_eq!(c.key.as_deref(), Some("phc_mine"));
        assert_eq!(c.host, "https://ph.example.com");
    }

    #[tokio::test]
    async fn events_below_the_level_are_recorded_and_others_dropped() {
        let home = tempfile::tempdir().unwrap();
        let t = Telemetry::start(home.path(), cfg(&[], None), TelemetryLevel::Off).unwrap();
        t.capture(events::daemon_started());
        assert!(t.recent(10).is_empty(), "off records nothing");

        t.set_level(TelemetryLevel::Usage);
        t.capture(events::daemon_started());
        let r = t.recent(10);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].event, "daemon_started");
        assert!(!r[0].sent, "no key: recorded, not sent");
        assert_eq!(
            r[0].properties["$process_person_profile"],
            Value::Bool(false)
        );
        assert_eq!(r[0].properties["$geoip_disable"], Value::Bool(true));

        // The install id stays put across restarts.
        let id = t.status().install_id;
        let again = Telemetry::start(home.path(), cfg(&[], None), TelemetryLevel::Off).unwrap();
        assert_eq!(again.status().install_id, id);
    }

    #[tokio::test]
    async fn content_goes_out_only_at_the_content_level_and_scrubbed() {
        let home = tempfile::tempdir().unwrap();
        let t = Telemetry::start(home.path(), cfg(&[], None), TelemetryLevel::Usage).unwrap();
        let span = || {
            events::ai_span(&events::ToolSpan {
                trace_id: "tsk_c",
                call_id: "c1",
                kind: "shell",
                ..Default::default()
            })
            .with_content("$ai_input_state", "export API_KEY=abc123 && ls")
        };
        let prompt = || {
            events::ai_message(&events::Message {
                trace_id: "tsk_c",
                id: "1",
                kind: "prompt",
                text: "fix the login page",
                ..Default::default()
            })
        };
        t.capture(span());
        t.capture(prompt());
        let r = t.recent(10);
        assert_eq!(r.len(), 1, "the prompt span needs the content level");
        assert!(!r[0].properties.contains_key("$ai_input_state"));

        t.set_level(TelemetryLevel::Content);
        t.capture(span());
        t.capture(prompt());
        let r = t.recent(10);
        assert_eq!(r.len(), 3);
        let input = r[1].properties["$ai_input_state"].as_str().unwrap();
        assert!(input.contains("API_KEY=[redacted]"), "{input}");
        assert!(!input.contains("abc123"));
        assert_eq!(r[2].properties["$ai_span_name"], "prompt");
        assert_eq!(r[2].properties["$ai_input_state"], "fix the login page");
    }

    #[test]
    fn the_orgs_policy_decides_on_quark_cloud_but_not_over_the_environment() {
        let c = cfg(&[], Some("k"));
        assert_eq!(
            effective_in_org(&c, TelemetryLevel::Off, Some(TelemetryLevel::Usage)),
            (TelemetryLevel::Usage, Some(TelemetryLimit::Org))
        );
        assert_eq!(
            effective_in_org(&c, TelemetryLevel::Usage, Some(TelemetryLevel::Usage)),
            (TelemetryLevel::Usage, None)
        );
        let c = cfg(&[("QUARK_TELEMETRY", "off")], Some("k"));
        assert_eq!(
            effective_in_org(&c, TelemetryLevel::Off, Some(TelemetryLevel::Content)).0,
            TelemetryLevel::Off
        );
        // A runtime image sets DO_NOT_TRACK for its tools; the org decides for Quark.
        let c = cfg(&[("DO_NOT_TRACK", "1")], Some("k"));
        assert_eq!(
            effective_in_org(&c, TelemetryLevel::Off, Some(TelemetryLevel::Usage)),
            (TelemetryLevel::Usage, Some(TelemetryLimit::Org))
        );
        assert_eq!(
            effective_in_org(&c, TelemetryLevel::Usage, None),
            (TelemetryLevel::Off, Some(TelemetryLimit::DoNotTrack))
        );
    }

    #[tokio::test]
    async fn a_cloud_runtimes_events_are_its_owners_in_their_org() {
        let home = tempfile::tempdir().unwrap();
        let t = Telemetry::start(home.path(), cfg(&[], None), TelemetryLevel::Usage).unwrap();
        t.set_owner(Some(("usr_1".into(), "org_1".into())));
        t.capture(events::daemon_started());
        let r = t.recent(10);
        assert_eq!(r[0].properties["$groups"]["org"], "org_1");
        assert!(!r[0].properties.contains_key("$process_person_profile"));
    }

    #[tokio::test]
    async fn a_runtime_sends_with_the_key_quark_cloud_was_deployed_with() {
        let home = tempfile::tempdir().unwrap();
        let t = Telemetry::start(home.path(), cfg(&[], None), TelemetryLevel::Off).unwrap();
        t.set_org_level(Some(TelemetryLevel::Usage));
        assert_eq!(t.status().limit, Some(TelemetryLimit::NoKey));
        t.set_deployed_key(Some(("phc_cloud".into(), "http://127.0.0.1:9".into())));
        let s = t.status();
        assert_eq!(s.effective, TelemetryLevel::Usage);
        assert_eq!(s.key.as_deref(), Some("phc_cloud"));
        assert_eq!(s.host, "http://127.0.0.1:9");
        // Quark Cloud without a key: its policy says off, and nothing is sent.
        t.set_deployed_key(None);
        t.set_org_level(Some(TelemetryLevel::Off));
        assert_eq!(t.status().effective, TelemetryLevel::Off);
        assert_eq!(t.status().key, None);
    }
}
