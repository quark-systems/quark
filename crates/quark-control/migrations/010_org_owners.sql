-- An org's owners: admins who may also name the org, change its slug, make or
-- remove owners and delete it. An org always keeps at least one. Clusters see
-- an owner as an admin; ownership is Quark Cloud's alone.
ALTER TABLE memberships ADD COLUMN owner BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE memberships ADD CONSTRAINT owner_is_admin CHECK (NOT owner OR role = 'admin');

-- Each org's earliest admin becomes its owner.
UPDATE memberships m SET owner = true
  FROM (SELECT DISTINCT ON (org_id) org_id, user_id FROM memberships
         WHERE role = 'admin' ORDER BY org_id, created_at, user_id) first
 WHERE m.org_id = first.org_id AND m.user_id = first.user_id;

-- The org's name in its links: lower case letters, digits and dashes.
ALTER TABLE orgs ADD COLUMN slug TEXT;
WITH base AS (
  SELECT id, created_at,
         COALESCE(NULLIF(trim(BOTH '-' FROM regexp_replace(lower(name), '[^a-z0-9]+', '-', 'g')), ''), 'org') AS s
    FROM orgs
), ranked AS (
  SELECT id, s, row_number() OVER (PARTITION BY s ORDER BY created_at, id) AS n FROM base
)
UPDATE orgs o SET slug = CASE WHEN r.n = 1 THEN left(r.s, 39)
                              ELSE left(r.s, 32) || '-' || right(o.id, 6) END
  FROM ranked r WHERE r.id = o.id;
ALTER TABLE orgs ALTER COLUMN slug SET NOT NULL;
CREATE UNIQUE INDEX orgs_slug ON orgs(slug);
