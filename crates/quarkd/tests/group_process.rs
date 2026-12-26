#![allow(clippy::duplicate_mod)]
//! Each included file declares its own `mod common` / `mod fake`, so the
//! same file is loaded once per module; that is intended.
//! Grouped quarkd integration tests: firstmate_import, gh, git_shim, hosted, hosted_startup, ptyd, secrets, startup_notice.rs
//!
//! Each file is included as its own module, unchanged, so helpers and
//! `mod common` in one file do not clash with another's. See
//! `docs/development/README.md` (Tests) and the audit in the PR that
//! introduced the grouping. Files that set process-wide state stay
//! as their own `[[test]]` binary in `crates/quarkd/Cargo.toml`.

#[path = "firstmate_import.rs"]
mod firstmate_import;

#[path = "gh.rs"]
mod gh;

#[path = "git_shim.rs"]
mod git_shim;

#[path = "hosted.rs"]
mod hosted;

#[path = "hosted_startup.rs"]
mod hosted_startup;

#[path = "ptyd.rs"]
mod ptyd;

#[path = "secrets.rs"]
mod secrets;

#[path = "startup_notice.rs"]
mod startup_notice;
