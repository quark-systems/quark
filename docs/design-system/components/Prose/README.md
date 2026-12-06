# Prose

Typography for long-form Markdown: document artifacts, plans and specs. It caps lines at `prose-measure` (760px) and sets headings at the `prose-*` type styles: h1 20, h2 16, h3 14, body 13 at 1.55.

- Chat and transcript Markdown stays compact (every heading 14px, the app's `.md`); Prose is for reading a whole document.
- Code blocks sit on `bg-nav` with a `line` edge; tables get `line` cell borders and a `bg-raised` header.
- Inside Prose, `<mark>` is comment-anchored text (`mark` ground, `mark-line` underline), and `<ins>` / `<del>` are tracked changes in the `diff-*` tokens. Each pairs color with a second signal: underline, strike-through.
- Mermaid diagrams render inline as images in the app.

In the app this is `.artifact-prose` in `components/artifacts/artifacts.css`.
