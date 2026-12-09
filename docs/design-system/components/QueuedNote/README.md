# QueuedNote

A message waiting for its recipient to be ready: the coordinator's turn to end, or a worker's next tool boundary.

- States: `queued` (dashed border, Send now, Edit, Cancel), `sending`, `delivered`, `failed` (Retry).
- `note` says what it waits for ("Waits for the coordinator to finish its turn").
- Used for briefs marked Do this, messages typed to the coordinator from anywhere but its own composer, and queued worker steers.
