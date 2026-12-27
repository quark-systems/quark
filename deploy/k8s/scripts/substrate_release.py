"""The pinned Agent Substrate release (k8s/substrate/release.json) and the checks every Substrate script runs on it.

One file names the release quark8s runs: the tag, the commit it dereferences to, the sha256 digest of every released
image index, the gVisor tarballs the SandboxConfig pins, and the sha256 of each upstream file we vendor. Scripts read
it instead of keeping their own copies:

  install_substrate.py, kind.py, workspace.py,   clone `commit` and refuse a checkout whose HEAD is anything else
  substrate_counter_demo.py
  mirror_substrate.py                            copies an image only if ghcr serves the pinned digest; gVisor as before
  install_substrate.py, kind.py                  after ate-setup, every Substrate image running in ate-system must be
                                                 a pinned digest (ate-setup resolves tags itself, so this is the check)
  substrate-bump.py                              writes this file, and `--verify` checks the repo agrees with it

Standard library only, so the uv scripts import it with no extra dependency (`import substrate_release`: a script's
own directory is first on sys.path).
"""

import hashlib
import json
import re
import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RELEASE_FILE = ROOT / "k8s/substrate/release.json"
UPSTREAM = "https://github.com/agent-substrate/substrate.git"
SOURCE_REPO = "ghcr.io/agent-substrate/substrate"

# The images a release publishes (upstream docs/dev/releasing.md "Release images"); mirror_substrate.py copies them all.
IMAGES = (
    "ate-idp-server",
    "ateapi",
    "atecontroller",
    "atelet",
    "atenet",
    "ateworker-gvisor",
    "ateworker-microvm",
    "kubernetes-secrets",
    "objectstore-plugin",
    "podcertcontroller",
    "envoy-dataplane",
)

# Files that pin the worker image by digest. Each must name exactly the release's ateworker-gvisor digest.
WORKER_POOL_FILES = (
    "k8s/eks/platform/workerpool.yaml",
    "k8s/workspaces/workerpool.yaml",
    "k8s/kind/base/workerpool.yaml",
    "k8s/substrate/demo/counter/workerpool.yaml",
)
# Terraform variable defaults that must equal the release tag (ate-setup's --image-tag comes from them).
TERRAFORM_TAG_FILES = (
    "infra/terraform/envs/eks-quark/variables.tf",
    "infra/terraform/envs/eks-quark8s-1/variables.tf",
    "infra/terraform/envs/eks-quark8s-min-1/variables.tf",
)
# Local copy -> upstream path. Vendored files must stay byte-identical to the pinned commit's; a bump that changes one
# stops until it is re-vendored by hand (and its consumers reviewed).
VENDORED = {
    "k8s/substrate/vendor/v1.0.0/pkg/postgressetup/setup.sql": "pkg/postgressetup/setup.sql",
    "services/github-credential-provider/credprovider/credprovider.proto": "api/credprovider/v1/credprovider.proto",
    "services/github-credential-provider/credprovider/credprovider.pb.go": "api/credprovider/v1/credprovider.pb.go",
    "services/github-credential-provider/credprovider/credprovider_grpc.pb.go": "api/credprovider/v1/credprovider_grpc.pb.go",
}

SHA256 = re.compile(r"[0-9a-f]{64}")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}")
TAG = re.compile(r"v\d+\.\d+\.\d+")
WORKER_DIGEST = re.compile(r"ateworker-gvisor@(sha256:[0-9a-f]{64})")
TF_TAG = re.compile(r'variable "substrate_image_tag" \{[^}]*?default\s*=\s*"([^"]+)"', re.DOTALL)


@dataclass(frozen=True)
class GVisorAsset:
    name: str  # SandboxConfig version name (v6, v7, ...)
    release: str  # gVisor release (20261102.0)
    arch: str  # x86_64 | aarch64
    sha256: str


@dataclass(frozen=True)
class Release:
    version: str
    commit: str
    published: str
    images: dict[str, str]  # image name -> index digest (sha256:...)
    gvisor: tuple[GVisorAsset, ...]
    vendored: dict[str, str]  # upstream path -> sha256 at commit

    def image_ref(self, name: str, repo: str = SOURCE_REPO) -> str:
        return f"{repo}/{name}@{self.images[name]}"


