-- The head a pull request was marked ready at, for pull requests
-- Quark saw as a draft first. Standing approval merges a head that
-- is that head, a head with the same change (a rebase, or a head
-- Quark itself rebased from it), or a head the coordinator
-- released, which becomes the approved head itself. `patch_id` is
-- the approved head's content id. `unknown` marks a ready marking
-- whose approved head Quark could not tell (a push landed
-- between the marking and its first look); `head_sha` then holds
-- the head at that first look, so a later answer can turn the row
-- into an approval only while it is still in that state.
-- `told_head_sha` remembers which held head the coordinator was
-- told of, apart from the other holds' tellings. `judged_*`
-- remember a head already judged a different change from the
-- approved head, so a held head asks GitHub nothing again until
-- one of them changes. A pull request back in draft has no
-- approved head; `seen_draft` remembers it was ever a draft.
-- Closed keeps the row; merged drops it.
CREATE TABLE pr_approved_heads (
    pull_request_id TEXT PRIMARY KEY,
    head_sha TEXT,
    patch_id TEXT,
    seen_draft INTEGER NOT NULL DEFAULT 0,
    unknown INTEGER NOT NULL DEFAULT 0,
    told_head_sha TEXT,
    judged_approved_sha TEXT,
    judged_head_sha TEXT
);
