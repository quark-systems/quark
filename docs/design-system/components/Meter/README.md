# Meter

A percentage bar for a resource (CPU, memory, disk) with the number always written beside it.

- `percent` 0–100, or `null` when not known: the track stays empty and the value reads "—" ("Not known" to screen readers). Never draw 0% for missing data.
- Yellow at `warnAt` (default 80), red at `critAt` (default 90); the value text keeps its color, so the number, not the fill, carries the meaning. `aria-valuetext` adds "high" or "critical".
- `compact` for table cells and NodeCard rows. `meterLevel(v, warnAt, critAt)` returns `ok|warn|crit` for the same thresholds, so alarms and meters agree.
- In the app: `ui/Meter.tsx`.
