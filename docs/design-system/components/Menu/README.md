# Menu

A dropdown menu, drawn open: labelled groups of items, separators between groups, a check on the current item.

- Items take `label`, optional `description` (one line under it), `lead` (a `ScopeMark`, `PersonMark` or icon), `trail`, `current`, `danger`, `onSelect`.
- The DS part is static, for mock-ups and previews. In the app `ui/Menu.tsx` wraps Radix DropdownMenu (keyboard, focus return, positioning); its trigger must forward its ref.
- The console's org menu is a Menu: "Your orgs", then an **Instance admin** group holding **Quark Cloud Platform** for deployment admins only.
