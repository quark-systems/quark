-- A runtime's owner's own agent sign-ins that their agents refused, as its
-- core last reported them: what makes a sign-in "broken" on Your account.
CREATE TABLE runtime_refused_sign_ins (
    data_plane_id TEXT NOT NULL REFERENCES data_planes(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL,
    since         TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (data_plane_id, kind)
);
