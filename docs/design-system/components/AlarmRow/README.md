# AlarmRow

One alarm in a list: a state, what is wrong, where, who was told, and how long ago.

| State | Pill | Means |
|---|---|---|
| `needs` | Needs you | Only an instance admin can fix it (cloud quota, a platform fault, a missed repair deadline). |
| `busy` | Repairing | The system is repairing it; `note` says who was told and when it escalates. |
| `warn` | Watching | Over a threshold, not failing yet. |
| `done` | Repaired | Fixed; kept for a day. |

- `title` says what is wrong in plain words, `where` the org, Project or node, `since` the age. `label` overrides the pill word.
- With `onOpen` the row is a button that opens a `Drawer` with the timeline (`Trail` of `StepRow`s); `selected` marks the open one.
- Alarms never carry repair buttons: repairs are automatic and escalate task owner → org admin → instance admin.
- In the app: `ui/AlarmRow.tsx`.
