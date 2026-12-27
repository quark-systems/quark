-- What a write sent with an Idempotency-Key answered, so that a client that
-- never saw the answer (a phone that lost its network) can send it again and
-- get that answer instead of doing it twice. Kept for a week.
CREATE TABLE request_answers (
    key         TEXT PRIMARY KEY,
    -- SHA-256 of the request's path and body: a key names one request.
    fingerprint TEXT NOT NULL,
    status      INTEGER NOT NULL,
    body        BLOB NOT NULL,
    created_at  TEXT NOT NULL
);
CREATE INDEX request_answers_by_age ON request_answers (created_at);
