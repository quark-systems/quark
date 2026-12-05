# Session-log fixtures

Small hand-built logs, one per harness, shaped like what each harness writes:

- `claude.jsonl`: Claude Code `~/.claude/projects/<slug>/<id>.jsonl`. Record shapes checked against a real Claude Code 2.1 log.
- `codex.jsonl`: Codex CLI rollout envelope (`timestamp`, `type`, `payload`), from `codex-rs/protocol` (`ResponseItem`, `EventMsg`).
- `codex-compact-as-prompt.jsonl` and `codex-compacted.jsonl`: recorded from a Codex 0.171 coordinator (`gpt-6.2-sol`), cut down to the lines and fields Quark reads, with the workspace path replaced by `/work/ws`. The first is a wrap up's turn, then `/compact` typed with instructions, which Codex sent to the model as a message. The second is the end of that turn, then a bare `/compact` (a `compacted` line, a token count of zero, no user message), then the next turn, whose context is smaller.
- `pi.jsonl`: Pi coding agent session v3, from `@mariozechner/pi-coding-agent` `SessionManager` and `@mariozechner/pi-ai` message types.

Each covers bookkeeping lines that must be skipped, a user prompt, reasoning, a tool call and result (one failing), and a final reply.
