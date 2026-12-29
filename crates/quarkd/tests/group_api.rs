#![allow(clippy::duplicate_mod)]
//! Each included file declares its own `mod common` / `mod fake`, so the
//! same file is loaded once per module; that is intended.
//! Grouped quarkd integration tests: accounts, api, artifacts, memory, transcripts.rs
//!
//! Each file is included as its own module, unchanged, so helpers and
//! `mod common` in one file do not clash with another's. See
//! `docs/development/README.md` (Tests) and the audit in the PR that
//! introduced the grouping. Files that set process-wide state stay
//! as their own `[[test]]` binary in `crates/quarkd/Cargo.toml`.

#[path = "accounts.rs"]
mod accounts;

#[path = "api.rs"]
mod api;

#[path = "attribution.rs"]
mod attribution;

#[path = "artifacts.rs"]
mod artifacts;

#[path = "memory.rs"]
mod memory;

#[path = "transcripts.rs"]
mod transcripts;
