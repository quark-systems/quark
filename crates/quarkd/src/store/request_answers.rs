//! Answers kept for writes sent with an `Idempotency-Key`
//! (`crate::api::idempotency`).

use rusqlite::{params, OptionalExtension};

use super::{Result, Store};
use crate::now_rfc3339;

/// What a request answered the first time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestAnswer {
    pub fingerprint: String,
    pub status: u16,
    pub body: Vec<u8>,
}

impl Store {
    /// The answer kept under `key`.
    pub fn request_answer(&self, key: &str) -> Result<Option<RequestAnswer>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT fingerprint, status, body FROM request_answers WHERE key = ?1",
                [key],
                |r| {
                    Ok(RequestAnswer {
                        fingerprint: r.get(0)?,
                        status: r.get(1)?,
                        body: r.get(2)?,
                    })
                },
            )
            .optional()?)
        })
    }

    /// Keeps `answer` under `key` and drops the ones made before `expired`.
    pub fn keep_request_answer(
        &self,
        key: &str,
        answer: &RequestAnswer,
        expired: &str,
    ) -> Result<()> {
        self.write(|tx, _events| {
            tx.execute(
                "DELETE FROM request_answers WHERE created_at < ?1",
                [expired],
            )?;
            tx.execute(
                "INSERT INTO request_answers (key, fingerprint, status, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(key) DO NOTHING",
                params![
                    key,
                    answer.fingerprint,
                    answer.status,
                    answer.body,
                    now_rfc3339()
                ],
            )?;
            Ok(())
        })
    }
}
