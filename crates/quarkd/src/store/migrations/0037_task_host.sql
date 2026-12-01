-- The worker host a task runs on; NULL for this machine.

ALTER TABLE tasks ADD COLUMN host TEXT;
