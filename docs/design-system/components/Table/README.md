# Table

The list surface for records: Repos, Registry, Event log, Rules and Audit. It renders the rows it is given and reports what the person asked for; sorting, filtering and paging stay with the consumer, because on Repos and the Event log they happen on the server.

## Where Gluon uses it

- **Repos**: `renderDetail` for the row detail, an `action` column for Pin and Exclude, `stickyFirstColumn` so the repository name stays put on narrow screens, `virtualize` with `maxHeight` for tens of thousands of rows, `load-more` Pagination below.
- **Registry**: a `mono` id column, `tier` as a `chip` column rendering `TierChip`, `status` via StatusDot, signed date as `date`. `pages` Pagination.
- **Event log**: `dense`, sequence number as `mono` + `number`, `rowHref` to the event (opened in a `Drawer`), `load-more` Pagination with `loadMoreLabel="Show older events"` (cursor mode is also supported).
- **Rules**: `chip` columns for `RuleState`, a `number` column for accuracy.
- **Audit**: `selectable` so findings can be sampled and signed in a batch; `selectionActions` holds the batch buttons.

## Columns

`type` picks the cell: `text`, `number` (right-aligned, tabular figures), `date`, `status` (a `{status, label}` value renders `StatusDot` + label; `{badge: true, tone, label}` renders `Badge`), `chip` and `action` (both take `render`, using `RingChip`, `TierChip`, `RuleState`, `FilterChip` or `Button`). Clicks inside an action cell never open the row.

Width: give `width` in px for a fixed column (ids, dates, status, actions); leave it off for a flexible one that shares the rest, with at least `flexMinWidth` (160px) each; when the fixed widths plus those minimums exceed the box, the box scrolls sideways. `truncate` keeps text on one line with an ellipsis and puts the full text in the cell's tooltip; `wrap` lets it wrap. Mark the column that names the row `primary`.

## Sorting

Pass `sort` and `onSortChange`. Clicking a sortable header asks for ascending, then descending; `sortClears` adds a third click back to unsorted. The header carries `aria-sort`, and the arrow (up, down, or both on hover) is the indicator, with `action` blue as the second signal. The table does not sort rows; it tells you what was asked and you re-fetch or re-order.

## Rows

- **Expansion**: `renderDetail` adds a disclosure column. The button has `aria-expanded` and `aria-controls`; the row itself is focusable and opens on Enter or Space. The detail sits in a `bg-rail` box under the row, as the Radar row does today. `singleExpand` keeps one open.
- **Rows as links**: `rowHref` makes each row a link to its record. The primary cell holds a real anchor, so middle-click, ⌘/Ctrl-click, "open in new tab" and copy-link all work there; a click anywhere else on the row follows the link, and a modified or middle click elsewhere opens a new tab. Pass `onRowClick` too when a router should handle plain clicks; modified clicks still go to the browser. Use this for the Event log and Registry; keep `renderDetail` for Repos, where the detail is a peek rather than a page.
- **Selection**: `selectable` adds checkboxes, a select-all box (indeterminate when some are picked) and a "n selected" bar with `Clear` and your `selectionActions`. A selected row gets `action-tint` and `aria-selected`; the checked box is the signal that does not depend on color.
- **States**: hover `bg-raised`, focus an inset 2px `action` ring, selected `action-tint`, expanded (chevron turned, no hairline between row and detail), disabled `ink-4` text with the row's controls inert (`isRowDisabled`).
- **Density**: `comfortable` rows are 44px (clickable rows are never shorter), `dense` 34px for the Event log and other scanning lists.

## Table states

`state`: `loading` draws skeleton rows (`skeletonRows`, default 6) with `aria-busy`; `empty` and `no-matches` show a title, a sentence and an optional `emptyAction` (a Button or a FilterChip that clears the filter); `error` shows the problem with an icon and `onRetry`. Write the sentences for the reader: "Nothing matches. Clear a filter or widen the search."

## Scrolling and large sets

The header is sticky inside the table's own scroll box. Give `maxHeight` to scroll within the table; the box becomes a labelled, focusable region. Sideways overflow scrolls inside the box, never the page, and `stickyFirstColumn` pins the first data column.

For Repos and the Event log use `virtualize` with `maxHeight`: only the rows in view (plus `overscan`, default 8) are in the DOM, with spacer rows holding the scroll height. Rows must be one height (45px comfortable, 35px dense, or set `rowHeight`), and an expanded detail a fixed `detailHeight`. Pass `rowCount` for `aria-rowcount` when the set is bigger than the rows you hold. Virtualization is for rendering only; still page the data with Pagination so the browser holds thousands of rows, not tens of thousands.

## Phone width

The table keeps its columns and scrolls sideways inside its box with the first column pinned; it does not collapse into cards, because the pinned name plus a swipe keeps sorting, selection and detail working the same way everywhere. Give the name column a width of at least 160px so the pinned column reads on its own.

## Tokens

Box `bg-field` with a `line` border and `radius-lg`; header `bg-nav` with `label` type in `ink-4`; row hairlines `line-row`; hover `bg-raised`; selected `action-tint`; detail box `bg-rail`; skeletons `bg-selected`; sort arrows and focus `action`; error icon `danger`.
