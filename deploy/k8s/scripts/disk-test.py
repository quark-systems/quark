#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = [
#     "rich>=15.0.0",
# ]
# ///

"""Break a worker host with a disk on the kind cluster in the ways hosts have broken, and check that its files stay.

  scripts/disk-test.py      (the "Cluster test" workflow's test; needs `kind.py up`)
  scripts/disk-test.py --context CLUSTER --in-use      (a cluster with real disks and people's runtimes on it)

--in-use leaves out what would touch anything but the test host: 5, 6 and 7. The test host takes the room of one worker
host, and a privileged pod in a namespace of its own reaches it on its node; both are deleted at the end. The disk is
kept as long as any deleted host's (DISKS_KEEP_DELETED).

Worker hosts are made and put to sleep through workspace-gateway's cluster API, as a core does. No core runs: this is
about the files, and the one agent is started here, not by quarkd. The disk is a directory on the node (k8s/kind/base/actor-disks.yaml), so its speed says what
gVisor costs, not EBS.

1. A new host's home is on a disk, its own user's; speed there against /tmp (memory) and the rest of the sandbox.
2. Its sandbox is killed while Claude Code (its model is scripted-model.py) runs a command: it goes on in the same
   conversation, with the command in it, as quarkd starts a lost worker again (`--continue`). 3. It runs out of memory. 4. It sleeps and wakes. 5. It is told to sleep while the
   node's Substrate daemon is down, so its save fails part-way. 6. It moves to a new template, as for a new image. After
   each: the files are all there, and the host runs again.
7. A host made without a disk is marked `replace`; deleted and made again it has one.
"""

import argparse
import base64
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

from rich.console import Console

console = Console(width=160)
PORT = 18090
DP, SPACE = "dp_disktest", "dp-disktest"
ROOT = Path(__file__).resolve().parent.parent
KUBECTL = ["kubectl"]  # and the context (main)
WORK = "/home/dev/.quark/work"

# The way onto a node: a pod there that shares its processes, and enters its first one's namespaces.
IMAGE = "public.ecr.aws/docker/library/busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec"
NODES = "disk-test"  # the namespace
ON_NODE = ["nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--"]

# On the node: runs a command in the actor's first container. The sandbox belongs to the worker pod, whose namespaces
# runsc needs; its command line names the actor's directory.
EXEC = r"""
set -eu
uid=$1; shift
for p in /proc/[0-9]*; do
  line=$(tr '\0' ' ' < "$p/cmdline" 2>/dev/null) || continue
  case "$line" in *runsc-sandbox*"$uid"*|*" boot "*"$uid"*|*"$uid"*" boot "*) pid=${p#/proc/}; break;; esac
done
[ -n "${pid:-}" ] || { echo "no sandbox for $uid" >&2; exit 90; }
if [ "$1" = kill ]; then kill -9 "$pid"; exit 0; fi
root=$(tr '\0' '\n' < "/proc/$pid/cmdline" | sed -n -e 's/^--*root=//p' | head -1)
[ -n "$root" ] || root=$(tr '\0' '\n' < "/proc/$pid/cmdline" | sed -n '/^--*root$/{n;p;}' | head -1)
parent=$(awk '/^PPid:/{print $2}' "/proc/$pid/status")
runsc=$(find /var/lib/ate/sandbox-asset-cache /var/lib/ate -name runsc -type f 2>/dev/null | head -1)
in="nsenter -t $parent -m -n -i -u -p --"
id=$($in "$runsc" -root "$root" list -format=json | sed -n 's/.*"id":"\([^"]*workspace[^"]*\)".*/\1/p' | head -1)
[ -n "$id" ] || id=$($in "$runsc" -root "$root" list -quiet | tail -1)
exec $in "$runsc" -root "$root" exec -user 1000:1000 "$id" /bin/sh -c "$1"
"""


def run(*cmd: str, stdin: str | None = None, check: bool = True, timeout: int = 600) -> str:
    r = subprocess.run(cmd, input=stdin, capture_output=True, text=True, check=False, timeout=timeout)
    if check and r.returncode:
        raise SystemExit(
            f"failed ({r.returncode}): {' '.join(cmd)[:300]}\n{r.stdout[-2000:]}{r.stderr[-2000:]}"
        )
    return r.stdout


def token() -> str:
    raw = run(
        *KUBECTL, "-n", "agent-system", "get", "secret", "quark-cluster-api", "-o", "jsonpath={.data.token}"
    )
    return base64.b64decode(raw).decode()


