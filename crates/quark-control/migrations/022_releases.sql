-- Quark Cloud releases: one row per deploy that changed what runs
-- (deploy/k8s/scripts/eks.py), recorded by quark-control when it starts with
-- QUARK_CONTROL_RELEASE. A row never changes once written.
CREATE TABLE cloud_releases (
    id          TEXT PRIMARY KEY,              -- 2026.12.17.1: UTC date, then a counter
    version     TEXT NOT NULL,                 -- the build (crates/quark-build), 0.5.0+51.gdefcd16d17d2
    commit      TEXT NOT NULL,                 -- the full commit hash it was built from
    previous    TEXT,                          -- the release it replaced
    deployed_at TIMESTAMPTZ NOT NULL,
    deployed_by TEXT,
    hotfix      BOOLEAN NOT NULL DEFAULT false, -- built from a commit not on main
    changes     JSONB NOT NULL DEFAULT '[]',   -- [{pr, title}] merged since previous
    images      JSONB NOT NULL DEFAULT '{}',   -- {repo: image@digest}
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX cloud_releases_deployed ON cloud_releases (deployed_at DESC);
