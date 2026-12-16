//! Every event Quark sends, built only from typed values. A new event or
//! property goes here and in `docs/configuration/telemetry.md` in the same change.

use quark_systems::TelemetryLevel;
use serde_json::{Map, Value};

use crate::props;

/// One event, ready to capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub(crate) name: &'static str,
    /// The lowest level that sends it.
    pub(crate) level: TelemetryLevel,
    pub(crate) properties: Map<String, Value>,
    /// Sent under this id instead of the install's (a Quark Cloud user).
    pub(crate) distinct_id: Option<String>,
}

impl Event {
    fn usage(name: &'static str, properties: Map<String, Value>) -> Self {
        Self {
            name,
            level: TelemetryLevel::Usage,
            properties,
            distinct_id: None,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn properties(&self) -> &Map<String, Value> {
        &self.properties
    }

    /// Sends the event as a Quark Cloud user, grouped under their org.
    pub fn for_cloud_user(mut self, user_id: &str, org_id: Option<&str>) -> Self {
        self.distinct_id = Some(user_id.to_owned());
        if let Some(org) = org_id {
            self.properties
                .insert("$groups".into(), serde_json::json!({ "org": org }));
        }
        self
    }
}

/// quarkd started.
pub fn daemon_started() -> Event {
    Event::usage("daemon_started", props([]))
}

/// The telemetry level changed. Sent at the new level, so turning
/// telemetry off sends nothing.
pub fn telemetry_level_changed(from: TelemetryLevel, to: TelemetryLevel) -> Event {
    Event::usage(
        "telemetry_level_changed",
        props([("from", from.as_str().into()), ("to", to.as_str().into())]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_users_send_under_their_id_and_org() {
        let e = daemon_started().for_cloud_user("usr_1", Some("org_1"));
        assert_eq!(e.distinct_id.as_deref(), Some("usr_1"));
        assert_eq!(e.properties["$groups"]["org"], "org_1");
    }
}
