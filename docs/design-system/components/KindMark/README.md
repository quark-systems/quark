# KindMark

The mark for a library artifact's kind: its glyph on a 15% tint of the kind's tone, in a small rounded square (28px on cards, 20px in lists and tabs).

| Kind | Glyph | Tone token |
|---|---|---|
| Document (Markdown) | doc | `kind-doc` (busy blue) |
| Page (sandboxed HTML) | page | `kind-page` (agent purple) |
| Diagram (Mermaid) | diagram | `kind-diagram` (ok green) |
| Image | image | `kind-image` (warn amber) |
| Data (CSV, JSON) | data | `kind-data` (action blue) |
| File (anything else) | file | `kind-file` (ink-3) |

The glyph carries the kind; the tone is a second signal, so a mark always sits next to the kind's name or the artifact's title. In the app this is `KindMark` in `ui/ArtifactCard.tsx`.
