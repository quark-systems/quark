-- When a worker last received a secret, as RFC 3339; null when Quark has
-- no record (never given to a worker since recording started, or the value
-- was replaced). Only the time: the value never belongs here.
ALTER TABLE project_secrets ADD COLUMN last_used TEXT;
