# ModelPicker

Picks a model for a harness from the ones it is known to take, or takes any id typed under **Other**.

- `choices` come from the harness (its own catalog command, or the models its manifest names; quarkd `GET /v1/harnesses/{id}/models`), plus models already used in the rules, noted "in your rules".
- The first row is the harness default (`""`). A value not in the list shows as "custom".
- `loading` while the list is read; `error` when it could not be (Other still works).
- A harness that picks its own model has no picker: say so in words instead.
- In the app this is `ui/ModelPicker.tsx`.
