# Button

Buttons say exactly what happens: "Sign and close", "Promote to enforcement", never "Submit" or "OK".

- `primary` (action blue): the one thing this view is for. One per view.
- `secondary`: other choices on the same decision.
- `ghost`: navigation-like actions such as "Open with evidence".
- `danger`: Revoke, Demote, Reject. Outline only; demotion is meant to feel cheap, not alarming.
- `size="lg"` only for the primary button at the foot of a decision page.

The consumer provides the label and the handler.
