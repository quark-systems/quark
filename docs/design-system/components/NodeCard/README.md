# NodeCard

A compute node in the fleet's "by node" view: name, size and zone, state, memory split by org, CPU and disk.

- `name`, `sub` (instance type · zone), `state` (a `StatePill`), `memory` (total %), `segments` (a `StackBar`), `cpu`, `disk` (`Meter`s, `null` when not known), `chips`, `note`.
- `warn` gives the card a yellow border; `note` says in words what the system is doing about it ("New wakes go to other nodes until memory falls below 80%").
- With `onOpen` the name opens the node `Drawer` (history `LineChart`, what runs there).
- In the app: `ui/Fleet.tsx` (`NodeCard`).
