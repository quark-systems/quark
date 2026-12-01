-- A memory proposal can revise or forget an existing memory as well as add
-- one: `change` is add (NULL), revise or forget, `target` the memory's key,
-- `reason` why. An older quarkd reads every proposal as an addition.

ALTER TABLE memory_proposals ADD COLUMN change TEXT;
ALTER TABLE memory_proposals ADD COLUMN target TEXT;
ALTER TABLE memory_proposals ADD COLUMN reason TEXT;