def parse(data: dict) -> Release:
    """Release from release.json's content; raises ValueError on anything malformed (the file is a trust root)."""
    rel = Release(
        version=data["version"],
        commit=data["commit"],
        published=data["published"],
        images=dict(data["images"]),
        gvisor=tuple(GVisorAsset(**g) for g in data["gvisor"]),
        vendored=dict(data["vendored"]),
    )
    problems = []
    if not TAG.fullmatch(rel.version):
        problems.append(f"version {rel.version!r} is not vX.Y.Z")
    if not COMMIT.fullmatch(rel.commit):
        problems.append(f"commit {rel.commit!r} is not a full 40-character sha")
    if set(rel.images) != set(IMAGES):
        problems.append(f"images must be exactly {sorted(IMAGES)}")
    problems += [
        f"image {n}: {d!r} is not sha256:<64 hex>" for n, d in rel.images.items() if not DIGEST.fullmatch(d)
    ]
    problems += [
        f"gVisor {g.release}/{g.arch}: bad sha256" for g in rel.gvisor if not SHA256.fullmatch(g.sha256)
    ]
    if not rel.gvisor:
        problems.append("no gVisor assets")
    if set(rel.vendored) != set(VENDORED.values()):
        problems.append(f"vendored must cover exactly {sorted(VENDORED.values())}")
    problems += [f"vendored {p}: bad sha256" for p, s in rel.vendored.items() if not SHA256.fullmatch(s)]
    if problems:
        raise ValueError(f"{RELEASE_FILE.relative_to(ROOT)}: " + "; ".join(problems))
    return rel


def load() -> Release:
    return parse(json.loads(RELEASE_FILE.read_text()))


def dump(rel: Release) -> str:
    return (
        json.dumps(
            {
                "version": rel.version,
                "commit": rel.commit,
                "published": rel.published,
                "images": dict(sorted(rel.images.items())),
                "gvisor": [g.__dict__ for g in rel.gvisor],
                "vendored": dict(sorted(rel.vendored.items())),
            },
            indent=2,
        )
        + "\n"
    )


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def repo_problems(rel: Release, root: Path = ROOT) -> list[str]:
    """Where the repository disagrees with the pinned release (offline; empty means consistent)."""
    problems = []
    want = rel.images["ateworker-gvisor"]
    for f in WORKER_POOL_FILES:
        found = WORKER_DIGEST.findall((root / f).read_text())
        if found != [want]:
            problems.append(f"{f}: ateworker-gvisor digest {found or 'missing'}, release.json has {want}")
    for f in TERRAFORM_TAG_FILES:
        m = TF_TAG.search((root / f).read_text())
        if not m or m[1] != rel.version:
            problems.append(
                f"{f}: substrate_image_tag default {m[1] if m else 'missing'}, release.json has {rel.version}"
            )
    for local, upstream in VENDORED.items():
        if sha256_file(root / local) != rel.vendored[upstream]:
            problems.append(f"{local} differs from upstream {upstream} at {rel.commit[:7]}: re-vendor it")
    return problems


def check_checkout(src: Path, rel: Release) -> None:
    """Refuse a Substrate checkout whose HEAD is not the pinned commit (a stale cache or a moved ref)."""
    head = subprocess.run(
        ["git", "-C", str(src), "rev-parse", "HEAD"], capture_output=True, text=True, check=True
    ).stdout.strip()
    if head != rel.commit:
        raise SystemExit(f"{src} is at {head}, not the pinned Substrate {rel.version} ({rel.commit})")


