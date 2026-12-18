# StackBar

One bar split into what uses a resource, for example a node's memory by org. The rest of the bar is free.

- `segments: [{ label, percent, group, detail? }]`; `group` picks a fill from `GROUP_FILL` (busy, ok, agent, warn, action, ink-3), so the same org keeps its color on every node. Use group 5 (grey) for System.
- A segment 9% or wider shows its label inside; `detail` is the hover text. The whole bar has one `aria-label` listing every segment and the free share.
- Always pair with a legend of `GroupChip`s and the total in words ("71% used").
- In the app: `ui/Fleet.tsx` (`StackBar`, `GROUP_FILL`).
