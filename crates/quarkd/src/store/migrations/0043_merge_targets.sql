-- The branches a Project's pull requests may merge into besides each
-- repository's default branch, mirrored from the Project's merge_targets
-- (kept in projects.spec) so the PR center's queries can read them.
-- `repo` is the forge path (`owner/repo`), or '' for every repo of the
-- Project. `allowed` is 0 for a row that only carries a standing approval
-- override (such as one for the default branch). `standing_approval` is
-- NULL when the branch follows the Project's own setting.

CREATE TABLE merge_targets (
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repo              TEXT NOT NULL,
    branch            TEXT NOT NULL,
    allowed           INTEGER NOT NULL,
    standing_approval INTEGER,
    PRIMARY KEY (project_id, repo, branch)
);
