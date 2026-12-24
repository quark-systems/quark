# EventSpark

How much happened over a stretch of time, where the shape matters more than the numbers: a recap of a night's work, or how many tasks waited for a worker.

- `bars: [{ n, state?, label? }]`. Bars are neutral; one takes a color only when something in it needed you, failed or warned, and its `label` (the tooltip) says so in words.
- `label` gives the total for screen readers ("31 events, 1 needed you, 1 failed").
- `from` and `to` name the ends. `threshold` draws a dashed line and says what it means.
- For values someone reads off, use a `LineChart`. In the app: `ui/EventSpark.tsx`.
