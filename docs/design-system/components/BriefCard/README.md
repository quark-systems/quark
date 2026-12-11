# BriefCard

How a side chat hands off to the main coordinator: a short brief, never the transcript.

- **Pending** (`pending`): shown the moment the person asks for a brief, while the side chat writes it, with a busy `StatePill` (Drafting). The button that asked for it never just greys out: the card carries the state.
- **Draft** (`draft`): in the side chat, with editable Ask, Because, Still open and Sources. The side chat drafts it; the person edits it and sends. How it goes (the intent) is one `Select` beside Send in `actions`, never tabs: the fields are the same for every intent, so tabs would show the same content. The Send button names what it does (Send to coordinator, Send as a note, Propose memory, Open decision) and the footnote says where it lands.
- **Sent**: in the main conversation, read-only, with where it came from and a `StatePill` (Queued, then Delivered).
- Intents (one brief, sent one way): **Do this** (queued for the coordinator's next turn), **For context** (coordinator inbox, starts no turn), **Remember** (project memory), **Needs a decision** (a decision with options in Needs you).
- The coordinator pulls more only by asking the side chat a question (`read_side_chat`); what it does comes back as a `Trail`. After sending, the button becomes Send update and sends only what changed.
- Artifact comment threads hand off the same way.
