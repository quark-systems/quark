# TextInput

Single-line text entry with a visible label: search boxes, filter fields and the short admin fields in Settings. Multi-line text is `Textarea`.

## Where Gluon uses it

- Search on Registry and Event log: `size="sm"`, `icon="search"`, `clearable`, in the toolbar beside filter chips.
- Filter fields on Repos and Radar: `size="sm"`, `icon="filter"`.
- Connector setup and the tracked-set pin and exclude reasons in Settings: `size="md"` with `label`, `helper` and, where the backend validates, `error`.

## Rules

- **Every field has a visible label.** The placeholder is an example of the value, never the field's name. A search box in a toolbar still gets a label; pass `hideLabel` if the toolbar has no room, and the label stays for screen readers.
- **Errors say what to do.** "Use a name under 40 characters", not "Invalid". The error replaces the helper text, shows an icon, and sets `aria-invalid`; the border turns `danger` as a second signal, never the only one.
- **Read-only looks filled, not disabled.** Pass `readOnly` to show a recorded value (a signed rationale, a connector id) in the same box a person typed it in. `disabled` is for a field that cannot be used right now and is dimmed.
- **Caps are shown, not enforced.** With `maxLength` and `showCount` the count reads "n / max" in mono and turns to `danger-ink` and the field invalid over the cap; the field does not cut text off, so a paste that is too long can be fixed rather than silently truncated.
- One `clearable` search box per toolbar. The clear button is labelled "Clear <label>" and returns focus to the field.

## Tokens

Ground `bg-field`; border `line-input` at rest (3:1 on every surface in both themes), `ink-4` on hover, `action` focused, `danger` invalid, `line-control` disabled. Text `ink`, placeholder `ink-4`, label `ink-3`, helper `ink-4`, error `danger-ink` with a `danger` icon. Heights `control-sm` (30px) and `control-md` (34px); radius `radius-md`. Focus ring is the system's 2px `action` outline at 2px offset.

## Accessibility

The label is a `<label for>`; helper, error and count are joined into `aria-describedby`; `required` sets `aria-required` and the marker; invalid sets `aria-invalid="true"`; the error has `role="alert"`. The consumer provides the label, the value handling and any validation.
