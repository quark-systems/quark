# Shared Swift package

What QuarkBar with its widgets ([`mac/`](../mac)) and the iPhone and iPad app ([`ios/`](../ios)) share.

- `QuarkKit`: API models, the quarkd and Quark Cloud clients, connections and sign-in, the event
  stream, the outbox, links and formatting. No UI framework.
- `QuarkUI`: how state words look (tone colors, summaries, meters).

`swift test --package-path apple` runs its tests on a Mac with Xcode.
