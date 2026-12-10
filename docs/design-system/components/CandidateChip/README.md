# CandidateChip

One dispatch candidate shown as a value: the harness mark, the model (or the harness name when it uses its default model), the effort, and tags such as a `FloorTag` or an account pool. Clicking it opens its `CandidateEditor` in a `Popover`.

- `mono` for a model id. Long models truncate with the full text on hover; the chip is at most 280px.
- `quotaLeft` (0-100) shows a bar and the percent; only in a quota-balanced pool, where it is why one candidate wins.
- `problem` adds a red mark with the reason as its tooltip: not installed, a model the harness refuses.
- `open` while its editor is open; `chosen` for the candidate a test picked.
- `FloorTag` is the quota floor as a small gauge and its percent.
- In the app this is `ui/CandidateChip.tsx`.
