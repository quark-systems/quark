-- Dependencies between issues in two Projects (quark#614): `issue_id` in
-- `project_id` depends on `depends_on_issue` in `depends_on_project`. A
-- split records the dependencies it cut; the Project on the other side may
-- live on another host, so there is no foreign key.
CREATE TABLE project_links (
    project_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    depends_on_project TEXT NOT NULL,
    depends_on_issue TEXT NOT NULL,
    kind TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, issue_id, depends_on_project, depends_on_issue)
);
CREATE INDEX project_links_by_blocker ON project_links (depends_on_project, depends_on_issue);
