//! Product telemetry: how much of what Quark does is shared, and with whom.
//!
//! Telemetry is off unless the person turns it on. `usage` shares product
//! events and AI usage metadata (models, tokens, cost, timings, tool kinds),
//! never content. `content` adds prompts, outputs and tool input and output
//! on AI events, and unmasked screens in the app. Every event Quark can send
//! is listed in `docs/configuration/telemetry.md`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// How much is shared. Ordered: each level shares everything the one
/// before it does.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryLevel {
    /// Nothing is sent.
    #[default]
    Off,
    /// Product events and AI usage metadata; no content.
    Usage,
    /// Usage, plus prompts, outputs and tool input and output.
    Content,
}

impl TelemetryLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Usage => "usage",
            Self::Content => "content",
        }
    }

    /// Parses `off`, `usage` or `content`, and the common spellings of off
    /// and on (`0`, `false`, `no`; `1`, `true`, `yes` mean `usage`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" | "none" => Some(Self::Off),
            "usage" | "on" | "1" | "true" | "yes" => Some(Self::Usage),
            "content" => Some(Self::Content),
            _ => None,
        }
    }
}

/// Why the level the person chose is not the one in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryLimit {
    /// `DO_NOT_TRACK` is set in quarkd's environment.
    DoNotTrack,
    /// `QUARK_TELEMETRY` is set in quarkd's environment (on Quark Cloud,
    /// by the org's telemetry policy).
    Environment,
    /// The org's telemetry policy sets the level on this Quark Cloud
    /// runtime: the member's own choice within the org's floor and highest
    /// allowed level, or the org's default.
    Org,
    /// This build has no telemetry key (a build from source), and none is
    /// set with `QUARK_TELEMETRY_KEY`, so nothing can be sent.
    NoKey,
}

/// The telemetry setting and what is in effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TelemetryStatus {
    /// What the person chose.
    pub level: TelemetryLevel,
    /// What is in effect: `level`, changed by `limit` when there is one.
    pub effective: TelemetryLevel,
    /// Why `effective` differs from `level`.
    pub limit: Option<TelemetryLimit>,
    /// Where events go, e.g. `https://us.i.posthog.com`.
    pub host: String,
    /// The random id events are sent under. It names this install, not the
    /// person.
    pub install_id: String,
    /// The PostHog project key Quark Cloud gave this runtime, for the app it
    /// serves to send with. Absent elsewhere: a release build carries its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Change the telemetry level.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpdateTelemetry {
    pub level: TelemetryLevel,
}

/// An event as Quark recorded it, whether or not it was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TelemetryEvent {
    pub event: String,
    /// RFC 3339.
    pub at: String,
    #[schema(value_type = Object)]
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// `false` when it was only recorded here (no key, or the queue was
    /// full).
    pub sent: bool,
}