def running_image_problems(context: str, rel: Release, namespace: str = "ate-system") -> list[str]:
    """Substrate images running in namespace whose digest is not the pinned one for that image name.

    ate-setup takes a tag and resolves it to a digest itself, so a tag moved upstream (or in a mirror) would install
    unnoticed; this compares what actually runs with release.json. Images that are not Substrate's are ignored.
    """
    out = subprocess.run(
        [
            "kubectl",
            "--context",
            context,
            "-n",
            namespace,
            "get",
            "deploy,daemonset,statefulset",
            "-o",
            "json",
        ],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    problems, seen = [], 0
    for item in json.loads(out)["items"]:
        spec = item["spec"]["template"]["spec"]
        for c in spec.get("containers", []) + spec.get("initContainers", []):
            image = c["image"]
            name = image.split("@")[0].split("/")[-1].split(":")[0]
            if name not in rel.images:
                continue
            seen += 1
            digest = image.split("@")[1] if "@" in image else None
            if digest != rel.images[name]:
                kind, obj = item["kind"], item["metadata"]["name"]
                problems.append(
                    f"{kind}/{obj} {c['name']}: {image} is not the pinned {name}@{rel.images[name]}"
                )
    if not seen:
        problems.append(f"no Substrate images found in {namespace}")
    return problems


def kubectl_items(context: str, *what: str) -> list[dict]:
    out = subprocess.run(
        ["kubectl", "--context", context, "get", *what, "-o", "json"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return json.loads(out)["items"]


def upgrading(context: str, rel: Release) -> bool:
    return ordered_upgrade_needed(kubectl_items(context, "deploy", "-n", "ate-system"), rel)


def ordered_upgrade_needed(running: list[dict], rel: Release) -> bool:
    """Whether Substrate is there and any of it is of another release (running: ate-system's Deployments).

    atenet comes after all the ordered steps, so an upgrade that stopped at any of them starts over: each step waits
    for what is unfinished and leaves the rest as it is. A fresh install or a re-run needs no order."""
    if not any(d["metadata"]["name"] == "ate-api-server" for d in running):
        return False
    for d in running:
        for c in d["spec"]["template"]["spec"]["containers"]:
            name = c["image"].split("@")[0].split("/")[-1].split(":")[0]
            if name in rel.images and not c["image"].endswith(rel.images[name]):
                return True
    return False


def pools_left(pools: list[dict], deployments: list[dict], pods: list[dict], image: str) -> list[str]:
    """Worker pools (namespace/name) that have not finished rolling to image, old pods that are still ending included."""
    left = []
    by_name = {(d["metadata"]["namespace"], d["metadata"]["name"]): d for d in deployments}
    for p in pools:
        key = (p["metadata"]["namespace"], p["metadata"]["name"])
        d = by_name.get(key)
        want, st = (d["spec"].get("replicas", 1), d.get("status", {})) if d else (None, {})
        rolled = (
            d is not None
            and d["spec"]["template"]["spec"]["containers"][0]["image"] == image
            and st.get("observedGeneration", 0) >= d["metadata"]["generation"]
            and st.get("updatedReplicas", 0) == want
            and st.get("availableReplicas", 0) == want
        )
        mine = [
            w
            for w in pods
            if (w["metadata"]["namespace"], w["metadata"]["labels"]["ate.dev/worker-pool"]) == key
            and w["status"].get("phase") not in ("Succeeded", "Failed")
        ]
        ending = any(w["metadata"].get("deletionTimestamp") for w in mine)
        if not rolled or ending:
            left.append("/".join(key))
    return left


def saving_hosts(actors: list[dict]) -> list[str]:
    """Worker hosts whose newest save is on its node only, its upload not done (provision.go savePending)."""
    saving = []
    for a in actors:
        saves = [s for s in a.get("status", {}).get("snapshots", []) if s.get("locality")]
        newest = max(saves, key=lambda s: int(s.get("generation", 0)), default={})
        state = newest.get("durableSnapshot", {}).get("state")
        if a["metadata"]["name"].startswith("w-") and state == "SNAPSHOT_STORAGE_STATE_PENDING":
            saving.append(f"{a['metadata']['atespace']}/{a['metadata']['name']}")
    return sorted(saving)


def awake_hosts(actors: list[dict]) -> list[str]:
    """Worker hosts (w-<name>) that a worker pool roll would kill. The gateway puts cores to sleep when their worker
    goes away (idle.go, Eviction); nothing does that for worker hosts, and one saved too late loses its files."""
    asleep = ("ACTOR_STATE_SUSPENDED", "ACTOR_STATE_CRASHED")
    return sorted(
        f"{a['metadata']['atespace']}/{a['metadata']['name']}"
        for a in actors
        if a["metadata"]["name"].startswith("w-") and a.get("status", {}).get("state") not in asleep
    )


def ordered_upgrade(
    context: str, rel: Release, image: str, deploy: Callable[[str], None], say: Callable[[str], None]
) -> None:
    """Upstream's upgrade order (docs/guides/upgrade.md) up to its step 4b: certificates, atelet, the worker pools, then
    ate-api-server and ate-controller, each finished before the next. `ate-setup deploy ate-system` does the rest after
    it, and would do all of it at once without this. For a cluster that upgrading() names. deploy(component) runs ate-setup deploy <component>.

    Both the new image and a changed pod template roll the workers, so an actor can be moved twice."""

    say(f"upgrading Substrate to {rel.version} one component at a time")

    def pools() -> list[dict]:
        return [
            p
            for p in kubectl_items(context, "workerpools.ate.dev", "-A")
            if "gvisor" in [c["name"] for c in p["spec"].get("sandboxClasses", [])]
        ]

    def wait_for_pools() -> None:
        # Each batch of workers has 30 minutes to give up its actors, and its pod an hour to end.
        deadline, said = time.monotonic() + 6 * 3600, None
        while True:
            try:
                left = pools_left(
                    pools(),
                    kubectl_items(context, "deploy", "-A", "-l", "ate.dev/worker-pool"),
                    kubectl_items(context, "pods", "-A", "-l", "ate.dev/worker-pool"),
                    image,
                )
            except subprocess.CalledProcessError as e:  # the API server was away for a moment
                left = [f"unknown ({e.stderr.strip()[-200:]})"]
            if not left:
                return
            if time.monotonic() > deadline:
                raise SystemExit(f"worker pools still rolling after 6 hours: {', '.join(left)}")
            if left != said:
                say(f"waiting for worker pools: {', '.join(left)}")
                said = left
            time.sleep(15)

    deploy("podcertificate-controller")
    deploy("atelet")
    for p in pools():
        if p["spec"]["workerImage"] == image:
            continue
        subprocess.run(
            ["kubectl", "--context", context, "-n", p["metadata"]["namespace"], "patch", "workerpools.ate.dev",
             p["metadata"]["name"], "--type", "merge", "-p", json.dumps({"spec": {"workerImage": image}})],
            check=True,
        )  # fmt: skip
    wait_for_pools()
    deploy("apiserver")
    for name in ("ate-api-server", "ate-idp-server"):
        subprocess.run(
            ["kubectl", "--context", context, "-n", "ate-system", "rollout", "status", f"deploy/{name}",
             "--timeout=15m"],
            check=True,
        )  # fmt: skip
    deploy("ate-controller")
    time.sleep(60)  # for the new controller to have written the pools' Deployments
    wait_for_pools()


def selftest() -> None:
    rel = load()
    assert parse(json.loads(dump(rel))) == rel, "dump/parse round trip"
    bad = json.loads(dump(rel))
    bad["images"]["atenet"] = "latest"
    try:
        parse(bad)
    except ValueError:
        pass
    else:
        raise AssertionError("a tag in place of a digest must be refused")
    bad = json.loads(dump(rel))
    bad["commit"] = bad["commit"][:7]
    try:
        parse(bad)
    except ValueError:
        pass
    else:
        raise AssertionError("an abbreviated commit must be refused")
    assert WORKER_DIGEST.findall("x/ateworker-gvisor@sha256:" + "a" * 64) == ["sha256:" + "a" * 64]
    assert (
        TF_TAG.search('variable "substrate_image_tag" {\n  type = string\n  default = "v9.9.9"\n}')[1]
        == "v9.9.9"
    )
    runs = lambda deployment, image, digest: {
        "metadata": {"name": deployment},
        "spec": {"template": {"spec": {"containers": [{"image": f"r/{image}@{digest}"}]}}},
    }
    old = "sha256:" + "0" * 64
    api = runs("ate-api-server", "ateapi", rel.images["ateapi"])
    router = runs("atenet-router", "atenet", rel.images["atenet"])
    assert not ordered_upgrade_needed([], rel), "a fresh install"
    assert not ordered_upgrade_needed([api, router, runs("postgres", "postgres", old)], rel), "a re-run"
    assert ordered_upgrade_needed([runs("ate-api-server", "ateapi", old), router], rel)
    assert ordered_upgrade_needed([api, runs("atenet-router", "atenet", old)], rel), "stopped after the API"
    pool = {"metadata": {"namespace": "n", "name": "p"}}
    rolled = {
        "metadata": {"namespace": "n", "name": "p", "generation": 2},
        "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": "new"}]}}},
        "status": {"observedGeneration": 2, "updatedReplicas": 1, "availableReplicas": 1},
    }
    pod = {
        "metadata": {"namespace": "n", "labels": {"ate.dev/worker-pool": "p"}},
        "status": {"phase": "Running"},
    }
    ending = {**pod, "metadata": {**pod["metadata"], "deletionTimestamp": "2026-12-27T00:00:00Z"}}
    assert pools_left([pool], [rolled], [pod], "new") == []
    assert pools_left([pool], [rolled], [pod, ending], "new") == ["n/p"], (
        "an old worker may still hold actors"
    )
    assert pools_left([pool], [rolled], [pod], "newer") == ["n/p"], "the controller has not picked it up"
    assert pools_left([pool], [], [], "new") == ["n/p"]
    actor = lambda name, state: {
        "metadata": {"atespace": "c", "name": name},
        "status": {"state": f"ACTOR_STATE_{state}"},
    }
    assert awake_hosts([actor("w-1", "SUSPENDED"), actor("core", "RUNNING"), actor("w-3", "CRASHED")]) == []
    save = lambda generation, state: {
        "locality": "n",
        "generation": str(generation),
        "durableSnapshot": {"state": f"SNAPSHOT_STORAGE_STATE_{state}"},
    }
    host = lambda *saves: {**actor("w-1", "SUSPENDED"), "status": {"snapshots": list(saves)}}
    assert saving_hosts([host(save(9, "COMPLETED"), save(10, "PENDING"))]) == ["c/w-1"]
    assert saving_hosts([host(save(9, "PENDING"), save(10, "COMPLETED")), host()]) == []
    assert awake_hosts([actor("w-2", "SUSPENDING"), actor("w-1", "RUNNING")]) == ["c/w-1", "c/w-2"]
