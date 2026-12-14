-- How long each Cluster's core was awake, by UTC day. A core heartbeats every
-- minute only while it is awake (an asleep core is frozen), so each heartbeat
-- adds the time since the one before, capped so a wake after a long sleep adds
-- no more than a beat. What it costs is awake time; asleep is storage only.
CREATE TABLE data_plane_usage (
    data_plane_id TEXT NOT NULL REFERENCES data_planes(id) ON DELETE CASCADE,
    day           DATE NOT NULL,
    awake_seconds INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (data_plane_id, day)
);
