#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = [
#     "boto3[crt]>=1.44.20",  # crt: needed for `aws login` (login_session) profiles
#     "awscrt>=0.38.0",
#     "rich>=15.0.0",
# ]
# ///

"""Install the pinned Agent Substrate release (k8s/substrate/release.json; gVisor only) on the eks-quark8s-1 EKS cluster.

1. Fresh-clones upstream at the pinned commit into a new temp dir (refusing any other HEAD), applies
   k8s/substrate/patches/ate-setup-aws.patch and copies k8s/substrate/overlay/aws
   into manifests/ate-install/aws (see k8s/substrate/README.md).
2. Reads every input from `terraform output` and Secrets Manager at run time; the
   Postgres DSNs reach ate-setup only through its environment.
3. Runs `go run ./cmd/ate-setup --aws deploy ate-system`. Over an earlier release it first upgrades one component at a
   time, in upstream's order (substrate_release.ordered_upgrade), which replaces every worker: it refuses while a
   worker host is awake.
4. Re-applies the gVisor SandboxConfig with s3:// URLs for our assets mirror (same
   sha256 as upstream's gs:// ones), because ate-setup applies the stock gs:// one.
5. Fails unless every Substrate image running in ate-system is the digest release.json pins: ate-setup resolves the
   tag itself, so a tag moved in ECR or ghcr would otherwise install unnoticed.

Prereqs: go, git, kubectl, terraform; RDS already bootstrapped
(scripts/bootstrap_substrate_db.py). Re-running is safe (ate-setup is idempotent).
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path
from urllib.parse import quote

import boto3
import substrate_release
from rich.console import Console

console = Console()

ROOT = Path(__file__).resolve().parent.parent
SUBSTRATE = ROOT / "k8s/substrate"
RELEASE = substrate_release.load()
UPSTREAM, COMMIT = substrate_release.UPSTREAM, RELEASE.commit
# Clients atenet-router lets reach actors: `kubectl ate proxy` (counter demo, ws-open), workspace-gateway and the SSH gateway.
INGRESS_SPIFFE_IDS = [
    "spiffe://cluster.local/ns/ate-system/sa/atenet-client",
    "spiffe://cluster.local/ns/agent-system/sa/workspace-gateway",
    "spiffe://cluster.local/ns/agent-system/sa/ssh-gateway",
]

# atenet-egress's only credential provider: GitHub App user tokens (services/github-credential-provider). `name` is the
# host of the ate-secret:// URIs in k8s/workspaces/egress-policy.yaml; the gateway expects the address host as the SAN
# of the provider's servicedns cert. Changing this rolls atenet-egress (open egress connections drop; actors don't restart).
CREDENTIAL_PROVIDER = {
    "name": "github.quark8s.internal",
    "address": "github-credential-provider.agent-system.svc:50051",
}
# ate-setup refuses a deploy that leaves this unset. Without GitHub there is no provider to dial.
CREDENTIAL_PROVIDER_OFF = {"enabled": False}
# Substrate features still behind a gate: worker hosts' disks (k8s/platform/actor-disks) are external volumes.
PREVIEW = "ExternalVolumes"


def run(
    cmd: list[str],
    *,
    cwd: Path | None = None,
    env: dict | None = None,
    stdin: str | None = None,
) -> str:
    console.print(f"[dim]$ {' '.join(cmd)}[/]")
    r = subprocess.run(
        cmd,
        check=False,
        cwd=cwd,
        env=env,
        input=stdin,
        text=True,
        capture_output=stdin is not None,
    )
    if r.returncode:
        raise SystemExit(f"command failed ({r.returncode}): {cmd[0]} {cmd[1] if len(cmd) > 1 else ''}")
    return r.stdout or ""


def refuse_awake_hosts(src: Path, env: dict, context: str, token_file: str | None, override: str) -> None:
    """An upgrade replaces every worker, so it doesn't start while a worker host would lose work (awake_hosts)."""
    r = subprocess.run(
        ["go", "run", "./cmd/kubectl-ate", "--context", context,
         *(["--token-file", token_file] if token_file else []), "get", "actors", "-A", "-o", "json"],
        cwd=src, env=env, capture_output=True, text=True, check=False,
    )  # fmt: skip
    if r.returncode:
        raise SystemExit(f"listing actors failed: {r.stderr.strip()}")
    actors = json.loads(r.stdout).get("actors", [])
    if saving := substrate_release.saving_hosts(actors):
        raise SystemExit(
            f"worker hosts' last saves are still being uploaded: {', '.join(saving)}. They are on one node only until "
            f"then. Try again once they are done, or go ahead anyway with {override}."
        )
    if awake := substrate_release.awake_hosts(actors):
        raise SystemExit(
            f"worker hosts are awake: {', '.join(awake)}. Workers are about to be replaced, and they would go back to "
            f"their last save. Put them to sleep first, or go ahead anyway with {override}."
        )


