//! Sign-in and refused-attempt entries for the audit log (quark-bwf).
//!
//! quarkd sees no sign-in itself: only requests carrying a proof. So one
//! `auth.sign_in` entry is written for the first request of a person (or
//! a paired device) by one way in after 12 hours without one, keyed on
//! (issuer, subject, proof) — never on an email. Refused attempts are
//! counted in memory and written at most once an hour per kind, with the
//! number of attempts since the last entry.
//!
//! The hot path writes nothing to the database per request: last-seen
//! times live in memory and are flushed at most every five minutes per
//! way in, and refusals are only counted. A crash can therefore lose up
//! to five minutes of last-seen updates (so a way in may be recorded
//! again after a restart), pending refusal counts until the hourly
//! flush or the next attempt, and writes still in flight. Nothing here
//! changes who is let in, and a failed audit write never refuses or
//! slows a request: it is logged with the action and target kind only,
//! never the target, which for a sign-in is the person's id.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Every live tracker, so `serve` can flush refusals whose hour has
/// ended even when no further attempt comes. Weak: a gate that goes
/// away takes its tracker with it.
static REGISTRY: Mutex<Vec<Weak<AuditTracker>>> = Mutex::new(Vec::new());

/// Locks without panicking on a poisoned mutex: a panic while holding
/// one must never make every later request fail, and audit bookkeeping
/// must never decide who gets in.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Flushes every live tracker's due refusals and last-seen times,
/// dropping dead trackers from the registry.
pub fn flush_all_registered() {
    let trackers: Vec<Arc<AuditTracker>> = {
        let mut reg = lock(&REGISTRY);
        reg.retain(|w| w.upgrade().is_some());
        reg.iter().filter_map(Weak::upgrade).collect()
    };
    for tracker in trackers {
        tracker.flush_due();
    }
}
use std::time::{Duration, SystemTime};

use crate::person::Person;
use crate::store::{Accountable, AccountableSource, AuditEntry, AuditResult, Store};

/// A sign-in is recorded again after this much quiet from a way in.
pub const SIGNIN_WINDOW: Duration = Duration::from_secs(12 * 60 * 60);
/// Last-seen times are flushed to the database at most this often.
pub const FLUSH_EVERY: Duration = Duration::from_secs(5 * 60);
/// A refusal kind is written at most once in this window.
pub const REFUSAL_WINDOW: Duration = Duration::from_secs(60 * 60);
/// How long last-seen rows are kept.
pub const SEEN_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Bound on the in-memory last-seen table; the oldest way in is evicted
/// past this, and may be recorded again when it next appears.
pub const MAX_SEEN: usize = 10_000;

/// Refusal kinds: a fixed, short list in code. Never text from a request.
pub const REFUSAL_OIDC_MISSING: &str = "oidc_missing";
pub const REFUSAL_OIDC_INVALID: &str = "oidc_invalid";
/// A first page load: a `GET` for a non-`/v1` path without a token.
/// The browser is sent on to the sign-in page, so it is not an attack;
/// it still gets its own kind, counted like the others.
pub const REFUSAL_OIDC_PAGE: &str = "oidc_page";
pub const REFUSAL_CLOUD_MISSING: &str = "cloud_missing";
pub const REFUSAL_CLOUD_INVALID: &str = "cloud_invalid";
pub const REFUSAL_DEVICE_MISSING: &str = "device_missing";
pub const REFUSAL_DEVICE_UNKNOWN: &str = "device_unknown";
pub const REFUSAL_PAIR_CODE: &str = "pair_code";
/// A valid token whose email may not use this workspace.
pub const REFUSAL_OIDC_NOT_ALLOWED: &str = "oidc_not_allowed";
/// The issuer's keys could not be fetched, so the token was not checked.
pub const REFUSAL_OIDC_KEYS_UNAVAILABLE: &str = "oidc_keys_unavailable";
/// The control plane's keys could not be fetched.
pub const REFUSAL_CLOUD_KEYS_UNAVAILABLE: &str = "cloud_keys_unavailable";

/// Where "now" comes from, so tests control the 12-hour and hourly
/// windows without sleeping.
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

pub struct ManualClock {
    now: Mutex<SystemTime>,
}

