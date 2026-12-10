# Quark on AWS

Status: first stood up in us-west-2 on 2026-12-10: network, control plane, one data plane, the node image, the probe and the hibernation spike. Code: `deploy/aws/`. The pieces they run:
- [the control plane](remote-control-plane.md)
- [quarkd as a core](remote-core.md)
- [cloud nodes](remote-nodes.md)
- [remote auth](remote-auth.md)

**Names.** People see the remote deployment the way they see the Fleet view: hosts running coordinators and workers. The app and its glossary ([app/GLOSSARY.md](../../app/GLOSSARY.md)) say:

| What people read | In these docs and the code |
|---|---|
| Quark Cloud | the control plane (`quark-control`) |
| Quark Cluster | a data plane (`quark-dp-<name>`, `data_plane` in the API) |
| Coordinator host | the core (`quarkd serve --role core`) |
| Worker host | a node (an EC2 worker host running `quark-relay`) |

One AWS account and region holds a shared control plane and one data plane per team, in a VPC of their own with no routes to any corporate network. Everything is CloudFormation through the AWS CLI, tagged `quark:stack`, `quark:owner` and `quark:managed-by`, and taken down by one script.

```
internet ──HTTPS──▶ CloudFront (one distribution per control plane / data plane)
                      │ VPC origin (private), adds X-Quark-Origin + X-Quark-Target
                      ▼
                    internal ALB + AWS WAF ── rule per target, 403 otherwise
                      ├─▶ quark-control (Fargate) ──▶ RDS Postgres
                      └─▶ core of dp_… (EC2, ASG of one) :8443
                                         ▲ :8444 relay dial-in
                    nodes of dp_… (EC2, private subnet) ──NAT──▶ GitHub, model APIs
```

## Stacks

| Stack | Template | Holds |
|---|---|---|
| `<name>-network` | `stacks/network.yaml` | VPC (/16, two AZs), public and private subnets, one NAT gateway, an S3 gateway endpoint, the private zone `<name>.internal`, the artifacts bucket, and the origin secret |
| `<name>-control` | `stacks/control.yaml` | ECR repository, internal ALB, WAF, CloudFront VPC origin and distribution, RDS Postgres, quark-control on Fargate, its signing-key and OAuth secrets |
| `<name>-dp-<slug>` | `stacks/dataplane.yaml` | One data plane, described below |

A data plane stack holds:
- its KMS key and its state bucket (SSE-KMS, versioned; Litestream);
- the core's data volume (`CoreDataSize` GiB of encrypted gp3, mounted at `/var/lib/quark`). It holds workspaces, coordinator conversations, Beads, Project repos and worktrees, and outlives any one core. A volume lives in one zone, so the core group uses only the first private subnet;
- its core and node security groups;
- the core's and the node's IAM roles;
- the node launch template;
- the core's launch template and its Auto Scaling group of one;
- the ALB rule and target group, and its own CloudFront distribution.

**No domain needed.** Each CloudFront distribution's `*.cloudfront.net` name is the HTTPS address. CloudFront reaches the ALB through a VPC origin, so the ALB is internal and has no public address. The ALB answers only requests carrying the origin secret that CloudFront adds, and routes on `X-Quark-Target` (`control`, or a data plane id). The origin secret lives in Secrets Manager, and the stacks read it as a dynamic reference. WAF runs AWS's common and known-bad-input rule groups and a per-client rate limit, counted on `X-Forwarded-For` because the source is a CloudFront edge. Every request still needs its token.

**What each role can do.**
- **The core:** its own bucket, KMS key and `quark/<dp>/*` secrets. It can launch instances only when they are tagged with its data plane, and start, stop, modify or terminate only instances carrying that tag. It can pass only its node role and upsert only its own DNS name.
- **A node:** Session Manager only. Workers can reach the metadata service and that role, so it holds nothing else.
- **quark-control's task role:** nothing. Its execution role reads only its three secrets.

