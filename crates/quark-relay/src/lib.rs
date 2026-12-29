//! The relay: how quarkd reaches a remote worker machine without SSH
//! (`docs/engine/remote-workers.md`, "The relay").
//!
//! quarkd starts `quark-relay serve` on the machine through one long-lived
//! **carrier** command (`boxd machine exec …`, or `ssh -T host …`) and
//! speaks [`frame`]s over its stdin and stdout. Over that one stream it runs
//! commands ([`Link::exec`], wrapped as the [`RelayRuntime`]
//! `quark_runtime::Exec`, so tmux sessions and file helpers work unchanged)
//! and joins workers' connections to the relay's local listen port to
//! quarkd's own loopback port, which replaces an SSH reverse tunnel.
//!
//! Both sides ping every [`client::PING_EVERY`]; a link silent for
//! [`client::PING_DEAD`] is over, and quarkd starts a new one. Sessions on
//! the machine live in tmux and outlast any link.

pub mod accept;
pub mod bob;
pub mod client;
pub mod conversation;
pub mod dial;
pub mod frame;
pub mod memory;
pub mod opencode;
pub mod opencode_jobs;
pub mod opencode_server;
pub mod opencode_session;
pub mod opencode_settle;
pub mod prepare;
mod runtime;
pub mod server;
pub mod worktree;

pub use client::Link;
pub use runtime::RelayRuntime;
