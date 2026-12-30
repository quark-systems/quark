//! The worker protocol: how a worker talks to the engine.
//!
//! A worker says one of four things (`report`, `ask`, `learned`, `done`),
//! publishes files to the Project's library (`artifact`, [`artifacts`]),
//! plus harness signals (`busy`, `turn_end`). Three transports carry them,
//! and every one ends in [`Recorder::receive`], which appends a
//! `worker.message` event to the [`quark_core::EventLog`] before answering:
//!
//! | Transport | Module | For |
//! |---|---|---|
//! | MCP tools over streamable HTTP | [`mcp`], [`http`] | harnesses that take an MCP server |
//! | Hook POSTs | [`hook`], [`http`] | harness hooks mapped by the manifest's `hooks.events` |
//! | Status file | [`file`] | harnesses with neither; the worker appends lines |
//!
//! A worker is addressed by its task and generation, both in the URL or the
//! file path quarkd hands it. The generation is a plain identifier: it
//! appears in folder names and logs. What identifies the caller is the
//! generation's access token, which travels only in the worker's
//! environment and is checked in constant time against the hash quarkd
//! keeps. A message naming an old generation is still recorded, then
//! refused so the old worker stops.
//!
//! Workers read the Project's memory through [`memory`]: an index in the
//! brief and the MCP `recall` tool, never the repo's own Beads database.
//!
//! The crate records messages only. Turning them into task transitions,
//! decisions and wakes belongs to the supervisor and coordinator slices.

pub mod artifacts;
pub mod file;
pub mod hook;
pub mod http;
pub mod mcp;
pub mod memory;
pub mod recorder;
pub mod search;

pub use artifacts::{ArtifactRequest, ArtifactSink, ArtifactSource};
pub use file::{
    parse_status_line, parse_status_line_in, pull_request_claims, pull_requests_named,
    repo_web_url, PullRequestClaim, StatusFile,
};
pub use hook::hook_message;
pub use http::router;
pub use mcp::McpServer;
pub use memory::ProjectMemory;
pub use recorder::{
    hash_token, token_matches, Binding, MemoryTasks, PreviousGeneration, Recorder, TaskDirectory,
    WorkerIdentity,
};
