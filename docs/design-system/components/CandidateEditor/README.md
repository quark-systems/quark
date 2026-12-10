# CandidateEditor

Everything about one dispatch candidate, one labelled line each, shown in a `Popover` from its `CandidateChip`:

1. **Harness** as tiles with their marks (a radio group); a harness that isn't installed says so.
2. **Model**: a `ModelPicker`, or a line saying the harness picks its own model.
3. **Effort** as a `SegmentedControl`, with Default first.
4. **Account**: a `Select` of the harness's account pools, when it has any.
5. **Quota floor**: a switch, then one line that reads "When quota left for [scope] / is below [n] %". It never wraps mid-sentence.
6. Earlier / Later (ordered rules only; a pool has no order) and Remove.

- `label` prefixes every control's name ("Candidate 2 harness"), so screen readers and tests can tell candidates apart.
- Changing the harness clears the model, effort and pool: another harness takes other values.
- `issues` shows the harness's errors and warnings for the candidate.
- In the app this is `ui/CandidateEditor.tsx`.
