-- A move of a whole group (quark#614): the program office's id, on the
-- office's and each team's row. NULL for a Project that moved alone.
ALTER TABLE project_moves ADD COLUMN group_id TEXT;
-- Whether the Project was archived before the move, so undoing the move
-- leaves it archived.
ALTER TABLE project_moves ADD COLUMN was_archived INTEGER NOT NULL DEFAULT 0;
