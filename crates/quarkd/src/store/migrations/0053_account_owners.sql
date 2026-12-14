-- Whose agent sign-in an account is, on a Quark Cluster: the person who
-- added it. Only work in their own Projects runs under it. An account with
-- no owner (on a Mac, or an org-provided one) is for every Project.

CREATE TABLE account_owners (
    account_id  TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL,
    name        TEXT NOT NULL
);
