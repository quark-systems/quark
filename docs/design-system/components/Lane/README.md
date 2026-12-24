# Lane

A column of cards that share a state: the inbox's Needs you, Running, and Failed and done; a recap's lanes; the dispatch queue.

- `state` draws the `StateShape` beside the title, so the lane is never told by color alone.
- `count` is a number, or words when a number is not enough ("1 failed · 9 done"). `empty` says what an empty lane means ("No worker is running.").
- `framed={false}` inside a panel that already has a border.
- Children are `LaneCard`s. Lanes sit in a grid that wraps at about 280px a column.
- For plain rows with columns, use a `Table`. In the app: `ui/Lane.tsx`.
