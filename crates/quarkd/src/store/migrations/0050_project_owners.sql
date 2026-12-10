-- The person accountable for a Project's commits: they are authored and
-- committed as them. Set on a data plane from the GitHub account in the
-- caller's token, when they create the Project or take it over.

CREATE TABLE project_owners (
    project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL,
    name        TEXT NOT NULL,
    email       TEXT NOT NULL,
    github      TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
