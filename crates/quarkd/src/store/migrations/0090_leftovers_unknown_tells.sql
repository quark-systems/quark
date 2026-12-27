-- Pull requests whose leftovers could not be told about after a
-- merge, told to the coordinator once, so a restart does not look
-- at them again or report a second time. Kept apart from
-- `host_unasked_tells`, which records a host that could not be
-- asked about an open pull request: a pull request told there may
-- still land with known leftovers, which must be looked at.
CREATE TABLE leftovers_unknown_tells (
    pull_request_id TEXT PRIMARY KEY,
    told_at TEXT NOT NULL
);
