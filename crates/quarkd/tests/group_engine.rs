#![allow(clippy::duplicate_mod)]
//! Each included file declares its own `mod common` / `mod fake`, so the
//! same file is loaded once per module; that is intended.
//! Grouped quarkd integration tests: chat, coordinator, dispatch, failover, home_upgrade, native_engine, remote_core, review_loop, sessions.rs
//!
//! Each file is included as its own module, unchanged, so helpers and
//! `mod common` in one file do not clash with another's. See
//! `docs/development/README.md` (Tests) and the audit in the PR that
//! introduced the grouping. Files that set process-wide state stay
//! as their own `[[test]]` binary in `crates/quarkd/Cargo.toml`.

#[path = "chat.rs"]
mod chat;

#[path = "coordinator.rs"]
mod coordinator;

#[path = "dispatch.rs"]
mod dispatch;

#[path = "failover.rs"]
mod failover;

#[path = "home_upgrade.rs"]
mod home_upgrade;

#[path = "native_engine.rs"]
mod native_engine;

#[path = "remote_core.rs"]
mod remote_core;

#[path = "review_loop.rs"]
mod review_loop;

#[path = "sessions.rs"]
mod sessions;
