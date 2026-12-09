-- Comment threads: an artifact comment Quark answers at once, through a
-- side chat of its own (`chat_id`), editing the spot it is on. `edits`
-- (JSON [{"find","replace"}]) is the thread's latest change, made as
-- version `edit_version`; `element` is the path of a pinned element.

ALTER TABLE artifact_comments ADD COLUMN anchor_element TEXT;
ALTER TABLE artifact_comments ADD COLUMN chat_id TEXT;
ALTER TABLE artifact_comments ADD COLUMN edit_version INTEGER;
ALTER TABLE artifact_comments ADD COLUMN edits TEXT;
ALTER TABLE artifact_comments ADD COLUMN error TEXT;
