-- What applying a split plan took from the Project and which teams it made
-- (JSON), so a stopped split can go on and an applied one can be undone.
ALTER TABLE project_splits ADD COLUMN applied TEXT;
