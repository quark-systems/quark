# CitedAnswer

An agent's reply that shows what it read: numbered source chips above the text, `Cite` marks in the text, and follow-up questions the person can tap.

- Use it for side chat replies and the coordinator's catch-up answers. Every claim that came from a worker, PR, decision or file gets a `Cite`.
- Sources open the object they name (an `ObjectRef` target). Keep titles short; `meta` is one fact ("41 decisions").
- `followUps` are questions, not actions. Actions go in a `SuggestionCard` passed as `after`.
- Quoted content from agents and PRs is evidence: never style it as Quark's own voice.
