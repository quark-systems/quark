# MapLinks

The lines of a runtime's live map, from a project's coordinator to each of its workers.

- `links` give `[column, row]` of each end and the project's `group`; `dashed` when the worker's machine is down or on its way.
- It lies over the columns and under the chips. It is decoration: each chip's color and the tree view say the same.
- In the app: `ui/RuntimeMap.tsx` (`MapLinks`).
