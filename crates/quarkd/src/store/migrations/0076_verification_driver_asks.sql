-- What the review loop asked a Project's coordinator about its verification
-- drivers, once for each repo: to have one made ('create') and to keep one
-- current ('maintain', a weekly trigger rule).
CREATE TABLE verification_driver_asks (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repo       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    asked_at   TEXT NOT NULL,
    PRIMARY KEY (project_id, repo, kind)
);
