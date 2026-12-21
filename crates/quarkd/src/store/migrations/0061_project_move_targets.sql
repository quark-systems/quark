-- A split move (quark#614): the Projects the split made at the target, as
-- a JSON array of {project_id, name}. NULL for a whole-Project move, whose
-- copy at the target keeps this Project's id.
ALTER TABLE project_moves ADD COLUMN targets TEXT;
