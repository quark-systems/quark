# IconButton

An icon-only button, 30px square (`control-sm`), for toolbar actions such as Download, Expand, Compare, Pin and Close.

- `label` is required: it becomes the `aria-label` and the tooltip. Write it as the action ("Compare with v2"), never the glyph's name.
- Default `ghost` (the app's quiet kind); `secondary` when it sits alone and needs an edge; `danger` for destructive actions.
- Use it only where the glyph is familiar. When the action is new or rare, use a `Button` with a word.
- In the app this is `IconButton` in `ui/button.tsx`.
