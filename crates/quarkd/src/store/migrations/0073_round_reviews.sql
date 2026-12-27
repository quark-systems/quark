-- The review of a round: who read the change and what they found.
ALTER TABLE review_rounds ADD COLUMN review TEXT;
-- The reviewer's task, by its engine id.
ALTER TABLE review_rounds ADD COLUMN review_task TEXT;
-- The forge's id of a posted review that still asks for changes. NULL once
-- it is dismissed.
ALTER TABLE review_rounds ADD COLUMN review_request INTEGER;
