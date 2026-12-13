-- Clusters made before Quark Cloud recorded who made them (006): the org's
-- first admin, who made it then (a personal Cluster on their first visit).
UPDATE data_planes d
   SET created_by = (SELECT m.user_id FROM memberships m
                      WHERE m.org_id = d.org_id AND m.role = 'admin'
                      ORDER BY m.created_at LIMIT 1)
 WHERE d.created_by IS NULL;
