-- A Cluster counts as deleted only once the Quark Cluster has confirmed it
-- gone. Until then it is `deleting`: Quark Cloud keeps asking, with a
-- growing wait, and the person can ask again. `deleted` is only ever set
-- from `deleting` (or, for a Cluster deployed by hand with no Quark Cluster
-- to ask, straight from `deleting` too).
ALTER TABLE data_planes DROP CONSTRAINT data_planes_status_check;
ALTER TABLE data_planes ADD CONSTRAINT data_planes_status_check
    CHECK (status IN ('pending', 'active', 'failed', 'deleting', 'deleted'));

-- How often Quark Cloud has asked the Quark Cluster to take this Cluster
-- away, and when last: the wait before the next ask grows from one minute
-- to one hour, and survives a restart because it lives here, not in memory.
ALTER TABLE data_planes ADD COLUMN IF NOT EXISTS delete_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE data_planes ADD COLUMN IF NOT EXISTS last_delete_attempt_at TIMESTAMPTZ;

-- An organisation whose deletion was asked for: the time it was marked
-- (null when it is not being deleted). Its Clusters are all `deleting`,
-- and the background round finishes the organisation once its last
-- Cluster is `deleted`. New Clusters are refused while it is set. A
-- Cluster made after the mark (only possible under an older version
-- that ignored it) makes the round clear the mark instead.
ALTER TABLE orgs ADD COLUMN IF NOT EXISTS deleting_since TIMESTAMPTZ;

-- Who is asking the Quark Cluster right now: an ask claims the Cluster
-- for 360 seconds, so a second ask does not count as a failed try.
ALTER TABLE data_planes ADD COLUMN IF NOT EXISTS delete_claimed_until TIMESTAMPTZ;

-- "Remove from Quark Cloud anyway": an instance administrator's way out
-- when a gateway is gone for good. Kept apart from data_planes, whose rows
-- go with their organisation, so the record outlives it: who did it, when,
-- and which Cluster id. No foreign keys: the people and the org may be gone.
CREATE TABLE IF NOT EXISTS removed_clusters (
    data_plane      TEXT PRIMARY KEY,
    org_id          TEXT NOT NULL,
    removed_by      TEXT NOT NULL,
    delete_attempts INTEGER NOT NULL DEFAULT 0,
    removed_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
