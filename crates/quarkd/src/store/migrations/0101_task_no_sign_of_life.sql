-- When the task's worker last showed a sign of life, as an RFC 3339
-- string, while it is quiet past the fleet check's limit. Decided by
-- the fleet check and refreshed from its snapshots; older rows read
-- as absent.
ALTER TABLE tasks ADD COLUMN no_sign_of_life_since TEXT;
