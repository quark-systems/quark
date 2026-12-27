-- The token each refresh token replaced. A device that never got the
-- replacement may try the spent one again while the replacement is unused.
ALTER TABLE refresh_tokens ADD COLUMN parent_hash TEXT;
CREATE INDEX refresh_tokens_parent ON refresh_tokens(parent_hash);