def call(method: str, path: str, body: dict | None = None) -> tuple[int, dict]:
    request = urllib.request.Request(
        f"http://localhost:{PORT}/_clusters/{DP}/machines/{path}",
        method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Authorization": f"Bearer {TOKEN}"},
    )
    try:
        with urllib.request.urlopen(request, timeout=660) as r:
            text = r.read()
            return r.status, json.loads(text) if text.strip() else {}
    except urllib.error.HTTPError as e:
        return e.code, {"error": e.read().decode()[:1000]}
    except OSError as e:  # the port-forward ended with the gateway's pod
        return 0, {"error": str(e)}


def until(what: str, check, seconds: int = 300):
    t0 = time.monotonic()
    said = None
    while time.monotonic() - t0 < seconds:
        ok, said = check()
        if ok:
            return said, time.monotonic() - t0
        time.sleep(2)
    raise SystemExit(f"not {what} after {seconds}s: {said}")


def wake(name: str) -> dict:
    """What quarkd does with a host that is down: ask for it until it runs."""

    def ask():
        code, m = call("PUT", name)
        return code == 200 and m.get("state") == "running", (code, m)

    (_, machine), took = until(f"{name} running", ask, 600)
    console.print(f"  {name} runs, {took:.0f}s: {machine}")
    return machine


def state(name: str, *want: str) -> None:
    until(f"{name} {want}", lambda: ((m := call("GET", name)[1]).get("state") in want, m))


def on_node(machine: dict, *cmd: str, check: bool = True) -> str:
    node = machine["node"]
    pod = "node-" + hashlib.sha256(node.encode()).hexdigest()[:10]
    if pod not in run(*KUBECTL, "-n", NODES, "get", "pods", "-o", "name", check=False):
        docs = [
            {
                "apiVersion": "v1",
                "kind": "Namespace",
                "metadata": {
                    "name": NODES,
                    "labels": {"pod-security.kubernetes.io/enforce": "privileged"},
                },
            },
            # No default-deny and allow-dns pair as in network-policy/baseline.yaml: this pod talks to nothing at all.
            {
                "apiVersion": "networking.k8s.io/v1",
                "kind": "NetworkPolicy",
                "metadata": {"name": "default-deny", "namespace": NODES},
                "spec": {"podSelector": {}, "policyTypes": ["Ingress", "Egress"]},
            },
            {
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {"name": pod, "namespace": NODES},
                "spec": {
                    "nodeName": node,
                    "hostPID": True,
                    "restartPolicy": "Never",
                    "automountServiceAccountToken": False,
                    "activeDeadlineSeconds": 7200,
                    "tolerations": [{"operator": "Exists"}],
                    "containers": [
                        {
                            "name": "node",
                            "image": IMAGE,
                            "command": ["sleep", "7200"],
                            "securityContext": {"privileged": True},
                        }
                    ],
                },
            },
        ]
        for doc in docs:
            run(*KUBECTL, "apply", "-f", "-", stdin=json.dumps(doc))
        run(*KUBECTL, "-n", NODES, "wait", "--for=condition=Ready", f"pod/{pod}", "--timeout=180s")
    return run(*KUBECTL, "-n", NODES, "exec", pod, "--", *ON_NODE, *cmd, check=check)


def inside(machine: dict, script: str, check: bool = True) -> str:
    return on_node(machine, "sh", "-c", EXEC, "sh", machine["id"], script, check=check)


def kill(machine: dict) -> None:
    on_node(machine, "sh", "-c", EXEC, "sh", machine["id"], "kill")


def kate() -> list[str]:
    commit = json.loads((ROOT / "k8s/substrate/release.json").read_text())["commit"]
    binary = Path.home() / f".cache/quark-k8s/kubectl-ate-{commit[:7]}"
    return [str(binary), *KUBECTL[1:], "--preview"]


FILES = f"cd {WORK} && find . -type f | sort | xargs sha256sum | sha256sum"


def seconds(machine: dict, script: str) -> float:
    out = inside(machine, f"s=$(date +%s%N); {{ {script}; }} >/dev/null 2>&1; echo $(( $(date +%s%N) - s ))")
    return int(out.split()[-1]) / 1e9


def speeds(machine: dict) -> None:
    for where in ("/home/dev/speed", "/tmp/speed", "/var/tmp/speed"):
        big = seconds(
            machine, f"mkdir -p {where} && dd if=/dev/zero of={where}/big bs=1M count=512 conv=fsync"
        )
        small = seconds(
            machine,
            f"cd {where} && for i in $(seq 40); do mkdir d$i; for j in $(seq 50); do echo $j > d$i/$j; done; done",
        )
        find = seconds(machine, f"find {where} -type f -exec cat {{}} +")
        console.print(
            f"  {where}: 512 MiB written in {big:.1f}s, 2000 small files in {small:.1f}s, all read in {find:.1f}s"
        )
        inside(machine, f"rm -rf {where}")


