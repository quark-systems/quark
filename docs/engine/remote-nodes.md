# Cloud nodes dial in

Status: built, 2026-12-10. Code: `crates/quark-relay/src/dial.rs`, `crates/quark-backends/src/ec2.rs`, `crates/quarkd/src/remote_nodes.rs`. The core: [quarkd as a data-plane core](remote-core.md). Tokens: [remote auth](remote-auth.md). The relay: [remote workers](remote-workers.md).

A data plane's workers run on **nodes**: EC2 instances in the data plane's private subnets, made and stopped by the core as worker hosts (`hosts.yaml`). A node has no public address and no SSH, so the core cannot start a carrier to it the way it does for boxd or SSH hosts. The node's relay dials the core instead, and after a one-line handshake the same relay frames run over that connection.

```
node (private subnet)                     core (quarkd --role core)
quark-relay dial  ── TCP :8444 ─────────▶ node listener (Gate)
   knock {instance, token | nonce}  ──▶   check it
                                    ◀──   answer {ok, token}
   relay frames (exec, workers' conns) ◀─▶ Link → worker host
                                    ◀──   Token frame every 30 min
```

## Settings

The core listens for nodes on `--node-listen` (default `0.0.0.0:8444`) and tells them to dial `--node-address` (default `core.quark.internal:8444`, a private DNS name for the core). The node security group allows only the core's port outbound to the core; the core's group allows 8444 only from the node group.

```yaml
# <home>/hosts.yaml
hosts:
  - id: node-1
    backend: ec2
    machine: node-1      # the instance's Name tag
    cpus: 4              # picks m7g.xlarge with family m7g
    idle_minutes: 15

# <home>/backends.yaml
ec2:
  launch_template: quark-node-dp_…   # AMI, subnet, security group, instance profile
  family: m7g                        # unset: the template's type
  hibernate: false                   # true needs hibernation in the template
```

EC2 hosts need `--role core`: the core's key mints node tokens, and its data plane id and region scope the instances.

## The EC2 backend

The driver runs the `aws` CLI with the core's instance role.

- **Finding instances.** EC2 names are not unique, so a machine is the live instance with its `Name` tag and the data plane's `quark:data-plane` tag. Two matches are an error, never a guess.
- **Labels.** A machine's labels become `quark:label:<key>` tags on the instance and its volume.
- **Waking.**
  - `create` is `run-instances` from the launch template.
  - `wake` of a stopped instance first replaces its user data, then runs `start-instances`. A stopping instance is "try again later".
  - `hibernate` is `stop-instances`, with `--hibernate` when it is set.
  - `destroy` is `terminate-instances`.
- **No carrier.** Its capabilities say `dials_in`. The worker host waits for the machine's link instead of starting a relay, and does not install one (the node image carries `/usr/local/bin/quark-relay`).

## Enrolment

Before every launch or start the backend asks the core for a one-time **nonce** for that machine. It writes the nonce into the instance's user data with the core's address:

```text
#quark-node
CORE=core.quark.internal:8444
NONCE=…
```

User data goes to the CLI on stdin (`--cli-input-json`), never on its command line. The core keeps only `sha256(nonce)` → machine, in `<home>/remote/enrolments.json`.

- A nonce lives an hour and is spent on first use.
- A newer nonce for the same machine replaces the older one.
- A restart of the core keeps the outstanding ones.

## The knock

`quark-relay dial` (a systemd service on the node) reads its instance id and user data from the metadata service (IMDSv2). It then connects and sends one JSON line:

```json
{"protocol": 1, "instance": "i-…", "token": "…"}    // or "nonce": "…"
```

The core admits it in one of two ways:

- **A node token** it minted earlier. The token must be signed with the core's key, with issuer `quark-core:<data plane>`, audience the data plane and kind `node`, and its `instance` claim must match the knock. The token's subject is the machine. The instance checks below apply too: workers on the node run as the relay's user and can read its token file, so the token is only good from the instance's own address. A token knock also drops any nonce still outstanding for that machine: a wake writes one into the user data even when the node turns out not to need it, and it must not stay usable from the node.
- **An expired node token**, up to 14 days past its expiry, plus the same instance checks a nonce gets. This is for a node that slept, or lost its core, for longer than a token lives: it keeps its tmux sessions instead of needing a stop and start for a fresh nonce.
- **A nonce.** The nonce must be unspent. `describe-instances` on the knocking instance must show the nonce's machine as its `Name` tag, this data plane's tag, and a running or pending state. The instance's private address must also be the connection's peer address. Only then is the nonce spent. A failed check does not spend it.

