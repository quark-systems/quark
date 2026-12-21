-- A Project's custom secrets ([`crate::project_secrets`]): keys its tools
-- read from a variable, such as HF_TOKEN. The value is never here: on this
-- machine it is in the Keychain, on a Quark Cluster at its edge (mode
-- 'edge') or in the core's secret store (mode 'value'). `hosts` is a JSON
-- list of the hosts it goes to; `hint` its last 4 characters.

CREATE TABLE project_secrets (
    id          TEXT PRIMARY KEY,
    project_id  TEXT NOT NULL,
    name        TEXT NOT NULL,
    env         TEXT NOT NULL,
    hosts       TEXT NOT NULL DEFAULT '[]',
    header      TEXT NOT NULL DEFAULT '',
    prefix      TEXT NOT NULL DEFAULT '',
    mode        TEXT NOT NULL CHECK (mode IN ('edge', 'value')),
    hint        TEXT NOT NULL,
    set_at      TEXT NOT NULL,
    UNIQUE (project_id, env)
);
