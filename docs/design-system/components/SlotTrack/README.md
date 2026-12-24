# SlotTrack

Who is running where: one row per account, with a slot for each worker on it.

- `slots: [{ label, state, href? }]`; the label names the worker and its state, and a slot links to its worker.
- `free` draws dashed empty slots, only where a limit says how many there are.
- `held` turns the row amber when it takes no new worker, and `note` says why ("Quota used up until 6:00 PM").
- For how full something is, use a `Meter`. In the app: `ui/SlotTrack.tsx`.
