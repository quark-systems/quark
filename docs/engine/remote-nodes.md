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

## Tests

- `crates/quark-relay/tests/dial.rs` runs the real `quark-relay dial` against a fake metadata service and a fake core. It covers a refusal and redial, a nonce welcome, exec over the link, a token renewal landing in the token file, and a redial with the token instead of the nonce.
- `remote_nodes` unit tests:
  - a nonce admits its machine once;
  - a token opens the door next time but not for another instance;
  - knocks from the wrong address or machine are refused without spending the nonce;
  - forged or wrong-kind tokens are refused;
  - nonces survive a restart.
- `ec2` unit tests run against a fake CLI. They check that the nonce never appears on the command line, the tags and instance type, and that waking gives a fresh nonce before `start-instances`.
