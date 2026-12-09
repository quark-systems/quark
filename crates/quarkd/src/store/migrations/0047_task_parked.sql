-- When the task's worker was parked (stopped while it waited, to be woken
-- when needed); NULL while it is not.

ALTER TABLE tasks ADD COLUMN parked_at TEXT;
