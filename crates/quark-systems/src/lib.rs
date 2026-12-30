//! Neutral types for the Quark `/v1` API and its typed event stream.
//!
//! These types are the contract between `quarkd` and every client (the desktop
//! app today, generated web and mobile clients later). They use neutral names
//! only: no engine vocabulary leaks through here.
//!
//! Types live in one module per domain and are re-exported here, so callers
//! keep using `quark_systems::Task`. A new domain gets its own module rather
//! than growing an existing one.

mod account;
mod activity;
mod agent;
mod artifact;
mod attribution;
mod automation;
mod beads;
mod collection;
mod decision;
mod devices;
mod dispatch;
mod event;
mod harness;
mod host;
mod import;
mod issues;
mod memory;
mod metrics;
mod overview;
mod persona;
mod pr;
mod preferences;
mod process_only;
mod project;
mod project_bundle;
mod project_transfer;
mod review_loop;
mod service;
mod settings;
mod side_chat;
mod status;
mod task;
mod telemetry;
mod terminal;
mod transcript;

pub use account::*;
pub use activity::*;
pub use agent::*;
pub use artifact::*;
pub use attribution::*;
pub use automation::*;
pub use beads::*;
pub use collection::*;
pub use decision::*;
pub use devices::*;
pub use dispatch::*;
pub use event::*;
pub use harness::*;
pub use host::*;
pub use import::*;
pub use issues::*;
pub use memory::*;
pub use metrics::*;
pub use overview::*;
pub use persona::*;
pub use pr::*;
pub use preferences::*;
pub use process_only::*;
pub use project::*;
pub use project_bundle::*;
pub use project_transfer::*;
pub use review_loop::*;
pub use service::*;
pub use settings::*;
pub use side_chat::*;
pub use status::*;
pub use task::*;
pub use telemetry::*;
pub use terminal::*;
pub use transcript::*;

/// API version prefix every route is served under.
pub const API_VERSION: &str = "v1";
