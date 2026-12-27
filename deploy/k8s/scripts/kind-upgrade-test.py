#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = [
#     "rich>=15.0.0",
# ]
# ///

"""Upgrade Substrate on a kind cluster from what an earlier commit pins to what this checkout pins, with actors on it.

  scripts/kind-upgrade-test.py <git ref>      (the "Cluster test" workflow's upgrade_from; needs no cluster yet)

1. The earlier commit's `kind.py up --substrate-only` and its counter demo, from a worktree of it.
2. Two counter actors, each counted up to 3: `asleep` is put to sleep; `w-awake`, named like a worker host, runs.
3. This checkout's `kind.py up --substrate-only` must refuse while w-awake runs, and change nothing.
4. With w-awake asleep too it must succeed: install_substrate checks that every image is the pinned one.
5. Both actors must wake with their files. Whether their memory came along is only printed: it does when the new
   release still runs the gVisor version they were put to sleep on.
"""

import argparse
import json
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from rich.console import Console

console = Console()
ROOT = Path(__file__).resolve().parent.parent
CONTEXT, SPACE, PORT = "kind-quark", "ate-demo-counter", 8010
ASLEEP, AWAKE = (
    "asleep",
    "w-awake",
)  # w-: a worker host's name (services/workspace-gateway/cluster_workers.go)


def run(*cmd: str, cwd: Path = ROOT) -> str:
    console.print(f"[dim]$ {' '.join(cmd)}[/]")
    r = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, text=True, check=False)
    if r.returncode:
        raise SystemExit(f"command failed ({r.returncode}): {' '.join(cmd)}\n{r.stdout[-2000:]}")
    return r.stdout


def kate(root: Path) -> list[str]:
    commit = json.loads((root / "k8s/substrate/release.json").read_text())["commit"]
    return [str(Path.home() / f".cache/quark-k8s/kubectl-ate-{commit[:7]}"), "--context", CONTEXT]


def count(ate: list[str], actor: str) -> dict[str, int]:
    """One request to the counter actor, which wakes it: its memory, file and rootfs counts."""
    proxy = subprocess.Popen(
        [*ate, "proxy", "actor", actor, "-a", SPACE, f"{PORT}:80"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        body = ""
        for _ in range(20):
            time.sleep(3)
            body = subprocess.run(
                ["curl", "-s", "-m", "60", "-X", "POST", f"http://localhost:{PORT}"],
                capture_output=True,
                text=True,
                check=False,
            ).stdout
            if found := re.findall(r"preserved (memory|file|rootfs) count(?:er)?: (\d+)", body):
                return {k: int(v) for k, v in found}
        raise SystemExit(f"{actor} did not answer: {body[:500]!r}")
    finally:
        proxy.terminate()
        proxy.wait()


def images() -> str:
    jsonpath = '{range .items[*]}{.metadata.name} {.spec.template.spec.containers[*].image}{"\\n"}{end}'
    return run(
        "kubectl", "--context", CONTEXT, "-n", "ate-system", "get", "deploy,ds", "-o", f"jsonpath={jsonpath}"
    )


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("ref", help="the commit, branch or tag to upgrade from")
    a = p.parse_args()

    with tempfile.TemporaryDirectory(prefix="kind-upgrade-") as d:
        tree = Path(d) / "from"
        run("git", "worktree", "add", "--detach", str(tree), a.ref)
        try:
            old = tree / "deploy/k8s"
            run("scripts/kind.py", "up", "--substrate-only", cwd=old)
            run("scripts/kind.py", "demo", cwd=old)
            ate = kate(old)
        finally:
            run("git", "worktree", "remove", "--force", str(tree))
    for actor in (ASLEEP, AWAKE):
        run(*ate, "create", "actor", actor, "-a", SPACE, "--template", "counter")
        for want in (1, 2, 3):
            got = count(ate, actor)
            assert (got["memory"], got["file"]) == (want, want), f"{actor}: {got}, want {want}"
    run(*ate, "suspend", "actor", ASLEEP, "-a", SPACE, "--mode=sync")

    before = images()
    r = subprocess.run(
        ["scripts/kind.py", "up", "--substrate-only"], cwd=ROOT, capture_output=True, text=True, check=False
    )
    said = r.stdout + r.stderr
    assert r.returncode, "the upgrade must refuse while a worker host is awake"
    assert "worker hosts are awake" in said, said[-2000:]
    assert images() == before, "a refused upgrade must change nothing"
    console.print("[green]refused while a worker host was awake[/]")

    run(*ate, "suspend", "actor", AWAKE, "-a", SPACE, "--mode=sync")
    t0 = time.monotonic()
    run("scripts/kind.py", "up", "--substrate-only")
    console.print(f"[green]upgraded[/] in {time.monotonic() - t0:.0f}s")

    for actor in (ASLEEP, AWAKE):
        got = count(ate, actor)
        assert got["file"] == 4, f"{actor} lost its files: {got}"
        console.print(
            f"[green]{actor} kept its files[/]; memory {'kept' if got['memory'] == 4 else 'lost'}: {got}"
        )
    run("scripts/kind.py", "demo")
    return 0


if __name__ == "__main__":
    sys.exit(main())
