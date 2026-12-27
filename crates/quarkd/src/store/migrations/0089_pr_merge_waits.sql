-- Why automatic merging waits on a pull request, kept so the reason and
-- when it started survive a quarkd restart and a long hold is not
-- reported to the coordinator a second time. One row per pull request;
-- `from_sha` is the head a brought-up-to-date wait was rebased from.
CREATE TABLE pr_merge_waits (
    pull_request_id TEXT PRIMARY KEY,
    head_sha TEXT,
    from_sha TEXT,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    since TEXT NOT NULL,
    until TEXT
);
-- Whether the coordinator was told of a wait for a given head, kept
-- apart from the wait row itself: the wait can go (its checks ran
-- again on the same commit, say) while the telling must not repeat.
CREATE TABLE pr_merge_wait_reports (
    pull_request_id TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    reported_at TEXT NOT NULL,
    PRIMARY KEY (pull_request_id, head_sha)
);
