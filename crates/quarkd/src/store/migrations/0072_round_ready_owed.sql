-- 1 while a passed draft waits for the forge to mark it ready.
ALTER TABLE review_rounds ADD COLUMN ready_owed INTEGER NOT NULL DEFAULT 0;
