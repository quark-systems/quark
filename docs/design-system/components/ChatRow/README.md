# ChatRow

One side chat in a list: the mark of what it is attached to, its title, its last line, when, and an unread mark.

- `anchor` picks the mark (decision, issue, pull request, worker, artifact); none means a standalone chat.
- The Chats panel tab groups rows: About what's open, Attached, Standalone, with Archived behind a `SegmentedControl`.
- The unread mark is a diamond with a label, not color alone.
