# Why an automatic merge waits

With standing approval on, a green pull request merges by itself. When
it does not, the pull request's row in the PR list and its page say in
plain words that automatic merging is waiting, what waits, and since
when — for example an unanswered message to the worker, commits the
worker has not pushed, a check that could not be made, the last try
ending without a merge, or GitHub limiting requests.

The wait is carried by the API as an optional `merge_wait` on the pull
request: a machine-readable `kind`, the plain-words `text`, and `since`
(and `until` when GitHub is limiting requests). Older apps ignore it;
an app that does not know a kind still shows the text. The daemon
records the wait, with its start, in the database, so it survives a
restart and a long hold is not reported to the coordinator a second
time. It goes when the hold ends, the head changes, or the pull request
merges or closes. Merging by hand is unaffected: the note never
disables the merge button.

Checks that are running, failing or cancelled, drafts, conflicts and
requested reviews are already shown on their own and are not repeated
as merge waits.
