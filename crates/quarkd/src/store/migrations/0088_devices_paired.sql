-- The sign-in (paired_devices) a phone registered for notifications with: ending
-- one ends the other. NULL when it registered without one.
ALTER TABLE devices ADD COLUMN paired_device TEXT;
