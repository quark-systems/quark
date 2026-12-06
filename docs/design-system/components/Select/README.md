# Select

A native select in the same field wrapper as `TextInput`: label, helper, error, required and the field tokens. For a short, fixed set of choices: connector type, tracked-set reason, rule state filter, rows per page outside a table.

## Rules

- Same label rules as `TextInput`: a visible label on every field, `hideLabel` only in a toolbar.
- `placeholder` is the first, empty option ("Choose a reason"). With `required` it cannot be chosen again once a value is set.
- Give `options` as `{ value, label }` or plain strings; `disabled` greys one out but keeps it in the list so the person can see it exists.
- Native on purpose: it works with the keyboard, screen readers and phones without any code. Searchable or multi-select pickers are a different component (out of scope here).
- `size="sm"` beside filter chips, `md` in forms.

## Tokens

As `TextInput`: `bg-field`, `line-input`, `ink`, chevron in `ink-3`, focus and hover as the input. Error and helper rows are the shared field foot.
