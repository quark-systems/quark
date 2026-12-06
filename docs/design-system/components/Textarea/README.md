# Textarea

Multi-line text entry that grows with its content: rationale on a drafted record, advice and board-decision comments. Rationale is the main thing a person types in Gluon, so this is the one place the type steps up to `body-lg` (14px).

## Where Gluon uses it

- Rationale entry on a drafted record, with `label="Why you chose this"`, `helper` naming what the board reads, and `maxLength` + `showCount` when the pack caps rationale lines.
- Advice and board-decision comments. `rows={2}` is enough; it grows as they write.
- The read-only rationale on a signed record: `readOnly` with the same props, so it looks like the editable one and a reader can tell it was typed by a person.

## Behaviour

- Starts at `rows` lines (default 3) and grows as text is added, up to `maxHeight` (default 240px), then scrolls. There is no resize handle; the box sizes itself.
- Submit with ⌘↵ if the surrounding form offers it; the component does not bind keys itself.
- Same label, helper, error, required, count and state rules as `TextInput`: errors carry an icon and text, caps are shown rather than enforced, read-only is filled and `disabled` is dimmed.

## Tokens

Ground `bg-field`; border `line-input`, `ink-4` on hover, `action` focused, `danger` invalid. Text `ink` at `body-lg`, placeholder `ink-4`, label `ink-3`. Radius `radius-lg` (text areas are the rounder of the two), padding 8px by 10px.

## Accessibility

As `TextInput`: `<label for>`, `aria-describedby` joining helper, error and count, `aria-required`, `aria-invalid`, `role="alert"` on the error. The consumer provides the label, value handling and validation.
