-- Why automatic merging waits on a pull request, kept so the reason and
-- when it started survive a quarkd restart and a long hold is not
-- reported to the coordinator a second time. One row per pull request;
-- `reported` is whether the coordinator was told of this head and kind.
CREATE TABLE pr_merge_waits (
    pull_request_id TEXT PRIMARY KEY,
    head_sha TEXT,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    since TEXT NOT NULL,
    until TEXT,
    reported INTEGER NOT NULL DEFAULT 0
);