**Networking.**
- **Nodes:** egress is 443 and 80 to the internet and 8444 to their own core. Nothing is allowed inbound.
- **Cores:** inbound is 8443 from the ALB and 8444 from their own nodes.
- **No routes out of the VPC** except through the NAT. [The default-deny probe](#the-default-deny-probe) checks all of it from inside real instances.

## Standing it up

Every script reads its settings from the environment. Account ids, VPC ids and address ranges stay out of the repository.

```sh
export QUARK_AWS_PROFILE=<profile>          # required
export QUARK_AWS_REGION=us-west-2            # default
export QUARK_ADMIN_GITHUB_LOGIN=<login>      # the first admin
export QUARK_LAUNCH_TAGS=Environment=dev,Service=quark   # if the account's policies require tags on new instances
deploy/aws/scripts/up.sh all pilot           # or step by step:
deploy/aws/scripts/up.sh network
deploy/aws/scripts/up.sh control             # builds and pushes the image, makes the signing key
deploy/aws/scripts/up.sh dataplane pilot     # bootstraps org + data plane, then the core; run again to ship a new build (replaces the core)
deploy/aws/scripts/up.sh node-image pilot    # bakes the node image (~15 min)
deploy/aws/scripts/probe.sh pilot            # once a node runs
```

What `dataplane` does:

1. It builds `quarkd` and `quark-relay` for Linux arm64 in Docker, and stages them with Litestream v0.3.13 (from its GitHub release) in the artifacts bucket.
2. It makes a registration code (`openssl rand`) and runs `quark-control bootstrap` as a one-off Fargate task with the code's **hash**. That creates the admin, the org and the pending data plane, and the task prints the data plane's id.
3. It deploys the data-plane stack with the core stopped, then puts the code in `quark/<dp>/core/registration-code`, encrypted with the data plane's key. The code goes over stdin, never on a command line.
4. It starts the core. On boot the core:
   - attaches the data volume (waiting while a replaced core lets go of it), makes a file system only on a blank one, and mounts it as the quark user's home;
   - restores its SQLite databases from Litestream, if there is a replica;
   - upserts `core-<slug>.<name>.internal`;
   - writes `hosts.yaml` with `node-1..N` and `backends.yaml` pointing at the node launch template;
   - starts `litestream replicate` and `quarkd serve --role core`, which spends the registration code.

`node-image` bakes the node image. A builder instance (AL2023 arm64, in the data plane's private subnet and node security group) runs `deploy/aws/node/setup.sh`:
- git, tmux, Node and the GitHub CLI;
- the Claude Code and Codex CLIs;
- bubblewrap where it is packaged;
- the `quark` user;
- `quark-relay` and its `quark-relay-dial` service.

The builder then powers off. The image is made from it, the builder is terminated, and the data-plane stack is updated so its node launch template uses the image.

**Sign-in** waits for a GitHub OAuth app. Until it exists the control plane serves keys, registration and heartbeats, and answers sign-in with 503. To turn sign-in on:
1. Create the app with the callback URL in the control stack's `GitHubCallbackUrl` output.
2. Put `{"client_id": …, "client_secret": …}` in `<name>/control/github-oauth`.
3. Run `up.sh control` again.

**GitHub for agents** comes from the same App's installation tokens. Its id and private key go in `<name>/control/github-app`; see [GitHub on a data plane](remote-github.md).

## The default-deny probe

`probe/flows.tsv` lists every flow a node or a core may and may not open, and why: its own core's dial-in port, its core's API, SSH, Postgres, the metadata service, the ALB (closed: it takes only CloudFront's origin addresses), GitHub, a model API, a registry, SSH to GitHub, an arbitrary port, and private ranges outside the VPC. `scripts/probe.sh <slug>` sends `probe/probe.sh` and the table to a running node and to the core through Session Manager. Each instance dials every row, and the probe fails on any row whose result differs. Run it after any change to the network or the security groups.

## Taking it down

```sh
deploy/aws/scripts/down.sh dataplane pilot   # nodes, the stack, its secrets (7-day recovery)
deploy/aws/scripts/down.sh all               # every data plane, node images, control, network
deploy/aws/scripts/down.sh all --purge       # also state buckets and secrets, at once
```

Nodes belong to the core, not to the stack. So `down.sh` first scales the core to zero, then terminates every instance tagged with the data plane before it deletes the stack.

Without `--purge` it keeps:
- each data plane's state bucket;
- its secrets, deleted with the recovery window;
- RDS's final snapshot.

## Cost

These are list prices in us-west-2, on demand. The fixed part is about $115 a month for one team:

| Item | Monthly |
|---|---|
| ALB | $22 |
| NAT gateway | $33 + $0.045/GB |
| RDS db.t4g.micro, 20 GB | $14 |
| quark-control, one Fargate Arm task (0.25 vCPU) | $8 |
| Core, t4g.medium + 30 GB | $27 |
| KMS key, secrets, CloudFront, WAF | about $13 |

A busy m8g.xlarge node costs about $0.18 an hour. A stopped node costs about $8 a month for its 100 GB of disk.

## What the first stand-up showed (the AWS-6 spike)

Run on 2026-12-10 in us-west-2 with an m8g.xlarge node:

- **Cold start:** the core creates a node and the node dials in 15 to 30 seconds later.
- **Hibernation works.** A node with a live tmux session hibernated in 16 seconds and was running again 18 seconds after the start call. Its boot time was unchanged, the session and its process were still there, and its relay was back on the core 2 seconds after resuming, on the token it already held. The node's user data can be replaced while it is hibernated.
- **The default-deny probe:** all 16 flows as the table says, from a node and from the core. The load balancer is closed to nodes, not just answering 403, because it takes traffic only from CloudFront's origin addresses.
- **Git through the NAT:** a shallow clone of a GitHub repository took about a second. Pushing needs a signed-in user and is part of the client test.
- **A replaced core comes back whole.** The next core mounts the same data volume, so workspaces, conversations and Beads are still there. Litestream also keeps the databases in S3, and a systemd path unit copies the registration, epoch and outstanding node nonces to `s3://<state>/remote/` on every change. A new core uses both only when the volume is blank. Before the data volume existed, a replaced core lost every workspace and conversation.

Things the account needed:

- **Launch tags.** The account's service control policy refuses `RunInstances` without `Environment` and `Service` tags. `QUARK_LAUNCH_TAGS` puts up to two tags on every stack, the core and its volumes, every node (through `backends.yaml`), and the image builder.
- **CloudFront's prefix list.** A VPC origin reaches the ALB from CloudFront's origin-facing addresses, not from inside the VPC, so the ALB's security group allows the `com.amazonaws.global.cloudfront.origin-facing` prefix list.
- **Bash 3.2.** macOS ships bash 3.2, so the scripts avoid features that need newer versions.

Bugs the stand-up found in the code, all fixed:

- **The AWS CLI and `file:///dev/stdin`.** On Linux the CLI reads a parameter file twice, and a pipe is empty the second time. Input now goes through a private `mktemp` file (`quark_backends::aws_stdin_via_file`).
- **User data.** `run-instances` input takes the text itself, and only `modify-instance-attribute` takes base64.
- **Launch template versions.** Nodes launch from `$Latest`, because CloudFormation leaves `$Default` at the first version.