impl ManualClock {
    pub fn at(t: SystemTime) -> Self {
        Self { now: Mutex::new(t) }
    }
    pub fn set(&self, t: SystemTime) {
        *lock(&self.now) = t;
    }
    pub fn advance(&self, d: Duration) {
        *lock(&self.now) += d;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> SystemTime {
        *lock(&self.now)
    }
}

fn rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .replace_nanosecond(0)
        .unwrap_or_else(|_| time::OffsetDateTime::from(t))
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formatting never fails for UTC")
}

fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(SystemTime::from)
}

type SeenKey = (String, String, String); // issuer, subject, proof (way in)

#[derive(Clone)]
struct SeenState {
    last_seen: SystemTime,
    /// In memory only; not yet flushed to `audit_last_seen`.
    dirty: bool,
    last_flush: Option<SystemTime>,
}

struct RefusalState {
    /// When the current window's entry was written.
    anchor: SystemTime,
    /// Attempts since that entry, not yet written.
    pending: i64,
}

pub struct AuditTracker {
    store: Option<Arc<Store>>,
    clock: Arc<dyn Clock>,
    seen: Mutex<HashMap<SeenKey, SeenState>>,
    refusals: Mutex<HashMap<&'static str, RefusalState>>,
    last_prune: Mutex<Option<SystemTime>>,
    in_flight: Arc<AtomicUsize>,
}

