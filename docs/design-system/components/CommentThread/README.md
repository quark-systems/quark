# CommentThread

The comments panel beside an artifact: a new-comment form that quotes the selected text, then each comment with its state. People comment on an artifact to ask the agent that made it for a change.

- Selecting text quotes it in the form (`quote`); the person writes the ask and sends it with **Send to coordinator** or **Send to its worker**. Name the recipient in the button.
- States: open (not sent), **Sent** (`action`), **Resolved** (`ok`, dashed border, with the agent's resolution note). The word carries the state; color is the second signal.
- Comments are kept in Quark's own database, not in the artifact, so they never change its versions.
- In the app this lives in `components/artifacts`; it moves to `ui` when a second screen needs it.
