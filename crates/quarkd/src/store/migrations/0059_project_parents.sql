-- A Project's parent (quark#614): a program office over team Projects. One
-- level only: a parent has no parent, and a child has no children.
ALTER TABLE projects ADD COLUMN parent_id TEXT;
CREATE INDEX projects_parent ON projects (parent_id);
