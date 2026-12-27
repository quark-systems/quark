#![allow(clippy::duplicate_mod)]
//! Each included file declares its own `mod common` / `mod fake`, so the
//! same file is loaded once per module; that is intended.
//! Grouped quarkd integration tests: activity, hosts, metrics, overview, personas, selfhost, settings, version.rs
//!
//! Each file is included as its own module, unchanged, so helpers and
//! `mod common` in one file do not clash with another's. See
//! `docs/development/README.md` (Tests) and the audit in the PR that
//! introduced the grouping. Files that set process-wide state stay
//! as their own `[[test]]` binary in `crates/quarkd/Cargo.toml`.

#[path = "activity.rs"]
mod activity;

#[path = "hosts.rs"]
mod hosts;

#[path = "metrics.rs"]
mod metrics;

#[path = "overview.rs"]
mod overview;

#[path = "personas.rs"]
mod personas;

#[path = "selfhost.rs"]
mod selfhost;

#[path = "settings.rs"]
mod settings;

#[path = "version.rs"]
mod version;
