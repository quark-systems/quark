-- The telemetry level the person chose (off, usage or content). Off unless
-- they turn it on; quarkd's environment can still lower or set it.

ALTER TABLE preferences ADD COLUMN telemetry_level TEXT NOT NULL DEFAULT 'off';
