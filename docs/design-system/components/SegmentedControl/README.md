# SegmentedControl

A small one-of-a-set switch shown as joined buttons, such as the Library's Grid / List view toggle.

- Two to four segments. More choices, or choices that filter data, are `FilterChip`s or a `Select`.
- `label` names the group ("View"). With `iconOnly`, each segment's `label` still names it for screen readers and the tooltip.
- Arrow keys move the choice; the group is one tab stop.
- In the app this is `ui/SegmentedControl.tsx`, built on Radix ToggleGroup.
- `className="qs-seg-stretch"` stretches it to its container: segments grow to share the room and never cut their words (Default, low, medium, high, xhigh, max must all read whole) (the effort line in `CandidateEditor`). The app's `SegmentedControl` has `stretch` and a `size="sm"` for rows.
