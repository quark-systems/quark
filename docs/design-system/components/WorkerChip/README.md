# WorkerChip

One agent in a `HostColumn`: its name with its project's color, then its harness and state in words.

- `group` picks the project's color from `GROUP_FILL`; a project keeps one color on the whole map.
- `asks` tints the chip when it waits for a person; `faded` dashes it when it isn't running now.
- Names, states and use only: never what the agent said or wrote.
- In the app: `ui/RuntimeMap.tsx` (`WorkerChip`, which takes a `tone` for its dot).
