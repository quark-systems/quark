-- Who accepted a pull request although this round of the review loop failed.
ALTER TABLE review_rounds ADD COLUMN accepted_by TEXT;
