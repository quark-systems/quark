-- The latest quota reading of a runtime's owner's own agent sign-ins, as its
-- core last reported them: shown with the sign-in on Your agents.
CREATE TABLE runtime_sign_in_quota (
    data_plane_id TEXT NOT NULL REFERENCES data_planes(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL,
    quota         JSONB NOT NULL,
    checked_at    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (data_plane_id, kind)
);
