# Drawer

The right rail for one record's detail while the list stays on screen: an event from the Event log, a decision record from Registry, a repo from Repos. It ends the full-page detail view.

## Two modes

- **`inline`** (default): a panel in the page layout, beside the main column, `drawer-width` (420px) wide on `bg-rail` with a `line` on its left. It is a `complementary` landmark named by its title. The list keeps working next to it; Escape closes it when focus is inside.
- **`overlay`**: the same panel floating over the page from the right with a `bg-scrim` behind it, for narrow windows or a detail opened from somewhere without a rail. It is a modal dialog: focus is trapped, Escape and a click on the scrim close it, the page stops scrolling. At phone width it takes the full width.

Pick by layout, not by content: the page decides which mode fits at its width (`inline` above 1100px or so, `overlay` below) and passes it.

## Parts

- `eyebrow` in mono above the title: the id or sequence number ("evt 48,131 · radar.datastore"). `title` is the question or name, in `heading` type, and is focused on open so a screen reader lands on it.
- `onPrev`/`onNext` add arrows in the head for walking records without going back to the list; pass only the one that exists at an end.
- `children` is the body: `FieldList` for fields, `EvidenceList` for evidence, `CodeBlock` for a payload, `Textarea` for a rationale. Sections are separated by `gap`, not rules.
- `footer` holds the actions: one `primary` Button at most, as on any view.
- The close button is labelled "Close"; focus returns to what opened the drawer.

## Rules

- One drawer open at a time. Opening another record replaces the content; it does not stack.
- The drawer never scrolls the page; its body scrolls on its own.
- Do not put a list inside a drawer. If a record needs its own list, it needs its own page.

## Tokens

Panel `bg-rail`, border `line`, title `ink`, eyebrow `ink-4`, close hover `bg-raised`, focus `action`, scrim `bg-scrim`, width `drawer-width`.
