# Pagination

Moves through a list in one of three ways, under a `Table`. It holds no state: it shows what you pass and calls back.

## Modes

- **`pages`** (Registry, Rules, Audit): Previous and Next, page numbers (first, last and the neighbours of the current page), a rows-per-page selector (25, 50, 100 by default) and "Showing 26–50 of 1,240". With no `total` the label drops the "of" and Next stays on until you pass `hasNext: false`; with `approximate` it reads "of about 12,000".
- **`cursor`**: Earlier and Later only, no numbers. The sequence number is your cursor; pass `hasPrev`/`hasNext`. For progress when the API gives no total, pass `loaded` and `itemNoun` ("1,250 events loaded"); with `total` or an `approximate` total it reads "1,250 of about 48,000 events"; `statusText` overrides both when you have a better line ("seq 48,120 – 48,169"). For a live list, `newCount` shows a "Show 12 new events" pill next to the controls (a `busy` dot, not color alone) and `onShowNew` jumps to the latest; the status region announces the count.
- **`load-more`** (Repos, Event log): one secondary button that appends, with "Showing 150 of 12,480" or "150 events loaded" above it. The default label is "Show the next 50"; set `loadMoreLabel` to say what is coming ("Show older events"), as a string or a function of the count. The button goes away when everything is loaded and reads "Loading…" while `loading`.

## Rules

- One Pagination per list, directly below the table, never in the page header.
- `pageSizes` stays at 25, 50, 100 unless the page has a reason; the Event log may add 250.
- Numbers use tabular figures and the locale's thousands separator.

## Accessibility

A `nav` landmark labelled "Pagination" (or your `label`); the current page has `aria-current="page"` and is underlined and outlined as well as filled; buttons are disabled, not hidden, at the ends; a visually hidden `role="status"` region announces "Page 3 of 50, rows 51 to 75 of 1,240" (or the loaded count) on every change. The size selector is a native select styled with the field tokens. The hidden status text is contained by the component (`.qs-sr` is clipped and the nav is positioned), so it never lengthens the page.

## Tokens

Text `ink-3` with counts in `ink`; buttons hover `bg-raised`, current `bg-selected` with a `line-strong` border; the select uses `bg-field` and `line-input`; focus `action`.