REGION_LINE = "              - name: AWS_REGION\n                value: us-east-1\n"


def set_overlay_region(overlay: Path, region: str) -> None:
    """The overlay's object-store plugins (atelet, ate-api-server) ship AWS_REGION=us-east-1. S3 answers 301 when the
    region is wrong, so atelet can't fetch the gVisor asset and no worker takes actors: write the install's region."""
    for name in ("atelet", "ate-api-server"):
        k = overlay / name / "kustomization.yaml"
        text = k.read_text()
        if text.count(REGION_LINE) != 1:
            raise SystemExit(f"{k}: expected one AWS_REGION us-east-1 entry to template")
        k.write_text(text.replace(REGION_LINE, REGION_LINE.replace("us-east-1", region)))


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--profile", default="default")
    p.add_argument("--region", default="us-east-1")
    p.add_argument("--context", default="eks-quark8s-1")
    p.add_argument("--tf-dir", default=str(ROOT / "infra/terraform/envs/eks-quark8s-1"))
    p.add_argument(
        "--src",
        help="reuse this existing checkout (already patched) instead of a fresh clone",
    )
    p.add_argument("--rollout-timeout", default="10m")
    p.add_argument("--minimal", action="store_true", help="use bundled PostgreSQL on EBS")
    p.add_argument("--without-github", action="store_true", help="skip the GitHub credential provider")
    p.add_argument(
        "--bootstrap-owners",
        help="comma-separated principals that are always Substrate global owners (default: upstream's ate-client SA)",
    )
    p.add_argument(
        "--ate-token-file", help="ate-api bearer token that may list actors (default: ate-client's)"
    )
    p.add_argument(
        "--evict-worker-hosts",
        action="store_true",
        help="upgrade although worker hosts are awake: they go back to their last save",
    )
    p.add_argument(
        "--check-worker-hosts",
        action="store_true",
        help="install nothing: only fail if replacing the workers now would lose a worker host's work",
    )
    a = p.parse_args()

    env0 = {
        **os.environ,
        "AWS_PROFILE": a.profile,
        "AWS_REGION": a.region,
        "AWS_DEFAULT_REGION": a.region,
    }
    tfo = {
        k: v["value"]
        for k, v in json.loads(
            subprocess.run(
                ["terraform", f"-chdir={a.tf_dir}", "output", "-json"],
                env=env0,
                text=True,
                capture_output=True,
                check=True,
            ).stdout
        ).items()
    }
    if not a.check_worker_hosts and tfo["substrate_image_tag"] != RELEASE.version:
        raise SystemExit(
            f"terraform output substrate_image_tag is {tfo['substrate_image_tag']}, release.json pins {RELEASE.version}: "
            "terraform apply first"
        )
    sess = boto3.Session(profile_name=a.profile, region_name=a.region)

    def dsn(which: str) -> str:
        sm = sess.client("secretsmanager")
        s = json.loads(sm.get_secret_value(SecretId=tfo["rds_login_secret_arns"][which])["SecretString"])
        return (
            f"postgres://{quote(s['username'], safe='')}:{quote(s['password'], safe='')}"
            f"@{tfo['rds_endpoint']}:{tfo['rds_port']}/{tfo['rds_db_name']}?sslmode=verify-full&sslrootcert=/run/postgres-server-ca/server-ca.pem"
        )

    work = Path(a.src) if a.src else Path(tempfile.mkdtemp(prefix="substrate-install-")) / "src"
    if not a.src:
        run(["git", "clone", "-q", UPSTREAM, str(work)])
        run(["git", "checkout", "-q", COMMIT], cwd=work)
    substrate_release.check_checkout(work, RELEASE)
    if not a.src:
        run(["git", "apply", str(SUBSTRATE / "patches/ate-setup-aws.patch")], cwd=work)
    if a.check_worker_hosts:
        refuse_awake_hosts(
            work, env0, a.context, a.ate_token_file, "kubectl, by editing the NodePool's zone rule"
        )
        return 0
    dst = work / "manifests/ate-install/aws"
    run(["rm", "-rf", str(dst)])
    run(["cp", "-R", str(SUBSTRATE / "overlay/aws"), str(dst)])
    set_overlay_region(dst, a.region)

    # Throwaway Docker credentials for ECR. The other minimal registry modes pull the upstream public release.
    docker_config = tempfile.TemporaryDirectory(prefix="substrate-docker-")
    dcfg = Path(docker_config.name)
    if tfo.get("image_registry", "ecr") == "ecr":
        tok = sess.client("ecr").get_authorization_token()["authorizationData"][0]["authorizationToken"]
        (dcfg / "config.json").write_text(json.dumps({"auths": {tfo["ecr_registry"]: {"auth": tok}}}))
    env = {**env0, "DOCKER_CONFIG": str(dcfg)}
    postgres_args = []
    if a.minimal:
        # No explicit DSN makes ate-setup deploy its bundled certificate-authenticated database.
        for key in list(env):
            if key.startswith("ATE_API_POSTGRES_"):
                del env[key]
        postgres = work / "manifests/ate-install/postgres/postgres.yaml"
        text = postgres.read_text()
        if text.count("storage: 500Gi") != 1:
            raise SystemExit("The bundled PostgreSQL PVC size changed upstream")
        postgres.write_text(text.replace("storage: 500Gi", "storage: 20Gi"))
        postgres_args = ["--ateapi-postgres-storage-class", "minimal-postgres"]
    else:
        ca = dcfg / "rds-ca.pem"
        ca.write_bytes(urllib.request.urlopen(tfo["rds_ca_bundle_url"], timeout=30).read())
        env["ATE_API_POSTGRES_OWNER_CONNECTION_STRING"] = dsn("owner")
        env["ATE_API_POSTGRES_READ_WRITE_CONNECTION_STRING"] = dsn("readwrite")
        postgres_args = ["--ateapi-postgres-server-ca-file", str(ca)]
    # Nothing GKE-shaped may leak in from the shell.
    for k in (
        "PROJECT_ID",
        "CLUSTER_LOCATION",
        "CLUSTER_NAME",
        "SNAPSHOT_TRANSFER_GSA_NAME",
        "ATE_INSTALL_KIND",
        "KO_DOCKER_REPO",
    ):
        env.pop(k, None)
    env["ATE_PREVIEW"] = PREVIEW

    def ate_setup(*deploy: str, rollout_timeout: str = a.rollout_timeout) -> None:
        run(
            [
                "go",
                "run",
                "./cmd/ate-setup",
                "--context",
                a.context,
                "--aws",
                "--no-dev-env",
                "--image-repo",
                tfo["substrate_image_repo"],
                "--image-tag",
                tfo["substrate_image_tag"],
                "--snapshot-location",
                tfo["substrate_snapshot_location"],
                "--storage-bucket-name",
                tfo["substrate_snapshot_bucket"],
                "--ateapi-expected-jwt-issuer",
                tfo["cluster_oidc_issuer_url"],
                *postgres_args,
                *(["--ateapi-authz-bootstrap-owners", a.bootstrap_owners] if a.bootstrap_owners else []),
                "--ingress-allowed-spiffe-ids",
                ",".join(INGRESS_SPIFFE_IDS),
                "--credential-provider",
                json.dumps(
                    CREDENTIAL_PROVIDER_OFF if a.without_github else CREDENTIAL_PROVIDER,
                    separators=(",", ":"),
                ),
                "--rollout-timeout",
                rollout_timeout,
                "deploy",
                *deploy,
            ],
            cwd=work,
            env=env,
        )

    if substrate_release.upgrading(a.context, RELEASE):
        if not a.evict_worker_hosts:
            refuse_awake_hosts(work, env, a.context, a.ate_token_file, "--evict-worker-hosts")
        substrate_release.ordered_upgrade(
            a.context,
            RELEASE,
            RELEASE.image_ref("ateworker-gvisor", tfo["substrate_image_repo"]),
            lambda component: ate_setup(component, rollout_timeout="1h"),
            console.print,
        )
    ate_setup("ate-system", "--sandbox-classes=gvisor")
    docker_config.cleanup()

    # Point the gVisor SandboxConfig at our S3 mirror; digests are unchanged.
    stock = (work / "manifests/ate-install/sandboxconfig-gvisor.yaml").read_text()
    mirrored, n = re.subn(
        r"gs://gvisor/releases/release/",
        f"s3://{tfo['substrate_assets_bucket']}/gvisor/release/",
        stock,
    )
    assert n == len(RELEASE.gvisor), f"expected {len(RELEASE.gvisor)} gVisor URLs, found {n}"
    run(["kubectl", "--context", a.context, "apply", "-f", "-"], stdin=mirrored)
    if problems := substrate_release.running_image_problems(a.context, RELEASE):
        raise SystemExit("Substrate images that are not the pinned digests:\n  " + "\n  ".join(problems))
    console.print(
        f"[green]Substrate {RELEASE.version} installed with the pinned digests; "
        "SandboxConfig gvisor-default now uses the S3 mirror.[/]"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