An admitted node gets `{"ok": true, "token": "…"}` with a one-hour node token. The relay keeps the token in `/var/lib/quark/node-token` (mode 0600) and uses it on its next knock. The core sends a fresh one as a `Token` frame every 30 minutes for as long as the link lasts. A refused node gets `{"ok": false, "error": "…"}`. It drops its token file, rereads the metadata (a wake brings a fresh nonce), and dials again with backoff up to 30 s.

Either line is at most 16 KiB and must arrive within 15 s.

## After the knock

- The connection becomes a relay link (`Link::over`). The relay serves workers' connections on its fixed listen port (`--listen-port`, default 47311), exactly as a carrier link does. Workers' URLs carry that port, so the worker host refuses a link whose port is not its `relay_port`.
- When the host goes idle and its machine is stopped, any link the node opened meanwhile is closed and dropped, so it is never taken for a live one after the wake.
- The link waits in the core's `DialIns` until the machine's worker host takes it. A newer link from the same machine closes an older one that is still waiting.
- Sessions on the node live in tmux and outlast any link, as on other hosts.

## On a Quark Cluster

Status: built, 2026-12-13. Code: `crates/quarkd/src/cluster_machines.rs`, `crates/quark-relay/src/accept.rs`, `deploy/k8s/services/workspace-gateway/cluster_workers.go`.

A Quark Cluster's core is an actor, and so is each of its worker hosts (`w-<name>` from template `quark-worker`, beside the core in atespace `dp-<id>`). Actors can open no connection out but HTTP(S) through the egress, so a worker host can't dial its core. The Quark Cluster's gateway joins them instead, through each actor's workspace-pairing bridge (`GET /tcp/<port>` reaches a loopback port inside it):

```
worker host actor                gateway                          core actor
quark-relay accept :8445  ◀──  dials it (retries while it boots)
                                 dials the core's node listener ──▶ Gate :8444
                                 writes the core's own knock    ──▶ check it
                                                                ◀── answer {ok}
relay frames              ◀───── copies bytes both ways ───────▶  Link → worker host
```

