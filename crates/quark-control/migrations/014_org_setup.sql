-- Where an org's admins are in setting it up, for the console's Home: the
-- steps the console can't tell from the org itself (agents reviewed, inviting
-- skipped). GitHub, invitations and projects are read from their own tables.
CREATE TABLE org_setup (
    org_id         TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    agents_chosen  BOOLEAN NOT NULL DEFAULT false,
    invite_skipped BOOLEAN NOT NULL DEFAULT false
);
