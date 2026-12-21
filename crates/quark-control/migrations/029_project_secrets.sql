-- Custom secrets (src/secrets.rs). An org's policy for its projects' custom
-- secrets: whether projects may keep any, whether a secret may put its real
-- value in the worker (not only at the Quark Cluster's edge), and which hosts
-- a secret may go to (`hosts` NULL: any) or never (`blocked`). No row: the
-- default, allowed at the edge only, to any host.
CREATE TABLE org_secret_policy (
    org_id     TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    allowed    BOOLEAN NOT NULL,
    value_mode BOOLEAN NOT NULL,
    hosts      TEXT[],
    blocked    TEXT[] NOT NULL DEFAULT '{}',
    set_by     TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- What a runtime's projects keep, never the values: an edge secret's value is
-- sealed at the Quark Cluster, a real-value one stays in the runtime. Kept so
-- the policy can be checked and the console can count them.
CREATE TABLE project_secrets (
    data_plane_id TEXT NOT NULL REFERENCES data_planes(id) ON DELETE CASCADE,
    project_id    TEXT NOT NULL,
    secret_id     TEXT NOT NULL,
    mode          TEXT NOT NULL CHECK (mode IN ('edge', 'value')),
    hosts         TEXT[] NOT NULL,
    set_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (data_plane_id, project_id, secret_id)
);
