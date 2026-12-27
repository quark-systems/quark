# LaneCard

One thing in a `Lane`, settled where it stands: a decision, a prompt, a memory to keep, a worker.

- Only `needs`, `failed` and `warn` tint the card. Running and done stay neutral, so what waits on a person stands out.
- `kind` is one or two words in mono. `project` shows only when the lane mixes projects. `when` stays whole; the project name gives way.
- The title clamps to 3 lines and the detail to 2; the full text is on hover.
- `actions` hold one primary button at most. A failed action says why in `error`, on the card.
- `children` go above the actions, such as a `Trail` of a worker's last steps.
- A question that needs its evidence opens the full decision instead. In the app: `ui/Lane.tsx`.
