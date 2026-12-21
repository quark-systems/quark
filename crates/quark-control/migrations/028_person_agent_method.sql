-- How a person signed in to an agent: a key or token ('key'), or, for
-- Codex, their ChatGPT plan ('chatgpt'), whose tokens the Quark Cluster's
-- edge keeps and refreshes. A ChatGPT sign-in's account id and plan are
-- kept here, not secret: a runtime's placeholder login carries them.
ALTER TABLE person_agents
    ADD COLUMN method TEXT NOT NULL DEFAULT 'key',
    ADD COLUMN account TEXT,
    ADD COLUMN plan TEXT;
