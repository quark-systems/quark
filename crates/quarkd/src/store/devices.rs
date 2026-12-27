//! The iPhones and iPads this quarkd notifies itself ([`crate::own_push`]).

use quark_systems::{NotifiedDevice, RegisterDevice};
use rusqlite::params;

use super::{Result, Store};
use crate::now_rfc3339;

/// More than one person has. Past it the one seen longest ago goes.
const MOST: i64 = 20;

impl Store {
    /// Notifies this device from now on, or at its new token, until the sign-in
    /// `paired` it called with ends. Its id.
    pub fn register_device(&self, d: &RegisterDevice, paired: Option<&str>) -> Result<String> {
        let token = d.push_token.to_ascii_lowercase();
        let name: String = d.name.trim().chars().take(80).collect();
        self.write(|tx, _events| {
            // The app was installed again: the same device with a new key.
            tx.execute(
                "DELETE FROM devices WHERE push_token = ?1 AND public_key <> ?2",
                params![token, d.public_key],
            )?;
            let id = tx.query_row(
                "INSERT INTO devices (id, public_key, push_token, sandbox, name, registered_at, seen_at, paired_device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
                 ON CONFLICT(public_key) DO UPDATE
                 SET push_token = ?3, sandbox = ?4, name = ?5, seen_at = ?6, paired_device = ?7
                 RETURNING id",
                params![
                    format!("dev_{}", uuid::Uuid::now_v7().simple()),
                    d.public_key,
                    token,
                    d.sandbox,
                    name,
                    now_rfc3339(),
                    paired
                ],
                |r| r.get(0),
            )?;
            tx.execute(
                "DELETE FROM devices WHERE id NOT IN
                 (SELECT id FROM devices ORDER BY seen_at DESC, rowid DESC LIMIT ?1)",
                [MOST],
            )?;
            Ok(id)
        })
    }

    /// The devices, as people see them: without what reaches them.
    pub fn list_devices(&self) -> Result<Vec<NotifiedDevice>> {
        self.read(|c| {
            let mut q = c.prepare(
                "SELECT id, name, registered_at, seen_at FROM devices ORDER BY registered_at",
            )?;
            let rows = q.query_map([], |r| {
                Ok(NotifiedDevice {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    registered_at: r.get(2)?,
                    seen_at: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// The devices as notifications reach them.
    pub fn push_devices(&self) -> Result<Vec<quark_apns::Device>> {
        self.read(|c| {
            let mut q = c.prepare("SELECT id, push_token, sandbox, public_key FROM devices")?;
            let rows = q.query_map([], |r| {
                Ok(quark_apns::Device {
                    id: r.get(0)?,
                    push_token: r.get(1)?,
                    sandbox: r.get(2)?,
                    public_key: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Notifies it no more. Whether it was there.
    pub fn forget_device(&self, id: &str) -> Result<bool> {
        self.write(|tx, _events| Ok(tx.execute("DELETE FROM devices WHERE id = ?1", [id])? > 0))
    }

    /// Apple says the app is gone from there, unless it came back at another
    /// token meanwhile.
    pub fn drop_device(&self, id: &str, push_token: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "DELETE FROM devices WHERE id = ?1 AND push_token = ?2",
                params![id, push_token],
            )?;
            Ok(())
        })
    }
}
