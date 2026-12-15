-- An org's issue trackers (Connections): Jira at the org's site, Linear for
-- its workspace. People sign in to them as themselves; Quark Cloud keeps no
-- token, only which tracker each person signed in to and a hint, and the
-- Quark Cluster's edge adds the token to their runtimes' requests to `site`.
CREATE TABLE org_trackers (
    org_id TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    kind   TEXT NOT NULL CHECK (kind IN ('jira', 'linear')),
    -- Jira: the site's host (`acme.atlassian.net`); Linear: the workspace's
    -- URL key (`acme`).
    site   TEXT NOT NULL,
    set_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, kind)
);

CREATE TABLE person_trackers (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind    TEXT NOT NULL CHECK (kind IN ('jira', 'linear')),
    hint    TEXT NOT NULL, -- the token's last four characters
    -- Jira: the Atlassian account's email the token belongs to.
    email   TEXT,
    set_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, kind)
);

-- Which tracker each project in a runtime uses, as its core reports it.
ALTER TABLE runtime_projects ADD COLUMN tracker TEXT;
