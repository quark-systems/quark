-- Who last changed a proposal's text, or asked an agent to: a run of the
-- curator leaves such a one waiting. And why the agent's last revision did
-- not come to anything.
ALTER TABLE memory_curation ADD COLUMN edited_by TEXT;
ALTER TABLE memory_curation ADD COLUMN revise_error TEXT;
