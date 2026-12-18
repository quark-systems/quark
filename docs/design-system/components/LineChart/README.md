# LineChart

A small history chart for percentages (CPU, memory, disk) over a time window.

- `series: [{ label, color, points }]`, points 0–100; a `null` point breaks the line (missing data is a gap, never a drop to 0).
- `threshold` draws a dashed warn-colored line and says what it is in the legend. `from` / `to` label the time axis.
- The plot has one `aria-label`; put the current numbers in words beside it (`Meter`s or a table), since a chart is never the only place a value is shown.
- Use series colors from the busy/agent/ok tokens; at most three series.
- In the app: `ui/LineChart.tsx`.
