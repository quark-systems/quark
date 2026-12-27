//! Devices signed in to the hosted listener, and the codes they sign in with
//! ([`crate::pairing`]). Only hashes of tokens and codes are kept.

use rusqlite::{params, OptionalExtension};

use super::{Result, Store};

/// A device's row: everything but its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    /// `phone`, `tablet`, `desktop`, `cli` or `browser`.
    pub kind: String,
    pub paired_at: String,
    pub last_seen_at: String,
}

const SELECT: &str = "SELECT id, name, kind, paired_at, last_seen_at FROM paired_devices";

fn row_from(r: &rusqlite::Row) -> rusqlite::Result<DeviceRow> {
    Ok(DeviceRow {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        paired_at: r.get(3)?,
        last_seen_at: r.get(4)?,
    })
}

impl Store {
    /// Every signed-in device, the latest used first.
    pub fn paired_devices(&self) -> Result<Vec<DeviceRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!("{SELECT} ORDER BY last_seen_at DESC, id"))?;
            let rows = stmt.query_map([], row_from)?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }

    pub fn paired_device(&self, id: &str) -> Result<Option<DeviceRow>> {
        self.read(|c| {
            Ok(
                c.query_row(&format!("{SELECT} WHERE id = ?1"), [id], row_from)
                    .optional()?,
            )
        })
    }

    pub fn paired_device_by_token(&self, token_hash: &str) -> Result<Option<DeviceRow>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("{SELECT} WHERE token_hash = ?1"),
                [token_hash],
                row_from,
            )
            .optional()?)
        })
    }

    pub fn paired_device_seen(&self, id: &str, at: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "UPDATE paired_devices SET last_seen_at = ?2 WHERE id = ?1",
                [id, at],
            )?;
            Ok(())
        })
    }

    /// Ends a device's sign-in, and the notifications it registered for with
    /// it. False when there is none by that id.
    pub fn delete_paired_device(&self, id: &str) -> Result<bool> {
        self.write(|tx, _events| {
            tx.execute("DELETE FROM devices WHERE paired_device = ?1", [id])?;
            Ok(tx.execute("DELETE FROM paired_devices WHERE id = ?1", [id])? > 0)
        })
    }

    /// Keeps a code's hash until `expires_at`, and drops the codes that ran
    /// out before `now`.
    pub fn add_pairing_code(&self, code_hash: &str, expires_at: &str, now: &str) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute("DELETE FROM pairing_codes WHERE expires_at <= ?1", [now])?;
            tx.execute(
                "INSERT INTO pairing_codes (code_hash, expires_at) VALUES (?1, ?2)",
                [code_hash, expires_at],
            )?;
            Ok(())
        })
    }

    /// Spends a code on `device`, whose token hashes to `token_hash`: both or
    /// neither. False when the code is unknown, used or out of time.
    pub fn pair_device(
        &self,
        code_hash: &str,
        device: &DeviceRow,
        token_hash: &str,
    ) -> Result<bool> {
        self.write(|tx, _events| {
            let spent = tx.execute(
                "DELETE FROM pairing_codes WHERE code_hash = ?1 AND expires_at > ?2",
                [code_hash, device.paired_at.as_str()],
            )?;
            if spent == 0 {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO paired_devices (id, name, kind, token_hash, paired_at, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    device.id,
                    device.name,
                    device.kind,
                    token_hash,
                    device.paired_at,
                    device.last_seen_at
                ],
            )?;
            Ok(true)
        })
    }
}
