# CodeBlock

Shows machine text as machine text: event payloads, rule source, pack diffs, a connector's config. Replaces the `FieldList` rows the Event log used for payloads.

## Rules

- **Pass the object.** `code` takes a string or any value; a value is pretty-printed as JSON with two-space indent, so the Event log passes the payload as is.
- **Title the block in mono.** `title` names what it is and its format: "payload · json", "rule radar.datastore · yaml". The title is also the block's accessible name.
- **Copy is on by default.** The button reads "Copy", then "Copied" with a check for a moment, and a hidden status announces it. Turn it off (`copy={false}`) only for text nobody would paste, such as a one-line excerpt.
- **Long lines scroll sideways inside the block**, never the page. Use `wrap` for prose-like text such as a commit message. `maxHeight` scrolls vertically past that height; the pre is focusable so a keyboard can scroll it.
- `lineNumbers` with `highlightLines` points at the lines a rule fired on; the tint is `action-tint` with the number in `ink-2`, so the pointer reads without color too (the number weight changes).
- No syntax highlighting. Gluon reads payloads for their values, and a quiet block beside evidence keeps content looking like data rather than UI. If a surface needs it later, add it as a `language`-aware renderer, not per-call styles.
- Inline code in running text is `<code class="qs-code-inline">`.

## Tokens

Box `bg-nav` with a `line` border and `radius-lg`; head row divided by `line-row`, title `ink-4`; text `mono-id` in `ink-2`; highlight `action-tint`; inline code on `bg-selected`.
