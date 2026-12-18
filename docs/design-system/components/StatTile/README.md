# StatTile

One number on a page's headline row: a label, the value, and a line of context.

- `label`, `value`, `context`; optional `children` under the context (a `Meter`, a link).
- `level="warn"` gives a yellow border, `level="crit"` a red one. The value stays `ink`; the border carries the tone, and the context line says why in words.
- Keep a row to 3–5 tiles. A tile that needs action links to where it is handled (Needs you → Alarms).
- In the app: `ui/Stat.tsx` (`StatTile`).