def gateway_disk(gib: str) -> None:
    run(
        *KUBECTL,
        "-n",
        "agent-system",
        "set",
        "env",
        "deployment/workspace-gateway",
        f"WORKER_HOST_DISK_GIB={gib}",
    )
    run(*KUBECTL, "-n", "agent-system", "rollout", "status", "deployment/workspace-gateway", "--timeout=300s")
    forward()


AGENT = (
    "export PATH=$PATH:/usr/local/bin HOME=/home/dev NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 "
    "ANTHROPIC_BASE_URL=http://127.0.0.1:18999 ANTHROPIC_API_KEY=scripted CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1; "
    f"cd {WORK}/agent; "
)


def model(machine: dict) -> None:
    """The scripted model, on the host: memory, so it goes with the sandbox. Its log is in /tmp."""
    code = base64.b64encode((ROOT / "scripts/scripted-model.py").read_bytes()).decode()
    inside(
        machine,
        f"mkdir -p {WORK}/agent && echo {code} | base64 -d > /tmp/model.py && "
        "(setsid python3 /tmp/model.py /tmp/said >/dev/null 2>&1 </dev/null &) && sleep 2",
    )


def agent_working(machine: dict) -> None:
    """A conversation, and then a command that is still running."""
    model(machine)
    out = inside(machine, AGENT + "timeout 120 claude -p 'remember the word pelican' </dev/null 2>&1")
    assert "ok" in out, out
    inside(
        machine,
        AGENT + "(setsid claude -p 'WORK now' --continue --allowedTools Bash </dev/null >/tmp/agent 2>&1 &)",
    )
    until(
        "the agent's command runs",
        lambda: (
            "yes" in (s := inside(machine, f"[ -e {WORK}/agent/working ] && echo yes; cat /tmp/agent")),
            s,
        ),
        120,
    )


def agent_goes_on(machine: dict) -> None:
    model(machine)
    out = inside(machine, AGENT + "timeout 120 claude -p 'still there?' --continue </dev/null 2>&1")
    said = inside(machine, "tail -1 /tmp/said")
    for part in ("pelican", "WORK now", "sleep 600", "still there?"):
        assert part in said, f"the conversation lost {part!r}: {said[-3000:]} {out}"
    console.print("[green]the agent went on in its conversation[/]")


FORWARD: list[subprocess.Popen] = []
MADE: list[str] = []  # the test host, once it is this trial's own to delete


def forward() -> None:
    while FORWARD:
        p = FORWARD.pop()
        p.terminate()
        p.wait()
    FORWARD.append(
        subprocess.Popen(
            [
                *KUBECTL,
                "-n",
                "agent-system",
                "port-forward",
                "svc/workspace-gateway-clusters",
                f"{PORT}:8090",
            ],
            stdout=subprocess.DEVNULL,
        )
    )
    until("the gateway answers", lambda: ((r := call("GET", ""))[0] == 200, r), 60)


def still_there(machine: dict, want: str, what: str) -> None:
    got = inside(machine, FILES)
    assert got == want, f"files changed by {what}: {got} != {want}"
    inside(machine, f"echo {what!r} > {WORK}/after-{time.time_ns()}")
    console.print(f"[green]{what}: the files are all there[/]")


