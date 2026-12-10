# CandidateSet

A dispatch rule's candidates. How the rule picks decides the shape:

- `mode="ordered"` (In order) is a **chain**: chevrons between the chips, tried left to right; the first that can run gets the task.
- `mode="pool"` (By quota) is a **pool**, never a chain: a dashed box that says order doesn't matter, with no chevrons or numbers. Its chips show `quotaLeft`.
- `add` is the add button, last in the list. Chips wrap onto more lines; they never scroll sideways.
- In the app this is `CandidateSet` in `ui/CandidateChip.tsx`.
