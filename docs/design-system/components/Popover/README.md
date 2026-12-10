# Popover

A small panel anchored under the control that opens it, for editing that one thing in place (a dispatch candidate, a model list). For a list of actions, use a menu; for a whole object, a `Drawer`.

- `trigger` is one element; `label` names the dialog ("Candidate 2 in Trivial").
- Focus moves in when it opens; Escape or a click outside closes it and focus returns to the trigger.
- 360px wide by default, never wider than the window; it scrolls inside when tall.
- In the app this is `ui/Popover.tsx`, built on Radix Popover.
