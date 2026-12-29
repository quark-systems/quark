-- When a Cluster first became `deleting`: the instance alarm for a
-- deletion that keeps failing is timed from this, not from the last try
-- (which a retry moves). Set on becoming `deleting` and never cleared,
-- so it can be read only for rows still listed (never `deleted`).
ALTER TABLE data_planes ADD COLUMN IF NOT EXISTS deleting_since TIMESTAMPTZ;

-- Rows that are already `deleting` when this migration runs have no such
-- start recorded, so take the last try as the best stand-in, or now()
-- when there was none yet. A retry never moves it afterwards.
UPDATE data_planes SET deleting_since = COALESCE(last_delete_attempt_at, now())
 WHERE status = 'deleting' AND deleting_since IS NULL;
