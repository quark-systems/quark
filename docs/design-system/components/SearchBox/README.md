# SearchBox

A search box that suggests where to jump: type to filter a page, and pick a suggestion (a section or one setting) to go straight to it. It is an ARIA combobox: arrow keys move through the suggestions, Enter picks the highlighted one (the first by default), Escape closes the list and then clears the box.

- `label` names it for screen readers; the placeholder is only an example of what to type.
- The caller filters `suggestions` by `value` and orders them: sections first, then items, title matches before help matches. Mark the match with `Highlight`.
- With an empty box, show what people look for most, and anything that needs attention, under a heading such as "Often changed".
- A suggestion has a `kind` (Section, Setting) in mono and a `detail` line saying where it lives.
- For running commands use the palette, not a SearchBox.
