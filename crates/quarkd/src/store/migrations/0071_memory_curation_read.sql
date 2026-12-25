-- What a proposal's memories said when the curator read them, as a JSON
-- object by key (the charter under an empty key), so one that changed since
-- is not decided on its old text. NULL for a proposal made before this.
ALTER TABLE memory_curation ADD COLUMN read_texts TEXT;
