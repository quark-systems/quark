# ThreadCard

One comment thread in the margin: its number (`CommentPin`), what it is on (Words, Element, Whole artifact), its state as a `StatePill`, then You and Quark (`CitedAnswer`), a trail step, and its actions.

- `new` is the comment being written: the quote, a Textarea and one **Comment** button.
- `working` shows what Quark is doing and **Stop**; `queued` says it waits for another thread on the same spot.
- `done` shows **Done · vN** when it changed the artifact (Resolve, Undo, Reply) or **Answered** when it did not (Resolve, Reply). `needs_you` shows Quark's question and Reply.
- `resolved` folds to one line with its pin in `ok`, "kept in vN" and **Reopen**.
- Unselected, a card shows the comment and Quark's latest answer; selected, the whole conversation and the quote.
