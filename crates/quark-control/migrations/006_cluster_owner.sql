-- Who made a Cluster, for the console's Owner column. Clusters made before
-- this, and by the deployer's command line, have none.
ALTER TABLE data_planes ADD COLUMN created_by TEXT REFERENCES users(id) ON DELETE SET NULL;
