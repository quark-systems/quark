# SettingRow

One setting, and `SettingGroup`, the group it sits in. A row says what the setting does in its title, gives one line of help, shows its control on the right and anything wider (a list, a picker, a form) under it. A group has a symbolic icon, a name and the question it answers ("How does work ship?"), with its rows in one box divided by lines.

- Title says what it does ("Merge pull requests when checks pass"), not a code name ("Standing approval").
- `control` is the right-aligned part: a `Toggle`, a `Select`, a short input, a `Badge` for a read-only value.
- `tags` hold small status bits: `Badge` "Changed" (action) when it differs from a new project, `Badge` "Commits to project repo" (neutral) when saving it commits a file, and a problem sentence in `danger-ink`.
- `query` marks the search match in the title with `Highlight` (`mark` with a `mark-line` underline).
- `focused` outlines the row in `action` on `action-tint` after a jump from search or a link; scroll it into view.
- A whole editor (dispatch rules) fills the row's body inside its group; in search results it is a plain row with a button that opens its group.
- Never send people to edit a config file by hand; offer the control, or a way to ask the agent that keeps it.
