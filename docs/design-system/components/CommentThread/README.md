# CommentThread

The margin beside an artifact that holds its comment threads (live threads): Open and Resolved counts, one `ThreadCard` per thread level with its spot, and the resolved ones folded at the bottom. People comment on an artifact to change it; Quark answers every comment at once.

- **Start.** Select words (a **Comment** chip appears beside them) or press **Comment** and click an element (a heading, a table row, a box in a page) to pin it; Esc leaves. Press **Comment** with nothing picked to comment on the whole artifact. One button: the person never picks who answers.
- **Quark answers at once, in parallel.** Each thread runs on its own; a change is made at once and lands as a new version that paints in place, keeping the scroll. Threads on different spots run side by side; a thread on a spot another thread is rewriting shows **Queued** until that one lands.
- **Cards line up** with their spots and slide down when they would overlap. The selected thread's spot is outlined. Below 720px wide the cards stack under the artifact.
- **Spots in the artifact** (`qs-spot`): open threads tinted `action`, spots being rewritten `busy`, what the newest version changed `ok`, fading once seen. A spot whose words are gone marks its thread **outdated**; it is never dropped.
- **States** use `StatePill`: Working (busy), Queued, **Done · v3** (or Answered without a change), Needs you (Quark asked a question; nothing changes until a reply), Failed (a reply tries again), Resolved (folds to one line, its highlight clears).
- **Actions** are only Comment, Reply, Resolve, Undo, Stop and Reopen. Undo makes a new version without the thread's change. A reply in a resolved thread opens it again. **Resolve all done** in the header clears every Done thread at once. Leaving the artifact resolves nothing.
- **Follows the side chat design.** A thread is a side chat anchored to the quoted words: Quark's replies are `CitedAnswer`s, what happened is a `StepRow` trail ("Changed in v3", "Undone in v4", "Stopped"). Its chat lives with the artifact, not in the Chats list.
- Comments are kept in Quark's own database, not in the artifact; the versions they make are ordinary versions, each with a note.
- In the app this lives in `components/artifacts` (`Threaded`, `CommentMargin`).
