-- The review loop's rounds: one verdict per head of a pull request.
CREATE TABLE review_rounds (
    id              TEXT PRIMARY KEY,
    pull_request_id TEXT NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    number          INTEGER NOT NULL,
    head_sha        TEXT NOT NULL,
    -- What the head changes, without line numbers: equal before and after a
    -- rebase that resolved nothing. NULL when it could not be read.
    patch_id        TEXT,
    carried         INTEGER NOT NULL DEFAULT 0,
    state           TEXT NOT NULL,
    stages          TEXT NOT NULL DEFAULT '[]',
    report_url      TEXT,
    error           TEXT,
    -- How often this head was tried; more than once only after an error.
    tries           INTEGER NOT NULL DEFAULT 1,
    started_at      TEXT NOT NULL,
    completed_at    TEXT,
    UNIQUE (pull_request_id, head_sha)
);
