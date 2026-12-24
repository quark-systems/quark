# HostColumn

One machine in a runtime's live map: its name, state, size and node, CPU and memory, then a chip for each agent on it and a count at the foot.

- `index` (place from the left) and `rows` (the longest column's chips) set where it is and how tall; put all columns in one positioned box, `mapWidth(columns)` by `mapHeight(rows)`, that scrolls sideways when narrow.
- The runtime's own column is first and holds its `Coordinators`; each worker host follows with its `Workers`, or `Last ran` when it isn't awake.
- `look`: `asleep` is dashed and flat, `trouble` has a yellow border. The `StatePill` always says it in words.
- With `onOpen` the name opens the host's `Drawer`.
- In the app: `ui/RuntimeMap.tsx` (`HostColumn`).
