-- The merge cooldown's epoch for one pull request: when it was first
-- seen out of draft on `head_sha`, so standing approval can wait out
-- the Project's cooldown without a restart losing or restarting it.
-- A head Quark itself rebased keeps the epoch (see `from_sha`); any
-- other new head restarts it. `since` is the epoch start in RFC 3339.
CREATE TABLE pr_merge_cooldowns (
    pull_request_id TEXT PRIMARY KEY,
    head_sha TEXT,
    from_sha TEXT,
    since TEXT NOT NULL
);
-- Reactions on a pull request as the forge last reported them, kept so
-- a named reviewer's thumbs up on the current head can end a cooldown
-- early after a quarkd restart. Replaced wholesale on each forge read
-- that reports reactions.
CREATE TABLE pr_reactions (
    pull_request_id TEXT NOT NULL,
    user TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT,
    PRIMARY KEY (pull_request_id, user, content)
);
-- Which inline review threads the forge last reported resolved,
-- keyed by the first comment's id. A thread answered this way (or
-- with a later reply) does not hold an automatic merge.
CREATE TABLE pr_thread_resolved (
    pull_request_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    resolved INTEGER NOT NULL,
    PRIMARY KEY (pull_request_id, thread_id)
);
