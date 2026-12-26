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
    /// The answer kept under `key`, unless it was made before `expired`.
    pub fn request_answer(&self, key: &str, expired: &str) -> Result<Option<RequestAnswer>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT fingerprint, status, body FROM request_answers
                 WHERE key = ?1 AND created_at >= ?2",
                [key, expired],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_answer_is_no_answer_and_makes_room_for_a_new_one() {
        let store = Store::open_in_memory().unwrap();
        let answer = |body: &str| RequestAnswer {
            fingerprint: "f".into(),
            status: 200,
            body: body.into(),
        };
        let (past, future) = ("2000-01-01T00:00:00Z", "9999-01-01T00:00:00Z");
        store
            .keep_request_answer("k", &answer("one"), past)
            .unwrap();
        assert_eq!(
            store.request_answer("k", past).unwrap(),
            Some(answer("one"))
        );
        // Nothing swept it yet, but its time is over.
        assert_eq!(store.request_answer("k", future).unwrap(), None);
        store
            .keep_request_answer("k", &answer("two"), future)
            .unwrap();
        assert_eq!(
            store.request_answer("k", past).unwrap(),
            Some(answer("two"))
        );
    }
}
