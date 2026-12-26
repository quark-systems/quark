# Engine internals

quarkd's native engine, the default, is the engine: separate crates under `crates/`, one per subsystem, meeting at the contracts in `quark-core`.
It was built slice by slice beside firstmate, the bash engine Quark drove before, which is now retired; the slice numbers in these pages date from that migration.

- [The native engine](native-engine.md): how quarkd serves each engine operation, worker terminals, verification and dispatch glue.
- [Contracts](contracts.md): the traits and types the crates share.
- [Event log](event-log.md) (slice 1): the crash-safe log, task state machine and replay.
- [Verification and merge](verify.md) (slice 2): gates, rebase and re-verify, the red-main guardrail.
- [Spawn, steer and supervise](supervision.md) (slice 4): the worker lifecycle.
- [Dispatch, pools and admission](dispatch.md) (slice 5): which agent, account and host run a task.
- [The judgment-only coordinator](coordinator.md) (slice 6): prompt layers, wake queue and native tools.
- [Runtimes](runtimes.md): reaching a host, local and SSH. Second mates became [Project groups](project-groups.md).
- [Triggers, channels and the away policy](triggers.md) (slice 7): the inbox, watches and quiet modes.
- [Worktree pool](worktrees.md) (slice 9): isolated worktrees from the native pool, with treehouse as a fallback.
- [Remote workers](remote-workers.md) (Phase 6, proposed): workers on SSH and boxd machines, driven by the local quarkd.
- [Hosted listener](hosted-listener.md): how a hosted quarkd checks callers of `--hosted-listen` (OIDC ID token or a trusted gateway).
- [Remote auth](remote-auth.md) (Phase 6): the tokens, keys and role policy between people, the control plane, cores and nodes.
- [The control plane](remote-control-plane.md) (Phase 6): sign-in, orgs, roles, the data-plane registry and the tokens for one data plane.
- [Notifications on iPhone and iPad](push.md): what a runtime tells its owner's phone, how it is sealed, and the push key a deployment needs.
- [quarkd as a data-plane core](remote-core.md) (Phase 6): the public, token-checked API, the route policy, Secrets Manager, registration and heartbeat.
- [Cloud nodes dial in](remote-nodes.md) (Phase 6): EC2 worker nodes, their one-time enrolment, and the relay link they open to the core.
- [Quark on AWS](remote-aws.md) (Phase 6): the stacks, deploy and teardown scripts, and the default-deny probe for the control plane and data planes.
