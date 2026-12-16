//! App-wide preferences, in one row. A database with no row reads as the
//! defaults, so an upgrade needs nothing written.

use quark_systems::{Preferences, UpdatePreferences};
use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

impl Store {
    /// The preferences, or their defaults when none are set.
    pub fn preferences(&self) -> Result<Preferences> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT group_by_collection FROM preferences WHERE id = 1",
                [],
                |r| {
                    Ok(Preferences {
                        group_by_collection: r.get(0)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
        })
    }

    /// Changes the preferences named, leaving the rest as they are.
    pub fn set_preferences(&self, input: UpdatePreferences) -> Result<Preferences> {
        self.write(|tx, _events| {
            let mut prefs = tx
                .query_row(
                    "SELECT group_by_collection FROM preferences WHERE id = 1",
                    [],
                    |r| {
                        Ok(Preferences {
                            group_by_collection: r.get(0)?,
                        })
                    },
                )
                .optional()?
                .unwrap_or_default();
            if let Some(on) = input.group_by_collection {
                prefs.group_by_collection = on;
            }
            tx.execute(
                "INSERT INTO preferences (id, group_by_collection, updated_at)
                 VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET group_by_collection = ?1, updated_at = ?2",
                params![prefs.group_by_collection, now_rfc3339()],
            )?;
            Ok(prefs)
        })
    }
}

impl Store {
    /// The telemetry level the person chose; off when none is set.
    pub fn telemetry_level(&self) -> Result<quark_systems::TelemetryLevel> {
        self.read(|c| {
            let level: Option<String> = c
                .query_row(
                    "SELECT telemetry_level FROM preferences WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(level
                .and_then(|l| quark_systems::TelemetryLevel::parse(&l))
                .unwrap_or_default())
        })
    }

    /// Stores the telemetry level the person chose.
    pub fn set_telemetry_level(&self, level: quark_systems::TelemetryLevel) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "INSERT INTO preferences (id, telemetry_level, updated_at)
                 VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET telemetry_level = ?1, updated_at = ?2",
                params![level.as_str(), now_rfc3339()],
            )?;
            Ok(())
        })
    }
}
