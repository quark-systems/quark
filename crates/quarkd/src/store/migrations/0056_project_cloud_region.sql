-- The AWS region a Project's agents use in its cloud account; NULL takes
-- the account's default (Quark Cloud's: the Cluster's own region in its own
-- account, the deployment's default elsewhere).

ALTER TABLE project_cloud_accounts ADD COLUMN region TEXT;
