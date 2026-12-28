#![allow(clippy::duplicate_mod)]
//! Each included file declares its own `mod common` / `mod fake`, so the
//! same file is loaded once per module; that is intended.
//! Grouped quarkd integration tests: automation, board, classifier_key, harnesses, project_repos, side_chats.rs
//!
//! Each file is included as its own module, unchanged, so helpers and
//! `mod common` in one file do not clash with another's. See
//! `docs/development/README.md` (Tests) and the audit in the PR that
//! introduced the grouping. Files that set process-wide state stay
//! as their own `[[test]]` binary in `crates/quarkd/Cargo.toml`.

#[path = "automation.rs"]
mod automation;

#[path = "board.rs"]
mod board;

#[path = "classifier_key.rs"]
mod classifier_key;

#[path = "harnesses.rs"]
mod harnesses;

#[path = "project_repos.rs"]
mod project_repos;

#[path = "side_chats.rs"]
mod side_chats;

#[path = "secret_audit.rs"]
mod secret_audit;
