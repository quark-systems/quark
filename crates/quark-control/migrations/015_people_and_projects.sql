-- What a runtime says of each project beyond its name: when it was made,
-- whether it is working or waiting on someone, when it last changed, the
-- agents it uses and its repositories' names. Null from an older core.
ALTER TABLE runtime_projects
    ADD COLUMN created_at   TEXT,
    ADD COLUMN activity     TEXT,
    ADD COLUMN last_active  TEXT,
    ADD COLUMN agents       TEXT[],
    ADD COLUMN repositories TEXT[];

-- Who an invitation was sent to, when it was made for an email address. A
-- label only: Quark Cloud knows nobody's email, so anyone with the link may
-- accept it.
ALTER TABLE invitations ADD COLUMN email TEXT;

-- When the person who owns a runtime leaves the org, it is stopped and kept
-- until this time, then may be deleted.
ALTER TABLE data_planes ADD COLUMN kept_until TIMESTAMPTZ;
