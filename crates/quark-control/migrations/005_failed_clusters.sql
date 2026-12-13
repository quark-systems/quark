-- A Cluster the Quark Cluster couldn't make stays as `failed` instead of
-- vanishing, so the welcome page shows the failure and waits for the person to
-- try again rather than making a new Cluster on every refresh.
ALTER TABLE data_planes DROP CONSTRAINT data_planes_status_check;
ALTER TABLE data_planes ADD CONSTRAINT data_planes_status_check
    CHECK (status IN ('pending', 'active', 'failed', 'deleted'));
