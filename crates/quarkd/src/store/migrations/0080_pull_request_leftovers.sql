-- What a pull request that landed anyway left behind: unanswered
-- messages and local commits past its head, as one line each. A task
-- with a pull request carrying leftovers is not done on landing: its
-- worker and branch stay until the leftovers are made.
ALTER TABLE pull_requests ADD COLUMN leftovers TEXT;
