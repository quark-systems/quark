# BriefCard

How a side chat hands off to the main coordinator: a short brief, never the transcript.

- **Draft** (`draft`): in the side chat, with an intent switch and editable Ask, Because, Still open and Sources. The side chat drafts it; the person edits it and sends.
- **Sent**: in the main conversation, read-only, with where it came from and a `StatePill` (Queued, then Delivered).
- Intents: **Do this** (queued for the coordinator's next turn), **For context** (coordinator inbox, starts no turn), **Remember** (project memory), **Needs a decision** (a decision with options in Needs you).
- The coordinator pulls more only by asking the side chat a question (`read_side_chat`); what it does comes back as a `Trail`. After sending, the button becomes Send update and sends only what changed.
- Artifact comment threads hand off the same way.
