-- Heads Quark itself rebased and pushed, old head to new head, per pull
-- request. A worktree still on an old head holds nothing past the new
-- one: the rebase was Quark's, not work left behind. Kept in order, so
-- a chain (A to B to C) exempts a worktree at A or B.
CREATE TABLE pr_rebases (
    pull_request_url TEXT NOT NULL,
    from_sha TEXT NOT NULL,
    to_sha TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    PRIMARY KEY (pull_request_url, from_sha, to_sha)
);
