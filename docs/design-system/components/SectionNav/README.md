# SectionNav

The list of a page's sections down its left side, as on project Settings: an icon and a name each, so a person finds a group by its symbol as well as its word. Each item is a link, so a section can be opened in place, bookmarked or linked to.

- Every section gets its own symbolic `Icon`, never a number.
- `current` is the open section (`aria-current="page"`); pass `null` while a search or filter shows every section, and give each item its `count` of matches.
- `marked` adds an action dot, e.g. a setting in that section differs from its default; `markLabel` says so to screen readers.
- Order sections the way the thing is set up, not alphabetically.
