# TreeCell

The first cell of a tree table row: indent, expand toggle, name and a secondary line.

- `depth` indents 22px per level. `expanded` true/false shows the toggle (a real button with `aria-expanded`); leave it out for leaf rows. `strong` for top-level rows.
- The fleet's "by org" table is org → Project → worker host, with `Meter`s in the other cells.
- In the app: `ui/Fleet.tsx` (`TreeCell`).
