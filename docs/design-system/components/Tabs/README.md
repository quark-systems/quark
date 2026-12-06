# Tabs

A row of tabs that switches what a panel shows. Two looks:

- `pill` (default): the project panel's tabs (Issues, Library, then each open artifact and worker). Open things are `closable`; the close button sits inside the tab and Delete closes the focused tab.
- `underline`: views inside one panel or page (Transcript / Terminal / Diff in a worker, Files / Commits in a pull request).

Rules:
- Labels are nouns for what the tab shows. An open artifact's tab is its title, cut with an ellipsis at 220px; its kind's icon goes before it.
- `count` is for numbers people act on (open comments, open issues), never totals for their own sake.
- Arrow keys, Home and End move between tabs; the row is one tab stop.
- The app draws these as `.panel-tabs` / `.worker-tab` and `.tabs` today; a shared `Tabs` part in `ui` is still to come.