- **Backend `cluster`.** The core makes, wakes (`put`), suspends and deletes worker hosts by asking Quark Cloud (`/v1/data-planes/<dp>/machines/<name>`, core token), which passes the call to the gateway (`/_clusters/<dp>/machines/<name>`). It is a dial-in backend whose `link` asks the gateway to join the machine now, with a knock line carrying a fresh nonce; quarkd asks every time it waits for that machine's link, so a link lost to a gateway restart comes back at the next connection attempt. The gateway never redials on its own: a dial through the router would resume a suspended actor.
- **No address check.** The gateway reaches the core's listener on the core's loopback, so the `Gate` checks no peer address for this backend (`Instances::checks_address`). The nonce is the check: agents on the core can reach that loopback port too, and they never see a nonce, which goes only from the core through Quark Cloud to the gateway.
- **Sleep and repair.** A wake runs on in the gateway (up to 10 minutes) when the core that asked goes away, as it does while its own snapshot is taken. A suspend is answered `202` at once and runs on in the gateway (up to 30 minutes): a 24 GiB host's snapshot takes about 7, and its upload goes on in the background after that. A suspend that failed part-way leaves the actor SUSPENDING with its finished snapshot on its node; the gateway asks for the suspend again, there and at each wake, which finishes that one. quarkd reads `suspending` as asleep, so waking waits for the suspend. Before a host sleeps, its workers' worktrees are checkpointed to origin. A host that crashed comes back as its last snapshot; see [Surviving the loss of a worker host](remote-workers.md#surviving-the-loss-of-a-worker-host). A host that fails to come up for 5 minutes is repaired by quarkd's doctor (`worker_hosts.rs` `Doctor`). While a machine that was woken has not dialled in, quarkd asks for its link again every 45 seconds, since the gateway gives up on one after 2 minutes. A machine that runs but still can't be reached is first put to sleep and woken again, which keeps its files and processes. Only then, or at once when the machine does not run, it is reverted to its last snapshot (`POST …/revert`; `409` when Substrate can't revert its state, or its newest snapshot is still being uploaded and would be lost); 5 minutes later it is replaced (deleted, which also gets `409` while its newest snapshot is being uploaded, for up to 30 minutes after a crash; then made afresh, its worktrees restored from their checkpoints when taken again: every relaunch on a worker host, a recovered or a woken parked worker alike, takes its worktree again first; a waiting worker that still finds it missing (exit 97) is parked again, to be woken with it restored); a host is neither reverted nor replaced while a worker's work may be on it alone, that is while its last checkpoint failed, there was none, a turn ended since, or its clone went back with the host and has changes it never checkpointed (quarkd keeps the times in `worker-hosts/<host>.saved.json`; a turn that was running can still lose the minutes since the last checkpoint): its health names those tasks, and it is replaced once they are cleared; 5 minutes after that the host's health says Quark could not repair it. While a host is going to sleep the doctor waits rather than repairs; one still going to sleep 15 minutes after this quarkd put it to sleep, or first saw it going (an upgrade suspends hosts before the new quarkd starts), is stuck, since Substrate can't revert an unfinished sleep: it is replaced at once. The gateway answers a wake of a worker host that is still going to sleep at once, with an error, rather than holding the core for minutes.
- **Disks.** With `WORKER_HOST_DISK_GIB` set on the gateway, a new worker host's home folder is a disk that outlives its sandbox and its node. Its memory isn't saved: after sleep, a crash or an upgrade it starts fresh from the disk, with its worktrees and conversations as they were, and quarkd starts its workers again in their conversations. A revert takes nothing from a disk, so the doctor doesn't hold one back for unsaved work. A replacement does (the disk goes with its host), and stays held. The gateway lists a host made without a disk as `replace`: quarkd deletes it instead of putting it to sleep once every task on it is on origin and every conversation is copied, and the next wake makes it with a disk. IBM Bob's and Antigravity's conversations aren't copied, so a host with their tasks stays until those are cleared. `deploy/k8s/scripts/kind-disk-test.py` breaks a host on purpose and checks its files.
- **Reading a worker's files.** A worker host keeps its workers' worktrees and agent session logs. The task's Changes and Diff run git there through the host's exec (untracked files are listed without line counts), and the transcript tap finds the log with `quark-relay conversation` (which now answers its path) and reads it in 4 MiB pieces. While the host is asleep or reconnecting, Changes answers `409 worker_host_asleep` and the transcript waits.
- **Settings.** The gateway tells each core how many worker hosts it has (`CLUSTER_WORKER_HOSTS`, default 1, at most 8) and, if set, how long one sits idle before it sleeps (`CLUSTER_WORKER_IDLE_MINUTES`). workspace-pairing writes them into the core's environment, and quarkd adds hosts `worker-host-<n>` on machines `w<n>` unless `hosts.yaml` names some of its own. With worker hosts, the core itself takes no workers (`QUARK_LOCAL_WORKERS=off`): it only coordinates.
- A live link counts as activity on both actors (workspace-pairing counts bridge traffic), so a linked worker host keeps the core awake. The core puts an idle worker host to sleep, which ends the link.

## Tests

- `crates/quark-relay/tests/dial.rs` runs the real `quark-relay dial` against a fake metadata service and a fake core. It covers a refusal and redial, a nonce welcome, exec over the link, a token renewal landing in the token file, and a redial with the token instead of the nonce.
- `remote_nodes` unit tests:
  - a nonce admits its machine once;
  - a token opens the door next time but not for another instance;
  - knocks from the wrong address or machine are refused without spending the nonce;
  - forged or wrong-kind tokens are refused;
  - nonces survive a restart.
- `crates/quark-relay/tests/accept.rs` runs the real `quark-relay accept`: each connection is a link, and a newer one ends the older one and gets the same workers' port.
- `cluster_machines` unit tests: making, waking, sleeping and linking go through the core's Quark Cloud calls; the knock is one line with the core's own nonce for that machine.
- The gateway's `cluster_workers_test.go`: the machine routes and the link (worker first, knock as given, the answer consumed, bytes after it reach the worker, a suspend or a refusal closes both sides).
- `ec2` unit tests run against a fake CLI. They check that the nonce never appears on the command line, the tags and instance type, and that waking gives a fresh nonce before `start-instances`.
