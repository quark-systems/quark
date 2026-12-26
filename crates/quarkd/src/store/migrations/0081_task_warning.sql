-- A non-fatal launch warning for the task's current worker, such as a
-- harness that may stop to ask before work outside its worktree, or a
-- prepare being retried; NULL while the launch had none. `warning_kind`
-- says which: `launch` (the worker started but may pause) or `retry`
-- (a prepare is being retried before any worker started).

ALTER TABLE tasks ADD COLUMN warning TEXT;
ALTER TABLE tasks ADD COLUMN warning_kind TEXT;