impl AuditTracker {
    pub fn new(store: Option<Arc<Store>>, clock: Arc<dyn Clock>) -> Self {
        let seen = match &store {
            Some(store) => {
                let cutoff = rfc3339(clock.now() - SEEN_RETENTION);
                let mut map = HashMap::new();
                match store.audit_last_seen_rows(&cutoff, MAX_SEEN) {
                    Ok(rows) => {
                        for (issuer, subject, proof, last_seen) in rows {
                            if let Some(at) = parse_rfc3339(&last_seen) {
                                map.insert(
                                    (issuer, subject, proof),
                                    SeenState {
                                        last_seen: at,
                                        dirty: false,
                                        last_flush: Some(at),
                                    },
                                );
                            }
                        }
                    }
                    Err(e) => {
                        // Without the loaded times everyone would be
                        // recorded again: say so, with no identity.
                        tracing::error!(error = ?e, "could not load audit last-seen times");
                    }
                }
                map
            }
            None => HashMap::new(),
        };
        Self {
            store,
            clock,
            seen: Mutex::new(seen),
            refusals: Mutex::new(HashMap::new()),
            last_prune: Mutex::new(None),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn register(tracker: &Arc<Self>) {
        lock(&REGISTRY).push(Arc::downgrade(tracker));
    }

    /// A tracker with no database: in-memory decisions only, no writes.
    /// Gates built without a store (tests) behave as before.
    pub fn without_store() -> Arc<Self> {
        let tracker = Arc::new(Self::new(None, Arc::new(SystemClock)));
        Self::register(&tracker);
        tracker
    }

    pub fn with_clock(store: Option<Arc<Store>>, clock: Arc<dyn Clock>) -> Arc<Self> {
        let tracker = Arc::new(Self::new(store, clock));
        Self::register(&tracker);
        tracker
    }

    fn now(&self) -> SystemTime {
        self.clock.now()
    }

    /// Runs a database write off the async runtime when one is running,
    /// synchronously otherwise (tests). Failures are logged with the
    /// action and target kind only — never a target, value, token or
    /// claimed text.
    fn write_blocking<F>(&self, f: F)
    where
        F: FnOnce(&Store) + Send + 'static,
    {
        let Some(store) = self.store.clone() else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            self.in_flight.fetch_add(1, Ordering::SeqCst);
            let in_flight = self.in_flight.clone();
            tokio::task::spawn_blocking(move || {
                f(&store);
                in_flight.fetch_sub(1, Ordering::SeqCst);
            });
        } else {
            f(&store);
        }
    }

    /// Waits until writes spawned by this tracker have landed. Test
    /// helper only: production never waits on audit writes.
    pub async fn wait_idle(&self) {
        // Writes are spawned blocking tasks on the runtime pool; give
        // them a chance to run, then re-check until stable. Bounded:
        // tests use small local writes.
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                return;
            }
        }
    }

    /// Records a proven person arriving by their proof. A declared
    /// person was not proven, so gets no sign-in entry.
    pub fn observe_person(self: &Arc<Self>, person: &Person) {
        if !person.is_proven() {
            return;
        }
        let now = self.now();
        let key: SeenKey = (
            person.issuer.clone(),
            person.subject.clone(),
            person.proof.as_str().to_owned(),
        );
        // Only this key is touched: flushing is the timer's job, so a
        // request never walks the whole table or writes for others.
        let due = self.decide_seen(&key, now);
        if due {
            let entry = AuditEntry::new(
                "auth.sign_in",
                person.proof.as_str(),
                person.subject.clone(),
            )
            .by_person(person.clone(), None)
            .asked_by(person.clone());
            let seen_row = (key.0.clone(), key.1.clone(), key.2.clone(), rfc3339(now));
            self.write_entry(entry, Some(seen_row));
        }
    }

    /// Records a paired device arriving. A device proves only itself:
    /// no person is tied to a paired device, so the entry carries the
    /// device id and no person.
    pub fn observe_device(self: &Arc<Self>, device: &str) {
        let now = self.now();
        let key: SeenKey = (String::new(), device.to_owned(), "device".to_owned());
        let due = self.decide_seen(&key, now);
        if due {
            let mut entry = AuditEntry::new("auth.sign_in", "device", device.to_owned())
                .by_device(device.to_owned());
            entry.accountable = Some(Accountable {
                person: crate::store::AuditPerson::default(),
                source: AccountableSource::NotKnown,
            });
            let seen_row = (key.0.clone(), key.1.clone(), key.2.clone(), rfc3339(now));
            self.write_entry(entry, Some(seen_row));
        }
    }

    /// Updates the in-memory last-seen for `key` at `now`, returning
    /// whether a sign-in entry is due. Decided under one lock, so two
    /// simultaneous first requests give one entry.
    fn decide_seen(&self, key: &SeenKey, now: SystemTime) -> bool {
        let mut seen = lock(&self.seen);
        let due = match seen.get(key) {
            None => {
                if seen.len() >= MAX_SEEN {
                    if let Some(oldest) = seen
                        .iter()
                        .min_by_key(|(_, s)| s.last_seen)
                        .map(|(k, _)| k.clone())
                    {
                        seen.remove(&oldest);
                    }
                }
                true
            }
            Some(s) => now.duration_since(s.last_seen).unwrap_or(Duration::ZERO) >= SIGNIN_WINDOW,
        };
        let prev_flush = if due {
            None
        } else {
            seen.get(key).and_then(|s| s.last_flush)
        };
        seen.insert(
            key.clone(),
            SeenState {
                last_seen: now,
                dirty: true,
                last_flush: prev_flush,
            },
        );
        due
    }

    /// Takes every dirty last-seen whose flush is due, marking it clean.
    fn collect_flush(&self, now: SystemTime) -> Vec<(String, String, String, String)> {
        let mut seen = lock(&self.seen);
        let mut out = Vec::new();
        for (key, state) in seen.iter_mut() {
            if !state.dirty {
                continue;
            }
            let due = state
                .last_flush
                .is_none_or(|at| now.duration_since(at).unwrap_or(Duration::ZERO) >= FLUSH_EVERY);
            if due {
                state.dirty = false;
                state.last_flush = Some(now);
                // The way in's own last request time, not the flush
                // time: a quiet identity must not look just seen.
                out.push((
                    key.0.clone(),
                    key.1.clone(),
                    key.2.clone(),
                    rfc3339(state.last_seen),
                ));
            }
        }
        out
    }

    fn write_entry(&self, entry: AuditEntry, seen: Option<(String, String, String, String)>) {
        if self.store.is_none() {
            return;
        }
        let action = entry.action.clone();
        let target_kind = entry.target_kind.clone();
        self.write_blocking(move |store| {
            if let Err(e) = store.record_audit(&entry) {
                tracing::error!(action, target_kind, error = ?e, "could not record a sign-in");
            }
            if let Some((issuer, subject, proof, at)) = seen {
                if let Err(e) = store.upsert_audit_last_seen(&issuer, &subject, &proof, &at) {
                    tracing::error!(action, target_kind, error = ?e, "could not record a last-seen time");
                }
            }
        });
    }

    fn write_seen_rows(&self, rows: Vec<(String, String, String, String)>) {
        if self.store.is_none() {
            return;
        }
        self.write_blocking(move |store| {
            for (issuer, subject, proof, at) in &rows {
                if let Err(e) = store.upsert_audit_last_seen(issuer, subject, proof, at) {
                    tracing::error!(action = "auth.sign_in", error = ?e, "could not record last-seen times");
                }
            }
        });
    }

    /// One refused attempt of a fixed kind. The first writes at once
    /// with count 1; later ones in the hour are counted, with no
    /// database write on that path beyond the hourly one. Expired
    /// kinds are flushed first, so a later attempt also writes the
    /// previous hour's count.
    pub fn refuse(self: &Arc<Self>, kind: &'static str) {
        let now = self.now();
        let writes = self.decide_refusal(kind, now);
        for (k, count) in writes {
            let entry = AuditEntry::new("auth.refuse", "auth_attempt", k)
                .with_result(AuditResult::Refused)
                .with_count(count);
            let action = entry.action.clone();
            let target = entry.target_id.clone();
            self.write_blocking(move |store| {
                if let Err(e) = store.record_audit(&entry) {
                    tracing::error!(action, target, error = ?e, "could not record a refused attempt");
                }
            });
        }
    }

    /// Returns (kind, count) entries to write now: expired kinds first,
    /// then this attempt if its hour has rolled over or it is the first.
    fn decide_refusal(&self, kind: &'static str, now: SystemTime) -> Vec<(&'static str, i64)> {
        let mut refusals = lock(&self.refusals);
        let mut writes = Vec::new();
        let expired: Vec<&'static str> = refusals
            .iter()
            .filter(|(_, s)| s.pending > 0 && now >= s.anchor + REFUSAL_WINDOW)
            .map(|(k, _)| *k)
            .collect();
        for k in expired {
            if let Some(s) = refusals.get_mut(k) {
                writes.push((k, s.pending));
                s.pending = 0;
                s.anchor = now;
            }
        }
        match refusals.get_mut(kind) {
            None => {
                refusals.insert(
                    kind,
                    RefusalState {
                        anchor: now,
                        pending: 0,
                    },
                );
                writes.push((kind, 1));
            }
            Some(s) if now >= s.anchor + REFUSAL_WINDOW => {
                // A new hour: write the previous hour's count (if
                // any) and start a fresh window with this attempt
                // counted, not written. Only a kind quiet for a
                // whole hour writes at once again.
                if s.pending > 0 {
                    writes.push((kind, s.pending));
                    s.pending = 1;
                } else {
                    writes.push((kind, 1));
                }
                s.anchor = now;
            }
            Some(s) => {
                s.pending += 1;
            }
        }
        writes
    }

    /// Writes every refusal kind whose hour has ended, and flushes
    /// due last-seen times, even when no further attempt comes. Called
    /// on a timer from `serve`.
    pub fn flush_due(self: &Arc<Self>) {
        let now = self.now();
        let writes: Vec<(&'static str, i64)> = {
            let mut refusals = lock(&self.refusals);
            let mut out = Vec::new();
            for (k, s) in refusals.iter_mut() {
                if s.pending > 0 && now >= s.anchor + REFUSAL_WINDOW {
                    out.push((*k, s.pending));
                    s.pending = 0;
                    s.anchor = now;
                }
            }
            out
        };
        for (k, count) in writes {
            let entry = AuditEntry::new("auth.refuse", "auth_attempt", k)
                .with_result(AuditResult::Refused)
                .with_count(count);
            let action = entry.action.clone();
            let target = entry.target_id.clone();
            self.write_blocking(move |store| {
                if let Err(e) = store.record_audit(&entry) {
                    tracing::error!(action, target, error = ?e, "could not record a refused attempt");
                }
            });
        }
        let flush = self.collect_flush(now);
        if !flush.is_empty() {
            self.write_seen_rows(flush);
        }
        // About once a day: drop last-seen rows (and memory) older
        // than the retention.
        let prune_due = match *lock(&self.last_prune) {
            None => true,
            Some(at) => {
                now.duration_since(at).unwrap_or(Duration::ZERO) >= Duration::from_secs(24 * 3600)
            }
        };
        if prune_due {
            *lock(&self.last_prune) = Some(now);
            self.prune_seen();
        }
    }

    /// Prunes last-seen rows older than the retention, from the
    /// database and from memory.
    pub fn prune_seen(self: &Arc<Self>) {
        let now = self.now();
        let cutoff = rfc3339(now - SEEN_RETENTION);
        {
            let mut seen = lock(&self.seen);
            seen.retain(|_, s| s.last_seen >= now - SEEN_RETENTION);
        }
        if self.store.is_some() {
            self.write_blocking(move |store| {
                if let Err(e) = store.prune_audit_last_seen(&cutoff) {
                    tracing::error!(action = "auth.sign_in", error = ?e, "could not prune audit last-seen times");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::person::Proof;
    use std::time::Duration as D;

    fn t0() -> SystemTime {
        SystemTime::UNIX_EPOCH + D::from_secs(1_700_000_000)
    }

    fn tracker() -> (Arc<AuditTracker>, Arc<ManualClock>, Arc<Store>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let clock = Arc::new(ManualClock::at(t0()));
        let tr = AuditTracker::with_clock(Some(store.clone()), clock.clone());
        (tr, clock, store)
    }

    fn person(proof: Proof, subject: &str, email: &str) -> Person {
        Person {
            issuer: "https://id.example".into(),
            subject: subject.into(),
            name: Some("Ada".into()),
            email: Some(email.into()),
            proof,
        }
    }

    fn rows(store: &Store) -> Vec<crate::store::AuditLogRow> {
        store.audit_log_rows_for_tests().unwrap()
    }

    #[test]
    fn twelve_hours_just_before_and_just_after() {
        // Just before: 12 hours minus a second without a request.
        let (tr, clock, store) = tracker();
        let p = person(Proof::Oidc, "sub_1", "ada@example.com");
        tr.observe_person(&p);
        clock.advance(D::from_secs(12 * 3600 - 1));
        tr.observe_person(&p);
        assert_eq!(rows(&store).len(), 1, "just before 12 hours: no new entry");
        // Just after: exactly 12 hours without a request.
        let (tr2, clock2, store2) = tracker();
        tr2.observe_person(&p);
        clock2.advance(D::from_secs(12 * 3600));
        tr2.observe_person(&p);
        assert_eq!(rows(&store2).len(), 2, "at 12 hours: a new entry");
    }

    #[test]
    fn a_person_active_all_day_gets_one_entry() {
        let (tr, clock, store) = tracker();
        let p = person(Proof::Oidc, "sub_1", "ada@example.com");
        for _ in 0..20 {
            tr.observe_person(&p);
            clock.advance(D::from_secs(3600));
        }
        // Requests every hour reset the 12-hour quiet clock, so
        // activity all day is one entry, never one per request.
        assert_eq!(rows(&store).len(), 1);
    }

    #[test]
    fn a_restart_does_not_write_everyone_again() {
        let (tr, _clock, store) = tracker();
        let p = person(Proof::Oidc, "sub_1", "ada@example.com");
        tr.observe_person(&p);
        drop(tr);
        let tr2 = AuditTracker::with_clock(Some(store.clone()), Arc::new(ManualClock::at(t0())));
        tr2.observe_person(&p);
        assert_eq!(rows(&store).len(), 1, "last-seen survived the restart");
    }

    #[test]
    fn two_ways_in_for_one_person_are_two_entries() {
        let (tr, _clock, store) = tracker();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        tr.observe_person(&person(Proof::QuarkCloud, "sub_1", "ada@example.com"));
        let r = rows(&store);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].proof.as_deref(), Some("oidc"));
        assert_eq!(r[1].proof.as_deref(), Some("quark_cloud"));
    }

    #[test]
    fn same_email_different_subjects_are_different_people() {
        let (tr, _clock, store) = tracker();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "same@example.com"));
        tr.observe_person(&person(Proof::Oidc, "sub_2", "same@example.com"));
        assert_eq!(rows(&store).len(), 2);
    }

    #[test]
    fn simultaneous_first_requests_give_one_entry() {
        let (tr, _clock, store) = tracker();
        let p = person(Proof::Oidc, "sub_1", "ada@example.com");
        let mut handles = Vec::new();
        for _ in 0..8 {
            let tr = tr.clone();
            let p = p.clone();
            handles.push(std::thread::spawn(move || tr.observe_person(&p)));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(rows(&store).len(), 1);
    }

    #[test]
    fn a_declared_person_gets_no_sign_in_entry() {
        let (tr, _clock, store) = tracker();
        tr.observe_person(&person(Proof::Declared, "rand_1", "x@example.com"));
        assert!(rows(&store).is_empty());
    }

    #[test]
    fn a_paired_device_is_its_own_way_in_with_no_person() {
        let (tr, clock, store) = tracker();
        tr.observe_device("dev_1");
        tr.observe_device("dev_1");
        let r = rows(&store);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].actor_kind, "device");
        assert_eq!(r[0].actor_device_id.as_deref(), Some("dev_1"));
        assert_eq!(r[0].issuer, None);
        assert_eq!(r[0].accountable_source, "not_known");
        clock.advance(D::from_secs(12 * 3600));
        tr.observe_device("dev_1");
        assert_eq!(rows(&store).len(), 2);
    }

    #[test]
    fn refusals_are_hourly_with_a_count_and_flush_when_no_more_come() {
        let (tr, clock, store) = tracker();
        tr.refuse(REFUSAL_OIDC_INVALID);
        for _ in 0..5 {
            tr.refuse(REFUSAL_OIDC_INVALID);
        }
        let r = rows(&store);
        assert_eq!(r.len(), 1, "only the first is written at once");
        assert_eq!(r[0].action, "auth.refuse");
        assert_eq!(r[0].result, "refused");
        assert_eq!(r[0].target_id, "oidc_invalid");
        assert_eq!(r[0].actor_kind, "unknown");
        assert_eq!(r[0].count, Some(1));
        clock.advance(D::from_secs(60 * 60));
        tr.flush_due();
        let r = rows(&store);
        assert_eq!(r.len(), 2, "pending count written when the hour ends");
        assert_eq!(r[1].count, Some(5));
        // The next attempt starts a fresh window and is counted, not
        // written: one entry per hour, not two.
        tr.refuse(REFUSAL_OIDC_INVALID);
        assert_eq!(rows(&store).len(), 2);
        clock.advance(D::from_secs(60 * 60));
        tr.flush_due();
        assert_eq!(rows(&store).len(), 3);
        assert_eq!(rows(&store)[2].count, Some(1));
        // A kind quiet for a whole hour writes at once again.
        clock.advance(D::from_secs(60 * 60));
        tr.refuse(REFUSAL_OIDC_INVALID);
        assert_eq!(rows(&store).len(), 4);
        assert_eq!(rows(&store)[3].count, Some(1));
    }

    #[test]
    fn a_steady_stream_of_refusals_is_at_most_one_entry_an_hour() {
        let (tr, clock, store) = tracker();
        // One attempt every 10 minutes for three hours.
        for _ in 0..18 {
            tr.refuse(REFUSAL_CLOUD_INVALID);
            clock.advance(D::from_secs(10 * 60));
        }
        clock.advance(D::from_secs(60 * 60));
        tr.flush_due();
        let r: Vec<_> = rows(&store)
            .into_iter()
            .filter(|r| r.action == "auth.refuse")
            .collect();
        assert_eq!(r.len(), 4, "one entry per hour: {r:?}");
        let total: i64 = r.iter().map(|x| x.count.unwrap()).sum();
        assert_eq!(total, 18, "counts add up to every attempt");
    }

    #[test]
    fn flush_writes_each_way_ins_own_last_seen_not_the_flush_time() {
        let (tr, clock, store) = tracker();
        let a = person(Proof::Oidc, "sub_a", "a@example.com");
        let b = person(Proof::Oidc, "sub_b", "b@example.com");
        tr.observe_person(&a);
        tr.observe_person(&b);
        // Second requests update last-seen in memory only.
        clock.advance(D::from_secs(60));
        tr.observe_person(&a);
        clock.advance(D::from_secs(60));
        tr.observe_person(&b);
        clock.advance(D::from_secs(5 * 60));
        tr.flush_due();
        let mut seen = store
            .audit_last_seen_rows("2000-01-01T00:00:00Z", MAX_SEEN)
            .unwrap();
        seen.sort_by(|x, y| x.3.cmp(&y.3));
        assert_eq!(seen.len(), 2);
        // A was last seen at +1 minute, B at +2 — not at flush time.
        assert_eq!(seen[0].1, "sub_a");
        assert_eq!(seen[0].3, rfc3339(t0() + D::from_secs(60)));
        assert_eq!(seen[1].1, "sub_b");
        assert_eq!(seen[1].3, rfc3339(t0() + D::from_secs(120)));
    }

    #[test]
    fn a_request_does_not_flush_other_ways_in() {
        let (tr, clock, store) = tracker();
        let a = person(Proof::Oidc, "sub_a", "a@example.com");
        tr.observe_person(&a);
        // A's second request updates only memory.
        clock.advance(D::from_secs(5 * 60));
        tr.observe_person(&a);
        // B's first request must not flush A's update.
        tr.observe_person(&person(Proof::Oidc, "sub_b", "b@example.com"));
        let seen = store
            .audit_last_seen_rows("2000-01-01T00:00:00Z", MAX_SEEN)
            .unwrap();
        let a_row = seen.iter().find(|r| r.1 == "sub_a").unwrap();
        assert_eq!(a_row.3, rfc3339(t0()), "A still at its first request");
        tr.flush_due();
        let seen = store
            .audit_last_seen_rows("2000-01-01T00:00:00Z", MAX_SEEN)
            .unwrap();
        let a_row = seen.iter().find(|r| r.1 == "sub_a").unwrap();
        assert_eq!(a_row.3, rfc3339(t0() + D::from_secs(5 * 60)));
    }

    #[test]
    fn last_seen_rows_older_than_30_days_are_pruned_on_the_timer() {
        let (tr, clock, store) = tracker();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        clock.advance(D::from_secs(31 * 24 * 3600));
        tr.flush_due();
        assert!(
            store
                .audit_last_seen_rows("2000-01-01T00:00:00Z", MAX_SEEN)
                .unwrap()
                .is_empty(),
            "rows older than 30 days are gone"
        );
        // Memory was pruned too: going back to the original moment,
        // the way in is new again.
        clock.set(t0());
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        assert_eq!(rows(&store).len(), 2);
    }

    #[test]
    fn a_restart_after_hours_of_activity_keeps_the_quiet_clock() {
        let (tr, clock, store) = tracker();
        let p = person(Proof::Oidc, "sub_1", "ada@example.com");
        tr.observe_person(&p);
        clock.advance(D::from_secs(3 * 3600));
        tr.observe_person(&p);
        tr.flush_due();
        drop(tr);
        let tr2 = AuditTracker::with_clock(
            Some(store.clone()),
            Arc::new(ManualClock::at(t0() + D::from_secs(3 * 3600))),
        );
        tr2.observe_person(&p);
        assert_eq!(rows(&store).len(), 1, "only 3 hours quiet after restart");
        // 12 hours after the last request (at +3 hours), not after
        // the first entry: the quiet clock runs from requests.
        let clock2 = Arc::new(ManualClock::at(t0() + D::from_secs(15 * 3600)));
        let tr3 = AuditTracker::with_clock(Some(store.clone()), clock2);
        tr3.observe_person(&p);
        assert_eq!(rows(&store).len(), 2, "12 hours without a request");
    }

    #[test]
    fn many_claimed_names_give_no_more_entries() {
        let (tr, _clock, store) = tracker();
        for _ in 0..50 {
            // The tracker takes only a fixed kind: nothing a request
            // claims (name, email, subject, header) can reach a row.
            tr.refuse(REFUSAL_CLOUD_INVALID);
        }
        let r = rows(&store);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].issuer, None);
        assert_eq!(r[0].subject, None);
        assert_eq!(r[0].accountable_issuer, None);
    }

    #[test]
    fn a_failing_audit_write_still_lets_the_request_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        let store = Arc::new(Store::open(&path).unwrap());
        let tr = AuditTracker::with_clock(Some(store.clone()), Arc::new(ManualClock::at(t0())));
        // Break the table behind the tracker's back.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute("DROP TABLE audit_log", []).unwrap();
        }
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        tr.refuse(REFUSAL_OIDC_INVALID);
        // No panic, no error propagated: the request path is unaffected.
    }

    // A capture for the global default subscriber: `set_default` is
    // thread-local, and `write_blocking` runs the write on a
    // `spawn_blocking` thread, so only a global subscriber sees it.
    struct LogCapture(Arc<std::sync::Mutex<String>>);
    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    struct LogCaptureWriter(Arc<std::sync::Mutex<String>>);
    impl tracing_subscriber::fmt::MakeWriter<'_> for LogCaptureWriter {
        type Writer = LogCapture;
        fn make_writer(&self) -> LogCapture {
            LogCapture(self.0.clone())
        }
    }
    static LOG_CAPTURE: std::sync::OnceLock<Arc<std::sync::Mutex<String>>> =
        std::sync::OnceLock::new();
    static LOG_CAPTURE_INIT: std::sync::Once = std::sync::Once::new();

    #[tokio::test]
    async fn a_failed_sign_in_write_logs_no_person_id_email_or_name() {
        let capture = LOG_CAPTURE.get_or_init(|| Arc::new(std::sync::Mutex::new(String::new())));
        LOG_CAPTURE_INIT.call_once(|| {
            let _ = tracing_subscriber::fmt()
                .with_writer(LogCaptureWriter(capture.clone()))
                .with_ansi(false)
                .try_init();
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quark.db");
        let store = Arc::new(Store::open(&path).unwrap());
        let tr = AuditTracker::with_clock(Some(store.clone()), Arc::new(ManualClock::at(t0())));
        // Break both tables behind the tracker's back.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute("DROP TABLE audit_log", []).unwrap();
            conn.execute("DROP TABLE audit_last_seen", []).unwrap();
        }
        let leaked = Person {
            issuer: "https://id.example".into(),
            // Some providers use the email address as the id.
            subject: "subject-is-email@example.invalid".into(),
            name: Some("Leaked Person Name".into()),
            email: Some("person@example.invalid".into()),
            proof: Proof::Oidc,
        };
        *capture.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
        tr.observe_person(&leaked);
        tr.wait_idle().await;
        let logs = capture.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(
            logs.contains("could not record a sign-in"),
            "expected the sign-in error line, got: {logs}"
        );
        assert!(
            logs.contains("could not record a last-seen time"),
            "expected the last-seen error line, got: {logs}"
        );
        for secret in [
            "subject-is-email@example.invalid",
            "person@example.invalid",
            "Leaked Person Name",
        ] {
            assert!(
                !logs.contains(secret),
                "{secret} in failed-write logs: {logs}"
            );
        }
    }

    #[test]
    fn no_token_text_in_rows_and_no_event_is_published() {
        let (tr, _clock, store) = tracker();
        let mut rx = store.subscribe();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        tr.refuse(REFUSAL_OIDC_MISSING);
        assert!(rx.try_recv().is_err(), "audit writes publish no event");
        let debug = format!("{:?}", rows(&store));
        assert!(!debug.contains("SECRET_TOKEN"));
        assert!(!debug.contains("bearer"));
    }

    #[test]
    fn last_seen_table_holds_only_issuer_subject_way_and_time() {
        let (tr, _clock, store) = tracker();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "ada@example.com"));
        let seen = store
            .audit_last_seen_rows("2000-01-01T00:00:00Z", MAX_SEEN)
            .unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "https://id.example");
        assert_eq!(seen[0].1, "sub_1");
        assert_eq!(seen[0].2, "oidc");
    }

    #[test]
    fn sign_in_entry_is_keyed_on_the_proof_not_the_email() {
        let (tr, _clock, store) = tracker();
        tr.observe_person(&person(Proof::Oidc, "sub_1", "first@example.com"));
        // Same person, changed email snapshot: still one entry.
        tr.observe_person(&person(Proof::Oidc, "sub_1", "second@example.com"));
        assert_eq!(rows(&store).len(), 1);
    }
}
