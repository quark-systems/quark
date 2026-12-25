-- What the verifiers of a round found using the running app.
ALTER TABLE review_rounds ADD COLUMN verifications TEXT NOT NULL DEFAULT '[]';
