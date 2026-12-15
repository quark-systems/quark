-- The cloud account a Project's agents use on a Quark Cluster: one of its
-- owner's org's accounts (Quark Cloud's ids, as aws_...). Its workers get
-- short-lived credentials for it from this core; no row means none.

CREATE TABLE project_cloud_accounts (
    project_id  TEXT PRIMARY KEY,
    account_id  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
