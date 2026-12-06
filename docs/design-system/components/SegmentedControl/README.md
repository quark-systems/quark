# SegmentedControl

A small one-of-a-set switch shown as joined buttons, such as the Library's Grid / List view toggle.

- Two to four segments. More choices, or choices that filter data, are `FilterChip`s or a `Select`.
- `label` names the group ("View"). With `iconOnly`, each segment's `label` still names it for screen readers and the tooltip.
- Arrow keys move the choice; the group is one tab stop.
- In the app this is `ui/SegmentedControl.tsx`, built on Radix ToggleGroup.
