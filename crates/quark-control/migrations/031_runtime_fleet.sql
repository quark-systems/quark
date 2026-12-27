-- What a runtime's core last said about its worker hosts and workers, for the
-- instance admin's live map (runtime_map.rs): names, states and use, never
-- content. One row per runtime, replaced by each heartbeat.
CREATE TABLE runtime_fleet (
    data_plane_id TEXT PRIMARY KEY REFERENCES data_planes(id) ON DELETE CASCADE,
    report        JSONB NOT NULL,
    reported_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
