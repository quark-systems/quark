# ArtifactCard

One artifact in a Project's library: its kind, title, a one-line summary, who made it, its version and when it last changed. The Library grid (`qs-artifact-grid`, 240px minimum columns) is made of these; a click opens the artifact as a tab in the project panel.

- `maker` names who made it in words: "Coordinator", the worker's task, or "You". Never an id.
- `project` appears only when the list spans projects (the All projects library).
- `pinned` adds the pin; pinned artifacts also show on the project's Overview.
- `archived` dashes the border and replaces the time with "Archived".
- Title clamps to two lines, summary to three.

In the app this is `ui/ArtifactCard.tsx`. Kind thumbnails and a comment count are planned but not shipped.
