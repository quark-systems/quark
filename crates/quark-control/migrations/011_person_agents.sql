-- A person's own agent sign-ins (a Claude token, a Kiro or Bob key): which
-- kinds, never the keys. The Quark Cluster keeps each key sealed at its edge
-- and adds it to the requests of the project runtimes the person owns, so it
-- is in neither a runtime nor Quark Cloud.
CREATE TABLE person_agents (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind    TEXT NOT NULL,
    hint    TEXT NOT NULL, -- the key's last four characters, to tell keys apart
    set_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, kind)
);
