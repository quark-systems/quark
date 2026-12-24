# CostBar

One step of a cost waterfall: a bar that starts where the step before it ended, split by what the money bought.

- `max` is the whole, `start` the sum of the steps before it. Down the rows the bars walk to the total. Leave `start` out to compare separate things, such as workers.
- `segments: [{ kind, value, label }]`; `kind` picks a fill from `COST_FILL` (busy, agent, light busy, ink-4, ink-3) and matches its place in the `CostKey` above.
- Spending is not a state, so a bar is never green or red.
- `value` is the amount as shown. A step too small to see still gets a 3px sliver.
- For one amount against a limit, use a `Meter`. In the app: `ui/CostBar.tsx`.