def main(in_use: bool) -> int:
    forward()
    assert call("GET", "w1")[0] == 404, "the test host is there already: another trial, or delete it first"
    MADE.append("w1")
    console.print("[bold]a new host[/]")
    m = wake("w1")
    assert m.get("disk"), f"made without a disk: {m}"
    assert not m.get("replace"), m
    console.print(
        "  "
        + inside(m, "id; df -h /home/dev | tail -1; ls -ld /home/dev; touch /home/dev/x && rm /home/dev/x")
    )
    speeds(m)
    # Plain files, a repository, and one still being written when the host goes.
    inside(
        m,
        f"mkdir -p {WORK}/p/t && cd {WORK}/p/t && git init -q . && head -c 50000000 /dev/urandom > blob && "
        "for i in $(seq 300); do echo $i > f$i; done && git add f* && "
        "git -c user.name=t -c user.email=t@example.com commit -qm one && echo unsaved > edit && sync",
    )

    def broken(what: str, how) -> None:
        nonlocal m
        console.print(f"[bold]{what}[/]")
        inside(m, "echo in-memory > /tmp/marker")
        want = inside(m, FILES)
        how()
        t0 = time.monotonic()
        m = wake("w1")
        assert not inside(m, "cat /tmp/marker 2>/dev/null || true").strip(), "the old sandbox still runs"
        console.print(f"  back {time.monotonic() - t0:.0f}s after")
        still_there(m, want, what)
        inside(m, f"cd {WORK}/p/t && git fsck --full && git status --short | grep -q edit")

    def crash() -> None:
        kill(m)
        state("w1", "crashed")

    def out_of_memory() -> None:
        # Twice what the template allows, held by one process.
        most = 2 * int(inside(m, "awk '/MemTotal/{print $2}' /proc/meminfo")) * 1024
        inside(m, f"head -c {most} /dev/zero | tail -c {most} | wc -c", check=False)
        console.print(f"  then: {call('GET', 'w1')[1]}")
        # gVisor may end only that process; what is tested is the host itself going.
        if call("GET", "w1")[1].get("state") == "running":
            console.print("  [yellow]the sandbox outlived it[/]: filling /tmp, which is memory too")
            inside(m, f"head -c {most} /dev/zero > /tmp/fill", check=False)
        state("w1", "crashed")

    def sleep() -> None:
        t0 = time.monotonic()
        call("POST", "w1/suspend")
        state("w1", "suspended")
        console.print(f"  asleep in {time.monotonic() - t0:.0f}s")

    def cut_sleep() -> None:
        run(*KUBECTL, "-n", "ate-system", "delete", "pod", "-l", "app=atelet", "--force", "--grace-period=0")
        call("POST", "w1/suspend")
        time.sleep(1)
        console.print(f"  meanwhile: {call('GET', 'w1')[1]}")
        run(*KUBECTL, "-n", "ate-system", "rollout", "status", "daemonset/atelet", "--timeout=180s")
        console.print(f"  then: {call('GET', 'w1')[1]}")

    def new_template() -> None:
        sleep()
        actor = json.loads(run(*kate(), "get", "actor", "w-w1", "-a", SPACE, "-o", "json"))
        old = actor.get("actor", actor)["actorTemplate"]["name"]
        template = json.loads(run(*kate(), "get", "actor-template", old, "-a", SPACE, "-o", "json"))
        template = template.get("actorTemplate", template)
        template.pop("status", None)
        new = re.sub(r"-v(\d+)-disk", r"-v1\1-disk", old)
        assert new != old, old
        template["metadata"] = {"atespace": SPACE, "name": new}
        with tempfile.NamedTemporaryFile("w", suffix=".yaml") as f:
            json.dump(template, f)  # JSON is YAML
            f.flush()
            run(*kate(), "create", "actor-template", "-f", f.name)
        run(*kate(), "update", "actor", "w-w1", "-a", SPACE, "--template", new)
        console.print(f"  {old} -> {new}")

    agent_working(m)
    broken("killed", crash)
    agent_goes_on(m)
    broken("out of memory", out_of_memory)
    broken("asleep and awake", sleep)
    if in_use:
        return 0
    broken("save cut off", cut_sleep)
    broken("moved to a new template", new_template)

    console.print("[bold]a host from before disks[/]")
    assert call("DELETE", "w1")[0] == 204
    gateway_disk("0")
    old = wake("w2")
    assert not old.get("disk"), old
    gateway_disk("20")
    old = call("GET", "w2")[1]
    assert old.get("replace"), f"not marked for replacement: {old}"
    call("POST", "w2/suspend")
    state("w2", "suspended")
    until("w2 deleted", lambda: ((r := call("DELETE", "w2"))[0] == 204, r))
    new = wake("w2")
    assert new.get("disk"), new
    assert not new.get("replace"), new
    console.print("[green]made again with a disk[/]")
    call("DELETE", "w2")
    return 0


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--context", default="kind-quark", help="kubectl context (default: %(default)s)")
    p.add_argument("--in-use", action="store_true", help="touch nothing but the test host")
    a = p.parse_args()
    if not a.in_use and not a.context.startswith("kind-"):
        raise SystemExit("not a kind cluster: --in-use")
    KUBECTL += ["--context", a.context]
    TOKEN = token()
    try:
        sys.exit(main(a.in_use))
    finally:
        if a.in_use:
            for name in MADE:
                console.print(f"{name} deleted: {call('DELETE', name)}")
        for f in FORWARD:
            f.terminate()
        if MADE:
            run(*KUBECTL, "delete", "namespace", NODES, "--ignore-not-found", check=False)
