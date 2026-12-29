-- How long the audit log is kept, and what age-based deletion has
-- removed. Additive only, so an older quarkd still opens the database
-- and ignores both.
--
-- `audit_log_retention_days` is the whole Quark's period, in days:
-- 365 by default (an existing row is given 365), 30 to 3650 allowed.
-- NULL means keep everything. The column is written only through
-- `Store::change_audit_retention`, which also records the change in
-- `audit_log`; a value outside the allowed range (only reachable by
-- editing the database by hand) means delete nothing.
ALTER TABLE preferences ADD COLUMN audit_log_retention_days INTEGER
    DEFAULT 365
    CHECK (audit_log_retention_days IS NULL
           OR audit_log_retention_days BETWEEN 30 AND 3650);

-- Age-based deletion pre-filters `secret_audit` by `ts` text (one
-- day beyond the cutoff, then exact time comparison), so it too
-- needs a `ts` index; `audit_log` already has `audit_log_ts`.
CREATE INDEX IF NOT EXISTS secret_audit_ts ON secret_audit (ts);

-- The prune checkpoint: what deletion by age has removed, in total.
-- One row, id 1. `max_deleted_seq` is the highest `seq` deleted,
-- `latest_deleted_ts` the newest entry (by time) deleted, and
-- `total_deleted` how many `audit_log` rows have been deleted in all.
-- No person is kept here. A hole in `seq` at or below
-- `max_deleted_seq` is explained by deletion; one above it is not.
CREATE TABLE IF NOT EXISTS audit_log_prune (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    max_deleted_seq INTEGER NOT NULL,
    latest_deleted_ts TEXT NOT NULL,
    total_deleted INTEGER NOT NULL,
    pruned_at TEXT NOT NULL
);
