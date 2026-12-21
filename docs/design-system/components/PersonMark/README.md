# PersonMark

A person's round mark: their GitHub avatar, wherever their full name appears.

- Pass `login` (their GitHub username) or `avatarUrl` (from sign-in). Their initials show only while the picture loads or if it fails.
- Sizes 18 (meta lines, tables), 24 (lists, nav foot) and 40 (account header).
- Decoration by default: the name beside it says who. Pass `label` only when no name stands beside it.
- Never draw initials in a circle by hand; never use letter placeholders where a picture exists.
