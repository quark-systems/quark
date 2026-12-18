# StatePill

One state vocabulary for everything that waits, runs or finishes: a shape and a word, so it reads without color.

| State | Shape | Default word |
|---|---|---|
| `busy` | filled dot, pulses (not under reduced motion) | Busy |
| `needs` | diamond | Needs you |
| `warn` | yellow triangle | Warning |
| `done` | ring | Done |
| `queued` | dashed ring | Queued |
| `failed` | square | Failed |
| `idle` | flat dot | Idle |

- Pass `label` for a more exact word in the same state: Delivered (`done`), Not delivered (`failed`), Held 12:40 (`queued`).
- Text stays `ink-2`; the border and shape carry the tone, so contrast never depends on the tone color.
- `warn` is for something watched but not yet failing (a node at 84% memory, an alarm the system is watching). Use `needs` once a person must act.
- Used by AlarmRow, QueuedNote, BriefCard, StepRow and the Inbox. In the app: `ui/StatePill.tsx`.
