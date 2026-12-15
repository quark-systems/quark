# QuarkLoader

The one loading screen: the Quark mark's outline traces itself while three quarks orbit it, over a title and a line that changes every few seconds.

| Size | When |
|---|---|
| Full (150px mark, title 20px, sweep bar) | A wait before the app frame exists: waking Quark, getting Quark ready, signing in, opening a project in a new tab. With `overlay` it covers the window on a soft `action-tint` glow. |
| `compact` (72px mark, title 13px `ink-3`, no bar) | A page, panel or drawer loading inside the frame, and an empty screen waiting for its first data. |

- **Title** says what is happening as a present participle: "Waking Quark", "Getting Quark ready", "Loading People". It never changes while waiting.
- **Lines** cycle every 2.6 seconds and the last one stays. `WAKING_LINES` is the standard set for a wake. Leave lines out for a wait under a few seconds.
- **Note** is one quiet sentence on what is safe or what comes next: "Nothing is lost while Quark sleeps."
- **Not for** a list that is loading (use `Table` state `loading`), a button that is working (label plus a small spinner) or a failure. When the wait fails, swap the loader for a failed `StatePill`, the reason and one button; do not leave it spinning.
- **Colour.** The mark and one quark use `quark`. The red and green quarks (#f06a6a, #5fd39a) are the loader's own and are used nowhere else.
- **Motion** stops under reduced motion: the mark shows whole and still, and the title carries the meaning. The root has `role="status"`.
- In the app: `ui/QuarkLoader.tsx`. The Cluster gateway's waking page draws the same art from the same class names.
