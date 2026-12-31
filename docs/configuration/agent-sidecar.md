# Agent sidecar

A Quark Cloud deployment can run a daemon of its own beside the coding agents
in every actor of its Quark Clusters: the core and each worker host. This is
the agent sidecar. The deployment adds it to the workspace image, whose
supervisor starts it (deploy/k8s/images/README.md, "Agent sidecar"). Quark
writes its settings in every actor and gives every agent the variables that
point at it. Quark doesn't know or care what the sidecar does.

## Off unless set

A Quark Cloud deployed without a sidecar has none. Its Clusters are told so,
and then nothing is written, no agent gets a variable, no worker host is sent
a command and nothing about it is shown. Data planes that aren't Quark
Clusters are never told anything (`404`).

## Settings

quark-control reads two variables when it starts:

| Variable | What it holds |
| --- | --- |
| `QUARK_CONTROL_AGENT_SIDECAR_CONFIG` | The sidecar's settings: a JSON object whose keys are `AGENT_SIDECAR_` followed by upper-case letters, digits and `_`. Unset or blank: no sidecar. `{}`: a sidecar with only the settings Quark adds. |
| `QUARK_CONTROL_AGENT_SIDECAR_AGENT_ENV` | Optional. The variables every agent starts with, such as the sidecar's address: a JSON object of variable names and values. Only with a sidecar. |

Every value is a string of one line, without a single quote (`'`): the
settings file holds each in single quotes, and the supervisor only strips
them. Use double quotes inside a value instead.

One setting has a meaning Quark knows: `AGENT_SIDECAR_SETUP_COMMAND`, an
optional command line the supervisor runs once (with `bash -c`) before the
sidecar's first start. Quark adds three settings itself, which the deployment
may not set:

| Setting | What it is |
| --- | --- |
| `AGENT_SIDECAR_USER_ID` | The Quark Cloud id of the person who owns the runtime. |
| `AGENT_SIDECAR_ORG_ID` | Their org's id. |
| `AGENT_SIDECAR_RUNTIME_ID` | This actor's own id: `<data plane id>-core` on the core and `<data plane id>-<worker host id>` on a worker host, such as `dp_abc123-worker-host-1`. It is the same after a cold boot or a snapshot resume and different in every actor, and it never comes from a hostname. Use it where the sidecar needs a stable identity of its own, such as an install key. |

Every setting reaches the sidecar as an environment variable, and nothing in
the file is expanded. To give the sidecar `AGENT_SIDECAR_RUNTIME_ID` under a
name of its own, refer to it in the setup command, which runs in the same
environment, or in the sidecar's own start:

```sh
# <instance>/agent-sidecar.env
AGENT_SIDECAR_SETUP_COMMAND=agent-sidecar setup --install-id "$AGENT_SIDECAR_RUNTIME_ID"
```

quark-control refuses to start with a malformed value and says which key is
wrong. Each object holds at most 64 keys, names are at most 128 bytes and
values at most 4096 bytes.

Agents can't be given these variables, because Quark sets them for each agent
itself or they change how every program in the actor runs:

| Variables | Why |
| --- | --- |
| `QUARK_*` | How an agent reaches Quark, its task and its secrets |
| `GH_*`, `GITHUB_TOKEN` | The Project's GitHub access |
| `GIT_*` | The commit identity on worker hosts |
| `AWS_CONTAINER_*` | The Project's AWS credentials endpoint |
| `LD_*` | The dynamic linker |
| `PATH`, `HOME`, `SHELL`, `USER` | Where programs are found, keep their files, which shell and user they run as |

The deployment's variables apply over a harness's own defaults, but never over
what Quark sets for an agent: its account's variables, its Project's
credentials and Quark's own.

### On EKS

`scripts/eks.py` reads an optional `agent-sidecar.env` in the instance's
settings directory. It holds the whole sidecar:

- `AGENT_SIDECAR_URL_ARM64` and `AGENT_SIDECAR_SHA256_ARM64` (and the same two
  with `_AMD64`) add the binary to the workspace image, as one more layer on
  the published image in the deployment's own ECR (deploy/k8s/images/README.md).
- Every other `AGENT_SIDECAR_<KEY>=<value>` line is a setting.
- `AGENT_ENV_<NAME>=<value>` gives every agent `<NAME>`.

```sh
# <instance>/agent-sidecar.env
AGENT_SIDECAR_URL_ARM64=https://downloads.example.com/agent-sidecar-arm64
AGENT_SIDECAR_SHA256_ARM64=<sha256>
AGENT_SIDECAR_SETUP_COMMAND=agent-sidecar setup --install-id "$AGENT_SIDECAR_RUNTIME_ID"
AGENT_SIDECAR_LISTEN=127.0.0.1:4141
AGENT_ENV_SIDECAR_URL=http://127.0.0.1:4141
```

Secrets don't go in that file. Put them, as settings or agent variables, in a
file of your own and store them in Secrets Manager under
`<cluster>/quark-cloud/agent-sidecar`:

```sh
scripts/eks.py --instance DIR agent-sidecar-secrets --file sidecar-secrets.env
```

`deploy` merges both into the `quark-cloud` Secret (`agent-sidecar-config`,
`agent-sidecar-agent-env`), which the quark-control Deployment maps to the two
variables, each `optional: true`. Any of it set (a binary, a setting or an
agent variable) turns the sidecar on; an installed sidecar with no settings of
its own still gets the file with Quark's three. A key set in both places, a
key Quark writes itself, or one with neither prefix stops the deploy before
anything changes.

## What every actor gets

The settings file is `/tmp/quark-agent-sidecar/config.env`: a comment, then
one `KEY='value'` line per setting in key order. The supervisor parses it, and
a shell reads it the same way with `set -a`:

```sh
# The agent sidecar's settings, from Quark Cloud. quarkd replaces this file when they change.
AGENT_SIDECAR_LISTEN='127.0.0.1:4141'
AGENT_SIDECAR_ORG_ID='org_…'
AGENT_SIDECAR_RUNTIME_ID='dp_…-core'
AGENT_SIDECAR_SETUP_COMMAND='agent-sidecar setup --install-id "$AGENT_SIDECAR_RUNTIME_ID"'
AGENT_SIDECAR_USER_ID='usr_…'
```

```sh
set -a; . /tmp/quark-agent-sidecar/config.env; set +a
```

It belongs to the actor's user (UID 1000): the directory is `0700` and the
file `0600`. quarkd replaces it whole, through a temporary file renamed over
it, and only when its contents change, so the sidecar reads the old file or
the new one, and the supervisor restarts the sidecar only for a real change.

- **The core** asks Quark Cloud (`GET /v1/data-planes/{dp}/agent-sidecar`)
  when quarkd starts, waiting up to 10 seconds so agents started after a cold
  boot already have the variables. It asks again every five minutes, or 30
  seconds after a failed ask. A failed ask keeps the last answer.
- **Each worker host** gets the same file, with its own
  `AGENT_SIDECAR_RUNTIME_ID`, over its relay when it connects (after it wakes
  or cold-boots) and after every ask.
- `/tmp` is tmpfs in an actor: a memory snapshot keeps the file and a cold
  boot drops it. The next start or connection writes it again.
- **Agents** get the variables when they start. A change reaches an agent
  that is already running at its next start.
- **Turned off** (redeployed without a sidecar), the file is removed from the
  core and from its worker hosts, and agents started after that get none of
  the variables. The supervisor leaves a sidecar that is already running
  alone until the actor's next cold boot.

Everything in an actor runs as the same user, so agents can read the settings
file. Keep in it only what the sidecar needs.

Other files can go beside `config.env` in `/tmp/quark-agent-sidecar`, such as
a person's rotating credentials. quarkd's `agent_sidecar` module writes,
pushes and removes every file there the same way.
