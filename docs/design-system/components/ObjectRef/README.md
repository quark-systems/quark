# ObjectRef

A card for one of Quark's own objects that a message is about: a decision, a worker, a pull request or an artifact. It shows the kind, a short handle, the title and state, and opens the object on click. Never print an object's id or link as text in its place.

- `tag` is the handle: `D-14`, `#95`, or for an artifact its kind and version ("Document · v3").
- `status` takes a state tone and a word ("Merged", "Needs you", "Archived").
- For an artifact, `summary` carries the change note of that version and `actions` holds Open and Compare (Compare only from v2).
- Transcript cards for a publish use the artifact kind.

In the app this is `ui/ObjectRef.tsx` (kinds in `objectRefs.ts`).
