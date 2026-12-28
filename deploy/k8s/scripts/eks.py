#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = [
#     "boto3[crt]>=1.44.20",  # crt: needed for `aws login` (login_session) profiles
#     "awscrt>=0.38.0",
#     "pyyaml>=6.0.4",
#     "rich>=15.0.0",
# ]
# ///

"""Quark Cloud and its Quark Clusters on EKS (infra/terraform/envs/eks-quark, k8s/eks).

Every command takes --instance DIR: a deployment's own settings, kept outside this repository (a private deployment
repo, say). DIR holds:
  terraform.tfvars  the env's variables (example.tfvars); region, aws_profile, cluster_name and platform_hostname are
                    also read from it here
  backend.hcl       where Terraform keeps state (backend.hcl.example)
  telemetry.env     optional: POSTHOG_KEY=<PostHog project key> and POSTHOG_HOST=<host> (default PostHog's US
                    cloud). Without a key, Quark Cloud and its runtimes collect no telemetry and show none of it.
  agent-sidecar.env optional: a daemon of the deployment's own beside the agents in every Cluster actor
                    (docs/configuration/agent-sidecar.md). AGENT_SIDECAR_URL_ARM64 and AGENT_SIDECAR_SHA256_ARM64 (the
                    cluster's architecture; the same two with _AMD64) add it to the workspace image: images() appends
                    it as one more layer on the published image, in ECR only (images/README.md, "Agent sidecar").
                    Every other AGENT_SIDECAR_<KEY>=<value> line is one of its settings, written to
                    /tmp/quark-agent-sidecar/config.env in each actor (AGENT_SIDECAR_SETUP_COMMAND: a command line run
                    once before its first start; Quark adds AGENT_SIDECAR_USER_ID, _ORG_ID and _RUNTIME_ID, each
                    actor's own id, stable across cold boots); AGENT_ENV_<NAME>=<value> gives every agent <NAME>.
                    Secrets go in Secrets Manager instead (`agent-sidecar-secrets`). With none of it there is no
                    sidecar.

Commands, in the order `up` runs them:
  state-bucket  create the versioned, encrypted, private S3 bucket backend.hcl names (once)
  init          terraform init with backend.hcl
  plan, apply   terraform plan -out tfplan, then apply it (apply never runs without a reviewed plan)
  kubeconfig    kubectl context <cluster> through the SSM tunnel (scripts/eks_tunnel.py; the API is private)
  karpenter     the Karpenter chart, and the gVisor NodePool (k8s/eks/karpenter.yaml)
  edge          AWS Load Balancer Controller, Envoy Gateway and the edge Gateway (k8s/eks/edge.yaml). Then run
                plan/apply again: the CloudFront origin record needs the NLB.
  substrate     mirror the pinned Substrate images and gVisor assets, bootstrap its database, install it
  cloud-db      Quark Cloud's database and login on the shared RDS
  github-app    store Quark Cloud's GitHub App (sign-in and cores' repo tokens) in Secrets Manager, from files
  push-key      store Apple's push key for the iPhone and iPad app's notifications, from its .p8 file (optional)
  agent-sidecar-secrets
                store the agent sidecar's secrets (agent-sidecar.env's keys, from a file) in Secrets Manager
  images        check and mirror into ECR the images CI published and signed for HEAD (workspace-gateway,
                github-credential-provider, quark-control and the workspace image the Cluster templates run); see
                "Images" below. Waits while CI is still building them.
  image-policy  sigstore policy-controller and the policies that make the cluster refuse unsigned Quark pods
  deploy        images and image-policy, then workspace-gateway, github-credential-provider, worker-autoscaler, the
                WorkerPool and Cluster templates (k8s/eks/platform),
                then Quark Cloud (k8s/eks/cloud), as a Quark Cloud release (below). Only from a clean checkout of a
                commit on origin/main; --hotfix allows a commit that isn't on main (marked hotfix), never uncommitted
                changes.
  up            all of the above after `apply`, in order; safe to re-run

Releases: each deploy that changes what runs (another commit or other images) is a Quark Cloud release with a dated
id, 2026.12.17.1 (UTC date, then a counter), its build (crates/quark-build), commit, images and the pull requests
merged since the release before. It is kept in the ConfigMap quark-cloud/quark-cloud-release and handed to
quark-control (QUARK_CONTROL_RELEASE), which records every release and serves them at /v1/releases.

Images: built only by CI (.github/workflows/images.yml) in the public repo, never here, and the same for every
deployment: a deployment's own settings reach Quark at run time. Main is built once a night (plus v* releases,
hotfix/* branches and hand-started runs), not on every push. For a built commit CI publishes
ghcr.io/<QUARK_IMAGE_REPO>/<name>:sha-<commit> (multi-arch), scans it with Trivy, signs it with cosign (keyless,
GitHub OIDC) and attests its build provenance and SBOM. Deploys pull those digests, check the signature, and mirror
them into ECR. QUARK_IMAGE_REPO (default quark-systems/quark) names another repo's images, for a fork. A --hotfix
deploy also takes images built on a hotfix/* branch. See docs/images-supply-chain.md.

Needs terraform, kubectl, helm, docker, go, jq, yq, crane, cosign (3.x), just, aws and the session-manager-plugin.
"""

import argparse
import base64
import contextlib
import hashlib
import hmac
import importlib.util
import io
import json
import os
import re
import secrets
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
import zlib
from pathlib import Path

import boto3
import substrate_release
import yaml
from rich.console import Console

console = Console()

ROOT = Path(__file__).resolve().parent.parent
TF_DIR = ROOT / "infra/terraform/envs/eks-quark"
MANIFESTS = ROOT / "k8s/eks"

_spec = importlib.util.spec_from_file_location("kind", ROOT / "scripts/kind.py")
kind = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(kind)  # shared helpers: source hashes, Quark source staging, templates

KARPENTER_VERSION = "1.15.3"  # supports Kubernetes 1.37 (karpenter.sh compatibility matrix)
LBC_VERSION = "3.6.3"  # = edge.just
ENVOY_GATEWAY_VERSION = "v1.10.0"  # = edge.just
KPS_CHART_VERSION = "93.6.0"  # kube-prometheus-stack, = monitoring.just
MONITORING = ROOT / "k8s/platform/monitoring"
POLICY_CONTROLLER_CHART = "0.10.8"  # sigstore/helm-charts policy-controller (app 0.13.1)
ACTORS_PER_WORKER = 4  # 112 GiB over 24 GiB cores and 24 GiB worker hosts (workerpool.yaml)
CLUSTER_TEMPLATES = (
    "base",
    *kind.CLUSTER_TEMPLATES,
)  # base: the gateway won't start without its default persona
ARCH = "arm64"  # Graviton system and worker nodes (main.tf, karpenter.yaml)


class Instance:
    def __init__(self, path: str):
        self.dir = Path(path).expanduser().resolve()
        self.tfvars = self.dir / "terraform.tfvars"
        self.backend = self.dir / "backend.hcl"
        for f in (self.tfvars, self.backend):
            if not f.is_file():
                raise SystemExit(f"{f} is missing (see {TF_DIR}/example.tfvars and backend.hcl.example)")
        v = hcl_strings(self.tfvars.read_text())
        self.region = v.get("region") or sys.exit(f"{self.tfvars}: region is required")
        self.profile = v.get("aws_profile", "default")
        self.cluster = v.get("cluster_name", "eks-quark")
        # Agents' default AWS region in other orgs' accounts (this one's is the cluster's own region).
        self.agents_region = v.get("agents_default_aws_region") or self.region
        # Who may sign in to Quark Cloud: open (any GitHub account) or allowlist (admins + their list).
        self.sign_in = v.get("quark_cloud_sign_in", "open")
        self.admins = v.get("quark_cloud_admins", "")
        if self.sign_in not in ("open", "allowlist"):
            sys.exit(f"{self.tfvars}: quark_cloud_sign_in is open or allowlist")
        if self.sign_in == "allowlist" and not self.admins.strip():
            sys.exit(f"{self.tfvars}: quark_cloud_sign_in = allowlist needs quark_cloud_admins")
        self.hostname = v.get("platform_hostname") or sys.exit(
            f"{self.tfvars}: platform_hostname is required"
        )
        self.url = f"https://{self.hostname}"
        self._out: dict | None = None
        self.session = boto3.Session(profile_name=self.profile, region_name=self.region)
        os.environ |= {
            "AWS_PROFILE": self.profile,
            "AWS_REGION": self.region,
            "AWS_DEFAULT_REGION": self.region,
        }

    def out(self) -> dict:
        if self._out is None:
            raw = run(["terraform", f"-chdir={TF_DIR}", "output", "-json"], capture=True)
            self._out = {k: v["value"] for k, v in json.loads(raw).items()}
        return self._out

    def kc(self, *args: str) -> list[str]:
        return ["kubectl", "--context", self.cluster, *args]

    def common(self) -> list[str]:
        return ["--profile", self.profile, "--region", self.region]


def tfvars_tags(text: str, cluster: str) -> dict[str, str]:
    """The tags Terraform puts on everything (versions.tf locals.tags), from the tfvars, for what eks.py makes before
    `terraform output tags` exists: Project, Owner, ManagedBy, Stack and the extra_tags block."""
    tags = {"Project": "quark", "Owner": hcl_strings(text).get("owner", "quark"), "ManagedBy": "terraform",
            "Stack": cluster}  # fmt: skip
    if m := re.search(r"^\s*extra_tags\s*=\s*\{(.*?)\}", text, re.MULTILINE | re.DOTALL):
        tags |= dict(re.findall(r'^\s*"?([\w.:/+=@-]+)"?\s*=\s*"([^"]*)"', m[1], re.MULTILINE))
    return tags


def hcl_strings(text: str) -> dict[str, str]:
    """Top-level `key = "value"` lines of a tfvars file (enough for the few this script reads)."""
    return dict(re.findall(r'^\s*([a-z_]+)\s*=\s*"([^"]*)"', text, re.MULTILINE))


def run(cmd: list[str], *, capture: bool = False, stdin: str | None = None, cwd: Path | None = None) -> str:
    console.print(f"[dim]$ {' '.join(cmd)}[/]")
    r = subprocess.run(cmd, input=stdin, text=True, capture_output=capture, cwd=cwd, check=False)
    if r.returncode:
        if capture:
            sys.stderr.write(r.stderr)
        raise SystemExit(f"failed ({r.returncode}): {' '.join(cmd[:3])}")
    return r.stdout if capture else ""


def string_env(docs: list[dict]) -> None:
    """Env values must be strings; a filled-in placeholder like WORKSPACE_CAP can come back from YAML as a number."""
    for d in docs:
        spec = d.get("spec", {}).get("template", {}).get("spec", {})
        for c in spec.get("containers", []) if isinstance(spec, dict) else []:
            for e in c.get("env", []):
                if "value" in e and not isinstance(e["value"], str):
                    e["value"] = str(e["value"])


def apply_docs(inst: Instance, docs: list[dict]) -> None:
    string_env(docs)
    run(inst.kc("apply", "-f", "-"), stdin=json.dumps({"apiVersion": "v1", "kind": "List", "items": docs}))


def tags_csv(tags: dict[str, str]) -> str:
    """k=v,k=v, as the AWS LB controller's additional-resource-tags annotation takes them."""
    return ",".join(f"{k}={v}" for k, v in tags.items())


def fill(text: str, values: dict[str, str]) -> str:
    """Replaces the EKS_* placeholders, longest first; refuses to leave any."""
    for k in sorted(values, key=len, reverse=True):
        text = text.replace(k, values[k])
    if left := sorted(set(re.findall(r"\bEKS_[A-Z_]+\b", text))):
        raise SystemExit(f"placeholders left: {left}")
    return text


# ---- Terraform


def state_bucket(inst: Instance) -> None:
    b = hcl_strings(inst.backend.read_text())
    bucket = b.get("bucket") or sys.exit(f"{inst.backend}: bucket is required")
    s3 = inst.session.client("s3", region_name=b.get("region", inst.region))
    try:
        s3.head_bucket(Bucket=bucket)
        console.print(f"{bucket} exists")
    except s3.exceptions.ClientError:
        region = b.get("region", inst.region)
        kw = {} if region == "us-east-1" else {"CreateBucketConfiguration": {"LocationConstraint": region}}
        s3.create_bucket(Bucket=bucket, **kw)
        console.print(f"created {bucket}")
    s3.put_bucket_versioning(Bucket=bucket, VersioningConfiguration={"Status": "Enabled"})
    s3.put_bucket_encryption(
        Bucket=bucket,
        ServerSideEncryptionConfiguration={
            "Rules": [{"ApplyServerSideEncryptionByDefault": {"SSEAlgorithm": "AES256"}}]
        },
    )
    s3.put_public_access_block(
        Bucket=bucket,
        PublicAccessBlockConfiguration={k: True for k in (
            "BlockPublicAcls", "IgnorePublicAcls", "BlockPublicPolicy", "RestrictPublicBuckets")},
    )  # fmt: skip
    tags = tfvars_tags(inst.tfvars.read_text(), inst.cluster) | {"ManagedBy": "eks.py"}
    s3.put_bucket_tagging(
        Bucket=bucket, Tagging={"TagSet": [{"Key": k, "Value": v} for k, v in tags.items()]}
    )


def tf_init(inst: Instance) -> None:
    run(["terraform", f"-chdir={TF_DIR}", "init", "-reconfigure", f"-backend-config={inst.backend}"])


def tf_plan(inst: Instance, hibernate: bool = False) -> None:
    run(["terraform", f"-chdir={TF_DIR}", "plan", f"-var-file={inst.tfvars}", f"-var=hibernate={str(hibernate).lower()}",
         "-out=tfplan"])  # fmt: skip


def tf_apply(inst: Instance) -> None:
    if not (TF_DIR / "tfplan").exists():
        raise SystemExit("no tfplan: run `plan` first and review it")
    run(["terraform", f"-chdir={TF_DIR}", "apply", "tfplan"])
    (TF_DIR / "tfplan").unlink()


# ---- Cluster add-ons


def kubeconfig(inst: Instance) -> None:
    run([str(ROOT / "scripts/eks_tunnel.py"), "kubeconfig", "--cluster", inst.cluster, *inst.common()])


def leaves_zones(nodes: list[dict], zone: str) -> list[str]:
    """The gVisor nodes that a rule for that one zone replaces (Karpenter drift)."""
    return sorted(
        n["metadata"]["name"]
        for n in nodes
        if zone and n["metadata"].get("labels", {}).get("topology.kubernetes.io/zone") != zone
    )


def keep_worker_hosts(inst: Instance, zone: str) -> None:
    """Stops before a new zone rule replaces a node, and with it a worker host that is awake or not saved yet."""
    nodes = json.loads(
        run(inst.kc("get", "nodes", "-l", "ate.dev/sandboxClass=gvisor", "-o", "json"), capture=True)
    )
    if going := leaves_zones(nodes["items"], zone):
        console.print(f"gVisor nodes outside {zone} are replaced: {', '.join(going)}")
        with operator_token(inst) as tok:
            run([str(ROOT / "scripts/install_substrate.py"), "--context", inst.cluster, *inst.common(),
                 "--tf-dir", str(TF_DIR), "--ate-token-file", str(tok), "--check-worker-hosts"])  # fmt: skip


def karpenter(inst: Instance) -> None:
    o = inst.out()
    run(["helm", "--kube-context", inst.cluster, "upgrade", "--install", "karpenter",
         "oci://public.ecr.aws/karpenter/karpenter", "--version", KARPENTER_VERSION, "-n", "kube-system",
         "--set", f"settings.clusterName={inst.cluster}",
         "--set", f"settings.interruptionQueue={o['karpenter_queue_name']}",
         "--set", "serviceAccount.name=karpenter",
         "--set", "controller.resources.requests.cpu=500m", "--set", "controller.resources.requests.memory=512Mi",
         "--wait"])  # fmt: skip
    keep_worker_hosts(inst, o.get("worker_zone") or "")
    types = o["worker_instance_types"]
    # One worker pod per node, so the limit is nodes x the largest type's vCPUs (r8g.4xlarge: 16).
    text = fill(
        (MANIFESTS / "karpenter.yaml").read_text(),
        {
            "EKS_KARPENTER_NODE_ROLE": o["karpenter_node_role_name"],
            "EKS_CLUSTER": inst.cluster,
            "EKS_WORKER_DISK_GIB": str(o["worker_disk_gib"]),
            "EKS_WORKER_DIRTY_BYTES": str(o["worker_dirty_bytes"]),
            "EKS_WORKER_INSTANCE_TYPES": json.dumps(types),
            "EKS_WORKER_CPU_LIMIT": str(int(o["worker_max_nodes"]) * 16),
            "EKS_WORKER_ZONE_RULE": "In" if o.get("worker_zone") else "Exists",
            "EKS_WORKER_ZONES": json.dumps([o["worker_zone"]] if o.get("worker_zone") else []),
            "EKS_TAGS_JSON": json.dumps(o["tags"] | {"Name": f"{inst.cluster}-gvisor"}),
        },
    )
    apply_docs(inst, [d for d in yaml.safe_load_all(text) if d])


def monitoring(inst: Instance) -> None:
    """Prometheus, kube-state-metrics and node-exporter (kube-prometheus-stack, k8s/platform/monitoring), as
    `just monitoring` installs them: the numbers behind Quark Cloud's fleet view (nodes' CPU, memory and disk) and
    the gateway's resources page. In-cluster only; its NetworkPolicy lets only Grafana and the gateway query it."""
    kc = inst.kc
    run(kc("apply", "-f", str(MONITORING / "storageclass.yaml")))
    run(["helm", "--kube-context", inst.cluster, "upgrade", "--install", "kube-prometheus-stack",
         "kube-prometheus-stack", "--repo", "https://prometheus-community.github.io/helm-charts",
         "--version", KPS_CHART_VERSION, "-n", "monitoring", "--create-namespace",
         "-f", str(MONITORING / "values.yaml"), "--wait", "--timeout", "10m"])  # fmt: skip
    run(kc("apply", "-f", str(MONITORING / "podmonitors.yaml")))
    # Scrape targets are anywhere in this deployment's VPC, not quark8s's.
    policy = (ROOT / "k8s/platform/network-policy/monitoring.yaml").read_text()
    policy = policy.replace("cidr: 10.42.0.0/16", f"cidr: {inst.out()['vpc_cidr']}")
    apply_docs(inst, [d for d in yaml.safe_load_all(policy) if d])


def edge(inst: Instance) -> None:
    o = inst.out()
    run(["helm", "repo", "add", "eks", "https://aws.github.io/eks-charts", "--force-update"], capture=True)
    run(["helm", "--kube-context", inst.cluster, "upgrade", "--install", "aws-load-balancer-controller",
         "eks/aws-load-balancer-controller", "--version", LBC_VERSION, "-n", "kube-system",
         "-f", str(ROOT / "k8s/platform/edge/aws-load-balancer-controller.values.yaml"),
         "--set", f"clusterName={inst.cluster}", "--set", f"region={inst.region}", "--set", f"vpcId={o['vpc_id']}",
         "--set-json", f"defaultTags={json.dumps(o['tags'])}",  # on every load balancer and group it makes
         "--wait"])  # fmt: skip
    run(["helm", "--kube-context", inst.cluster, "upgrade", "--install", "eg", "oci://docker.io/envoyproxy/gateway-helm",
         "--version", ENVOY_GATEWAY_VERSION, "-n", "envoy-gateway-system", "--create-namespace", "--wait"])  # fmt: skip
    if subprocess.run(inst.kc("-n", "envoy-gateway-system", "get", "secret", "edge-backend-tls"),
                      capture_output=True, check=False).returncode:  # fmt: skip
        with tempfile.TemporaryDirectory() as d:
            run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "3650",
                 "-subj", "/CN=edge.envoy-gateway-system", "-keyout", f"{d}/key", "-out", f"{d}/crt"], capture=True)  # fmt: skip
            run(inst.kc("-n", "envoy-gateway-system", "create", "secret", "tls", "edge-backend-tls",
                        f"--cert={d}/crt", f"--key={d}/key"))  # fmt: skip
    text = fill(
        (MANIFESTS / "edge.yaml").read_text(),
        {
            "EKS_EDGE_CERT_ARN": o["edge_acm_certificate_arn"],
            "EKS_EDGE_SG": o["edge_nlb_security_group_id"],
            "EKS_CLUSTER": inst.cluster,
            "EKS_HOSTNAME": inst.hostname,
            "EKS_TAGS_CSV": tags_csv(o["tags"]),
        },
    )
    docs = [d for d in yaml.safe_load_all(text) if d]
    # The route needs agent-system (deploy makes it); the Gateway and NLB come first.
    apply_docs(inst, [d for d in docs if d["kind"] != "HTTPRoute"])
    run(
        inst.kc(
            "-n", "envoy-gateway-system", "wait", "gateway/edge", "--for=condition=Programmed", "--timeout=5m"
        )
    )
    console.print("[green]edge is up[/]: run `plan` and `apply` again for the CloudFront origin record")


# ---- Substrate and databases


OPERATOR_PRINCIPAL = "system:serviceaccount:ate-operators:quark-operator"  # k8s/eks/operator.yaml


@contextlib.contextmanager
def operator_token(inst: Instance):
    """A 10-minute ate-api token for Substrate's operator (the only bootstrap owner), in a 0600 file removed after."""
    tok = run(["kubectl", "--context", inst.cluster, "-n", "ate-operators", "create", "token", "quark-operator",
               "--audience", "api.ate-system.svc", "--duration", "10m"], capture=True).strip()  # fmt: skip
    with tempfile.TemporaryDirectory(prefix="ate-operator-") as d:
        f = Path(d) / "token"
        f.touch(mode=0o600)
        f.write_text(tok)
        yield f


def substrate(inst: Instance) -> None:
    o = inst.out()
    s = str(ROOT / "scripts")
    tf = ["--tf-dir", str(TF_DIR)]
    run([f"{s}/mirror_substrate.py", "images", "--apply", *inst.common()])
    run(
        [
            f"{s}/mirror_substrate.py",
            "gvisor",
            "--apply",
            *inst.common(),
            "--assets-bucket",
            o["substrate_assets_bucket"],
        ]
    )
    run([f"{s}/bootstrap_substrate_db.py", "--context", inst.cluster, *inst.common(), *tf])
    run([f"{s}/egress_ca.py", "restore", "--context", inst.cluster, *inst.common()])
    apply_docs(inst, [d for d in yaml.safe_load_all((MANIFESTS / "operator.yaml").read_text()) if d])
    with operator_token(inst) as tok:
        run([f"{s}/install_substrate.py", "--context", inst.cluster, *inst.common(), *tf,
             "--bootstrap-owners", OPERATOR_PRINCIPAL, "--ate-token-file", str(tok)])  # fmt: skip
    run([f"{s}/egress_ca.py", "backup", "--context", inst.cluster, *inst.common()])


def cloud_db(inst: Instance) -> None:
    run([str(ROOT / "scripts/bootstrap_substrate_db.py"), "--context", inst.cluster, *inst.common(),
         "--tf-dir", str(TF_DIR), "--quark-cloud"])  # fmt: skip


def sm_get(inst: Instance, name: str) -> str | None:
    sm = inst.session.client("secretsmanager")
    try:
        return sm.get_secret_value(SecretId=name)["SecretString"]
    except sm.exceptions.ResourceNotFoundException:
        return None


def sm_put(inst: Instance, name: str, value: str, description: str) -> None:
    sm = inst.session.client("secretsmanager")
    try:
        sm.put_secret_value(SecretId=name, SecretString=value)
    except sm.exceptions.ResourceNotFoundException:
        sm.create_secret(Name=name, Description=description, SecretString=value,
                         KmsKeyId=inst.out()["sealed_kms_key_arn"],
                         Tags=[{"Key": k, "Value": v} for k, v in (inst.out()["tags"] | {"ManagedBy": "eks.py"}).items()])  # fmt: skip
    console.print(f"stored {name}")


def github_app(inst: Instance, a: argparse.Namespace) -> None:
    """Quark Cloud's GitHub App for this deployment: sign-in (OAuth client) and cores' installation tokens (App id and
    private key). Values only travel through files: the JSON `github_app_setup.py create --secret-file F --keep-key`
    writes (--app-file), or one file per value."""
    if a.app_file:
        f = json.loads(Path(a.app_file).expanduser().read_text())
        value = {
            "client-id": f.get("client_id", ""),
            "client-secret": f.get("client_secret", ""),
            "app-id": str(f.get("app_id", "")),
            "app-key": f.get("private_key_pem", ""),
        }
    else:
        files = (a.client_id_file, a.client_secret_file, a.app_id_file, a.app_key_file)
        if not all(files):
            raise SystemExit("give --app-file, or all four of --client-id-file ... --app-key-file")
        value = {
            k: Path(p).expanduser().read_text().strip()
            for k, p in zip(("client-id", "client-secret", "app-id", "app-key"), files, strict=True)
        }
    if not all(value.values()):
        raise SystemExit("one of the GitHub App files is empty; nothing stored")
    sm_put(inst, f"{inst.cluster}/quark-cloud/github-app", json.dumps(value), "Quark Cloud's GitHub App")


def push_key(inst: Instance, a: argparse.Namespace) -> None:
    """Apple's push key, limited to the Quark app, with its id and team: `deploy` then has Quark Cloud send
    notifications. The key itself is only read from its .p8 file."""
    key = Path(a.key_file).expanduser().read_text().strip()
    if "BEGIN PRIVATE KEY" not in key:
        raise SystemExit(f"{a.key_file} is not a .p8 file; nothing stored")
    value = {"key": key, "key-id": a.key_id, "team": a.team, "app": a.app}
    sm_put(inst, f"{inst.cluster}/quark-cloud/apns", json.dumps(value), "Apple's push key for the Quark app")


# ---- Images: published by CI (.github/workflows/images.yml), verified here, mirrored into ECR (linux/arm64 nodes)
#
# Nothing is built on the operator's machine. For the commit being deployed, CI publishes each image as
# ghcr.io/<IMAGE_REPO>/<name>:sha-<commit>, a multi-arch index, signed keylessly by that workflow on main, a v* tag or
# a hotfix/* branch (main once a night, plus hand-started runs, not on every push). This checks the signature, then
# copies the index by digest into the cluster's ECR (atelet pulls
# actor images from ECR, and ECR keeps a deployment independent of GHCR). The cluster checks the same signature again
# when it starts a pod (image_policy).

# The GitHub repo whose CI publishes the images.
IMAGE_REPO = os.environ.get("QUARK_IMAGE_REPO", "quark-systems/quark")
GHCR = f"ghcr.io/{IMAGE_REPO}"
PUBLISHED = {  # ECR repo -> image CI publishes
    "platform/workspace-gateway": "workspace-gateway",
    "platform/github-credential-provider": "github-credential-provider",
    "quark-cloud/quark-control": "quark-control",
    "workspace/base": "workspace",
}
OIDC_ISSUER = "https://token.actions.githubusercontent.com"
IMAGES_WAIT = 3 * 3600  # seconds to wait for CI to publish a commit's images


def signer(hotfix: bool = True) -> str:
    """The signing identity a deployable image carries (a regexp over the Fulcio certificate's subject): the images
    workflow of IMAGE_REPO, run on main or a v* tag, and for a hotfix on a hotfix/* branch too."""
    refs = "heads/main|heads/hotfix/.+|tags/v.+" if hotfix else "heads/main|tags/v.+"
    repo = re.escape(IMAGE_REPO)
    return rf"^https://github\.com/{repo}/\.github/workflows/images\.yml@refs/({refs})$"


def ecr_login(inst: Instance) -> str:
    """docker (and crane, which reads docker's credentials) signed in to the cluster's ECR."""
    registry = inst.out()["ecr_registry"]
    pw = inst.session.client("ecr").get_authorization_token()["authorizationData"][0]["authorizationToken"]
    run(["docker", "login", "--username", "AWS", "--password-stdin", registry],
        stdin=base64.b64decode(pw).decode().split(":", 1)[1], capture=True)  # fmt: skip
    return registry


def ecr_digest(inst: Instance, repo: str, tag: str) -> str | None:
    ecr = inst.session.client("ecr")
    try:
        return ecr.describe_images(repositoryName=repo, imageIds=[{"imageTag": tag}])["imageDetails"][0][
            "imageDigest"
        ]
    except ecr.exceptions.ImageNotFoundException:
        return None


def published_digest(name: str, commit: str) -> str | None:
    code, text = kind.out(["crane", "digest", f"{GHCR}/{name}:sha-{commit}"])
    return text.strip() if code == 0 else None


def image_runs(commit: str) -> list[dict]:
    """The images workflow's runs for commit (GitHub's public API; no token needed for a public repo)."""
    url = f"https://api.github.com/repos/{IMAGE_REPO}/actions/workflows/images.yml/runs?head_sha={commit}&per_page=20"
    req = urllib.request.Request(
        url, headers={"Accept": "application/vnd.github+json", "User-Agent": "quark-eks"}
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.load(r).get("workflow_runs", [])
    except OSError as e:
        console.print(f"[yellow]couldn't read the images workflow's runs ({e}); waiting anyway[/]")
        return [{"status": "unknown"}]


def wait_for_published(commit: str) -> dict[str, str]:
    """name -> ghcr.io digest ref of every image CI published for commit, waiting while its run is still going: an
    image is pushed before it is scanned and signed, so a published image is ready only once its run is over."""
    deadline = time.monotonic() + IMAGES_WAIT
    told = False
    while True:
        found = {n: published_digest(n, commit) for n in PUBLISHED.values()}
        runs = image_runs(commit)
        # A run whose state GitHub didn't say (its API unreachable) holds nothing up: the signature check decides.
        running = [r for r in runs if r.get("status") not in ("completed", "unknown")]
        if all(found.values()) and not running:
            return {n: f"{GHCR}/{n}@{d}" for n, d in found.items()}
        missing = ", ".join(n for n, d in found.items() if not d) or "signatures"
        page = f"https://github.com/{IMAGE_REPO}/actions/workflows/images.yml"
        if not runs:
            # No run means nothing is coming: main is only built once a night.
            # Stop at once instead of waiting out IMAGES_WAIT for a run that
            # was never started. A hand run builds main's newest commit, so it
            # only helps when this commit is still that tip.
            sys.exit(f"no published images for {commit[:12]} ({missing}) and no Images run for it. "
                     f"Start the Images workflow by hand on main ({page}: Actions -> Images -> Run workflow, "
                     f"or `gh workflow run images.yml --ref main`) and wait about 20 minutes for it to publish, "
                     f"or deploy the newest commit that already has images (an earlier commit on origin/main "
                     f"with sha-<commit> images for all four)")  # fmt: skip
        if all(r.get("status") == "completed" for r in runs):
            sys.exit(
                f"the images run for {commit[:12]} finished without publishing {missing}: {runs[0].get('html_url', page)}. "
                f"Open that run first and see why it stopped (a Trivy scan can stop an image unsigned, before it "
                f"is published) before starting another. If it was a transient failure, start the Images workflow "
                f"by hand on main and wait about 20 minutes, or deploy the newest commit that already has images"
            )
        if time.monotonic() > deadline:
            sys.exit(f"gave up waiting for CI to publish {missing} for {commit[:12]}: {page}")
        if not told:
            console.print(
                f"waiting for CI to publish {missing} for {commit[:12]} ({runs[0].get('html_url', page)})"
            )
            told = True
        time.sleep(60)


def verify_signature(ref: str, hotfix: bool) -> None:
    """Refuses an image the images workflow didn't sign (cosign, keyless; checked against Sigstore's public log)."""
    r = subprocess.run(["cosign", "verify", "--new-bundle-format=false", "--certificate-oidc-issuer", OIDC_ISSUER,
                        "--certificate-identity-regexp", signer(hotfix), ref],
                       text=True, capture_output=True, check=False)  # fmt: skip
    if r.returncode != 0:
        sys.exit(
            f"{ref} isn't signed by {IMAGE_REPO}'s images workflow: not deploying it\n{r.stderr.strip()}"
        )
    console.print(f"[green]signed[/] by {IMAGE_REPO}'s images workflow: {ref}")


def sidecar_layer(url: str, sha256: str, dest: Path) -> Path:
    """A one-file image layer holding the agent sidecar at /usr/local/bin/agent-sidecar (what the Containerfile's
    build args install), downloaded from url and checked against sha256."""
    with urllib.request.urlopen(url, timeout=300) as r:
        data = r.read()
    if hashlib.sha256(data).hexdigest() != sha256.lower():
        sys.exit(f"agent sidecar {url}: sha256 is {hashlib.sha256(data).hexdigest()}, not {sha256}")
    layer = dest / "agent-sidecar.tar"
    with tarfile.open(layer, "w") as tar:
        for d in ("usr", "usr/local", "usr/local/bin"):
            info = tarfile.TarInfo(d)
            info.type, info.mode = tarfile.DIRTYPE, 0o755
            tar.addfile(info)
        info = tarfile.TarInfo("usr/local/bin/agent-sidecar")
        info.size, info.mode = len(data), 0o755
        tar.addfile(info, io.BytesIO(data))
    return layer


def images(inst: Instance, hotfix: bool = False) -> dict[str, str]:
    """ECR repo -> digest-pinned image: CI's signed images for HEAD, mirrored into ECR once each (ECR tags are
    immutable). With an agent sidecar, the workspace image gets one more layer holding it."""
    commit = git("rev-parse", "HEAD")
    published = wait_for_published(commit)
    for ref in published.values():
        verify_signature(ref, hotfix)
    registry = ecr_login(inst)
    pinned: dict[str, str] = {}

    def ensure(repo: str, tag: str, push) -> None:
        if not (digest := ecr_digest(inst, repo, tag)):
            push(f"{registry}/{repo}:{tag}")
            digest = ecr_digest(inst, repo, tag) or sys.exit(f"{repo}:{tag} missing from ECR after the push")
        pinned[repo] = f"{registry}/{repo}@{digest}"

    sidecar = agent_sidecar(inst)
    for repo, name in PUBLISHED.items():
        src = published[name]
        tag = f"sha-{commit}-{src.rsplit(':', 1)[1][:12]}"  # a rebuild of the same commit is another digest
        if repo == "workspace/base" and sidecar:
            url, sha = (
                sidecar[f"AGENT_SIDECAR_URL_{ARCH.upper()}"],
                sidecar[f"AGENT_SIDECAR_SHA256_{ARCH.upper()}"],
            )

            def overlay(ref: str, src=src, url=url, sha=sha) -> None:
                with tempfile.TemporaryDirectory(prefix="quark-sidecar-") as d:
                    run(["crane", "append", "--platform", f"linux/{ARCH}", "-b", src,
                         "-f", str(sidecar_layer(url, sha, Path(d))), "-t", ref])  # fmt: skip

            ensure(repo, f"{tag}-sc{zlib.crc32(f'{url} {sha}'.encode()):08x}-{ARCH}", overlay)
        else:
            ensure(repo, tag, lambda ref, src=src: run(["crane", "copy", src, ref]))
    return pinned


def image_policy(inst: Instance) -> None:
    """The cluster checks every quark-control, workspace-gateway and github-credential-provider pod's image for the
    images workflow's signature (sigstore policy-controller, k8s/eks/image-policy.yaml), in the namespaces labelled
    policy.sigstore.dev/include. Actor images (the workspace) aren't pods: images() checks them before they are
    mirrored, and only eks.py hands them to the gateway."""
    run(["helm", "--kube-context", inst.cluster, "upgrade", "--install", "policy-controller", "policy-controller",
         "--repo", "https://sigstore.github.io/helm-charts", "--version", POLICY_CONTROLLER_CHART,
         "-n", "cosign-system", "--create-namespace", "--wait",
         # The controller adds its own term to its webhooks' namespaceSelector, which then belongs to it: without this
         # every upgrade after the first install stops on that conflict. It puts the term back by itself.
         "--force-conflicts",
         # Two webhooks, spread across nodes: with one, its PodDisruptionBudget (minAvailable 1) stops every node
         # drain, such as a node group update, and a refused pod while it restarts (failurePolicy Fail).
         "--set", "webhook.replicaCount=2",
         # Pods whose images no policy names (other platform pods in the labelled namespaces) are only warned about.
         "--set-string", "webhook.configData.no-match-policy=warn"])  # fmt: skip
    registry = inst.out()["ecr_registry"]
    docs = []
    for repo, name in PUBLISHED.items():
        if repo == "workspace/base":
            continue
        docs.append({
            "apiVersion": "policy.sigstore.dev/v1beta1", "kind": "ClusterImagePolicy",
            "metadata": {"name": f"quark-{name}"},
            "spec": {
                "images": [{"glob": f"{registry}/{repo}**"}],
                "authorities": [{
                    "keyless": {"url": "https://fulcio.sigstore.dev",
                                "identities": [{"issuer": OIDC_ISSUER, "subjectRegExp": signer(True)}]},
                    "ctlog": {"url": "https://rekor.sigstore.dev"},
                    # The mirror in ECR has the same digest; its signature stays beside the original on GHCR.
                    "source": [{"oci": f"{GHCR}/{name}"}],
                }],
            },
        })  # fmt: skip
    apply_docs(inst, docs)


def templates(image: str) -> dict[str, dict]:
    """The Cluster templates (and the default persona) on this build's workspace image. Templates are immutable, so
    the name carries the image version and a checksum of the template, as on kind."""
    version = kind.image_version(kind.CONTAINERFILE.read_text())
    found = {}
    for persona in CLUSTER_TEMPLATES:
        t = yaml.safe_load((kind.TEMPLATES / f"template-{persona}.yaml").read_text())
        t["containers"][0]["image"] = image
        body = json.dumps({k: v for k, v in t.items() if k != "metadata"}, sort_keys=True)
        number = f"{kind.template_version(version)}{zlib.crc32(body.encode()) % 100_000:05d}"
        t["metadata"]["name"] = f"workspace-{persona}-v{number}"
        found[persona] = t
    return found


# ---- Deploy


def cluster_api_token(inst: Instance) -> str:
    """The token Quark Cloud calls the gateway's cluster API with: kept in Secrets Manager so a rebuilt cluster keeps it."""
    name = f"{inst.cluster}/quark-cloud/cluster-api-token"
    if not (token := sm_get(inst, name)):
        token = secrets.token_urlsafe(32)
        sm_put(inst, name, token, "Token Quark Cloud and workspace-gateway share (cluster API)")
    return token


def capacity_api_token(cluster_token: str) -> str:
    """worker-autoscaler's token for the gateway's /_capacity: made from the cluster API token, which it can't be
    turned back into, so there is nothing more to keep."""
    return hmac.new(cluster_token.encode(), b"worker-autoscaler", hashlib.sha256).hexdigest()


def pool_replicas(live: str, warm: int) -> int:
    """The worker pool's size for a deploy: worker-autoscaler's live one (empty: no pool yet), or the warm workers if
    that is more. Setting fewer than are live would take workers with sandboxes running on them."""
    return max(int(live or 0), warm)


def signing_key(inst: Instance, image: str) -> str:
    name = f"{inst.cluster}/quark-cloud/signing-key"
    if not (key := sm_get(inst, name)):
        key = run(
            ["docker", "run", "--rm", "--platform", f"linux/{ARCH}", image, "keygen"], capture=True
        ).strip()
        sm_put(inst, name, key, "Quark Cloud's token signing key")
    return key


def env_file(f: Path) -> dict[str, str]:
    """KEY=VALUE lines (# comments, blank lines); an absent file is empty. One pair of matching quotes around a value
    is removed, and nothing else: `CMD=run --id "$ID"` keeps its closing quote."""
    if not f.is_file():
        return {}
    out = {}
    for line in f.read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            k, v = line.split("=", 1)
            v = v.strip()
            if len(v) >= 2 and v[0] == v[-1] and v[0] in "'\"":
                v = v[1:-1]
            out[k.strip()] = v
    return out


def instance_env(inst: Instance, name: str) -> dict[str, str]:
    """The instance's <name> file (KEY=VALUE lines, # comments), or {} when it is absent."""
    return env_file(inst.dir / name)


def telemetry_env(inst: Instance) -> dict[str, str]:
    """The instance's telemetry.env: Quark Cloud's PostHog key and host. Absent or without POSTHOG_KEY: telemetry is
    off."""
    return instance_env(inst, "telemetry.env")


# The install keys: the binary images() adds to the workspace image (images/README.md, "Agent sidecar").
SIDECAR_KEYS = tuple(f"AGENT_SIDECAR_{k}_{a}" for a in ("ARM64", "AMD64") for k in ("URL", "SHA256"))
# The rest of agent-sidecar.env: the sidecar's settings, and the variables every agent gets (the prefix taken off).
SIDECAR_SETTING, SIDECAR_AGENT_ENV = "AGENT_SIDECAR_", "AGENT_ENV_"
# Settings Quark writes itself: the runtime owner's ids and each actor's own id.
SIDECAR_QUARK_KEYS = ("AGENT_SIDECAR_USER_ID", "AGENT_SIDECAR_ORG_ID", "AGENT_SIDECAR_RUNTIME_ID")


def agent_sidecar_split(values: dict[str, str], where: str) -> tuple[dict[str, str], dict[str, str]]:
    """values' sidecar settings and agent variables, without the install keys. Any other key is a mistake;
    quark-control checks the rest when it starts (docs/configuration/agent-sidecar.md)."""
    settings, agent_env = {}, {}
    for k, v in values.items():
        if k in SIDECAR_KEYS:
            sys.exit(f"{where}: {k}: an install key, which goes in the instance's agent-sidecar.env")
        if k in SIDECAR_QUARK_KEYS:
            sys.exit(f"{where}: {k}: Quark writes this one itself")
        if k.startswith(SIDECAR_SETTING) and k != SIDECAR_SETTING:
            settings[k] = v
        elif k.startswith(SIDECAR_AGENT_ENV) and k != SIDECAR_AGENT_ENV:
            agent_env[k.removeprefix(SIDECAR_AGENT_ENV)] = v
        else:
            sys.exit(
                f"{where}: {k}: start each key with {SIDECAR_SETTING} (a setting) or {SIDECAR_AGENT_ENV} (an agent variable)"
            )
    return settings, agent_env


def agent_sidecar(inst: Instance) -> dict[str, str]:
    """The optional agent sidecar from the instance's agent-sidecar.env: its URL and sha256 per architecture. Empty
    (no sidecar in the image) when the file is absent or sets nothing; each architecture needs both. images() adds
    the ARCH one to the workspace image as a layer of its own."""
    found = instance_env(inst, "agent-sidecar.env")
    where = str(inst.dir / "agent-sidecar.env")
    agent_sidecar_split({k: v for k, v in found.items() if k not in SIDECAR_KEYS}, where)
    found = {k: v for k, v in found.items() if k in SIDECAR_KEYS and v}
    for arch in ("ARM64", "AMD64"):
        if (f"AGENT_SIDECAR_URL_{arch}" in found) != (f"AGENT_SIDECAR_SHA256_{arch}" in found):
            sys.exit(
                f"{where}: set both AGENT_SIDECAR_URL_{arch} and AGENT_SIDECAR_SHA256_{arch}, or neither"
            )
    if found and f"AGENT_SIDECAR_URL_{ARCH.upper()}" not in found:
        sys.exit(
            f"{inst.dir / 'agent-sidecar.env'}: the cluster runs linux/{ARCH}; set AGENT_SIDECAR_URL_{ARCH.upper()}"
        )
    return found


def agent_sidecar_secret_name(inst: Instance) -> str:
    return f"{inst.cluster}/quark-cloud/agent-sidecar"


def agent_sidecar_settings(inst: Instance) -> tuple[dict[str, str], dict[str, str]] | None:
    """The agent sidecar every Cluster actor runs: its settings and every agent's variables, from the instance's
    agent-sidecar.env and the secrets stored by `agent-sidecar-secrets`. None: no sidecar (nothing installed or
    set). An installed sidecar with no settings of its own is on: it waits for the settings file, which then holds
    Quark's."""
    plain = {k: v for k, v in instance_env(inst, "agent-sidecar.env").items() if k not in SIDECAR_KEYS}
    secret_values = json.loads(sm_get(inst, agent_sidecar_secret_name(inst)) or "{}")
    if both := sorted(plain.keys() & secret_values.keys()):
        sys.exit(
            f"agent sidecar: {', '.join(both)} set in agent-sidecar.env and in Secrets Manager; keep one"
        )
    settings, agent_env = agent_sidecar_split(plain | secret_values, "agent sidecar")
    installed = bool(agent_sidecar(inst))
    if not (installed or settings or agent_env):
        return None
    return settings, agent_env


def agent_sidecar_secrets(inst: Instance, a: argparse.Namespace) -> None:
    """The agent sidecar's secrets (KEY=VALUE lines in --file, settings and agent variables as in agent-sidecar.env)
    into Secrets Manager. Values only travel through the file; an empty file removes them all."""
    value = env_file(Path(a.file).expanduser())
    agent_sidecar_split(value, a.file)
    sm_put(inst, agent_sidecar_secret_name(inst), json.dumps(value), "Quark Cloud's agent sidecar secrets")


def secret(name: str, namespace: str, data: dict[str, str]) -> dict:
    return {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": {"name": name, "namespace": namespace}, "stringData": data}  # fmt: skip


def verified_namespaces(docs: list[dict]) -> list[dict]:
    """Labels the namespaces Quark's own pods run in for the cluster's signature check (image_policy)."""
    for d in docs:
        if d["kind"] == "Namespace" and d["metadata"]["name"] in ("agent-system", "quark-cloud"):
            d["metadata"].setdefault("labels", {})["policy.sigstore.dev/include"] = "true"
    return docs


def deploy(inst: Instance, hotfix: bool = False) -> None:
    hotfix = release_guard(hotfix)
    pin = substrate_release.load()
    if substrate_release.upgrading(inst.cluster, pin):
        # The worker pool names this commit's worker image: a new one replaces every worker, awake hosts and all.
        raise SystemExit(
            f"this commit needs Substrate {pin.version}, and the cluster runs another: `up` upgrades it (see "
            "infra/terraform/envs/eks-quark/README.md). `deploy` changes nothing until then."
        )
    o = inst.out()
    # Before anything is mirrored or changed, so a mistake in it stops the deploy here.
    sidecar = agent_sidecar_settings(inst)
    pinned = images(inst, hotfix)
    image_policy(inst)
    monitoring(inst)  # the gateway's PROMETHEUS_URL
    rel = release(inst, pinned, hotfix)
    app = json.loads(sm_get(inst, f"{inst.cluster}/quark-cloud/github-app") or "null") or sys.exit(
        "no GitHub App yet: run `github-app` first"
    )
    push = json.loads(sm_get(inst, f"{inst.cluster}/quark-cloud/apns") or "{}")
    db = json.loads(sm_get(inst, o["quark_cloud_db_secret_arn"]) or "{}")
    token = cluster_api_token(inst)
    tables = o["gateway_tables"]
    warm = int(o["worker_warm_nodes"])
    values = {
        "EKS_REGION": inst.region,
        "EKS_PUBLIC_URL": inst.url,
        "EKS_USERS_TABLE": tables["users"],
        "EKS_REQUESTS_TABLE": tables["requests"],
        "EKS_LEDGER_TABLE": tables["ledger"],
        "EKS_REALTIME_TABLE": tables["realtime"],
        "EKS_SEALED_KMS_KEY": o["sealed_kms_key_arn"],
        "EKS_AGENT_GUARD_POLICY_ARN": o.get("agent_guard_policy_arn") or "",
        "EKS_WORKSPACE_CAP": str(int(o["worker_max_nodes"]) * ACTORS_PER_WORKER),
        # Older Terraform state has no such output until the next apply: keep the gateway's default of 1.
        "EKS_CLUSTER_WORKER_HOSTS": str(int(o.get("cluster_worker_hosts", 1))),
        "EKS_CLUSTER_SNAPSHOT_EVERY": str(o.get("cluster_snapshot_every", "4h")),
        "EKS_WORKER_HOST_DISK_GIB": str(int(o.get("worker_host_disk_gib") or 0)),
        "EKS_STATE_BUCKET": o.get("state_bucket") or "",  # from the next apply on: no copies until then
        "EKS_ECR_REGISTRY": o["ecr_registry"],
        "EKS_WORKER_MIN": str(warm),
        "EKS_WORKER_MAX": str(max(1, warm, int(o["worker_max_nodes"]))),
        "EKS_KUBE_API_IP": run(
            inst.kc("-n", "default", "get", "service", "kubernetes", "-o", "jsonpath={.spec.clusterIP}"),
            capture=True,
        ).strip(),
        "WORKSPACE_GATEWAY_IMAGE": pinned["platform/workspace-gateway"],
        "GITHUB_PROVIDER_IMAGE": pinned["platform/github-credential-provider"],
    }

    # 1. The platform Quark Clusters run on (agent-system, ate-workspaces).
    text = run(["kubectl", "kustomize", "--load-restrictor", "LoadRestrictionsNone", str(MANIFESTS / "platform")],
               capture=True)  # fmt: skip
    if int(o.get("worker_host_disk_gib") or 0):
        text += "\n---\n" + run(
            ["kubectl", "kustomize", str(ROOT / "k8s/platform/actor-disks")], capture=True
        )
        values |= {"EKS_WORKER_ZONE": o["worker_zone"], "EKS_CLUSTER": inst.cluster,
                   "EKS_TAGS_CSV": tags_csv(o["tags"])}  # fmt: skip
    for k in ("WORKSPACE_GATEWAY_IMAGE", "GITHUB_PROVIDER_IMAGE"):
        text = text.replace(k, values.pop(k))
    docs = verified_namespaces([d for d in yaml.safe_load_all(fill(text, values)) if d])
    manifests = next(
        d
        for d in docs
        if d["kind"] == "ConfigMap" and d["metadata"]["name"].startswith("workspace-gateway-manifests")
    )
    for persona, t in templates(pinned["workspace/base"]).items():
        manifests["data"][f"template-{persona}.yaml"] = yaml.safe_dump(t)
        egress = kind.TEMPLATES / f"egress-policy-{persona}.yaml"
        if egress.exists():
            manifests["data"][egress.name] = egress.read_text()
    for d in docs:
        if d["kind"] == "WorkerPool":
            live = run(inst.kc("-n", d["metadata"]["namespace"], "get", "workerpool", d["metadata"]["name"],
                               "--ignore-not-found", "-o", "jsonpath={.spec.replicas}"), capture=True)  # fmt: skip
            d["spec"]["replicas"] = pool_replicas(live.strip(), warm)
    apply_docs(inst, [d for d in docs if d["kind"] == "Namespace"])
    apply_docs(inst, [
        secret("quark-cluster-api", "agent-system", {"token": token}),
        secret("worker-autoscaler", "agent-system", {"token": capacity_api_token(token)}),
        # The provider refreshes people's GitHub sign-ins with Quark Cloud's App client.
        secret("quark-cloud-github", "agent-system",
               {"client-id": app["client-id"], "client-secret": app["client-secret"]}),
    ])  # fmt: skip
    apply_docs(inst, [d for d in docs if d["kind"] != "Namespace"])
    with operator_token(inst) as tok:
        run(["just", f"cluster={inst.cluster}", f"ate_token_file={tok}", "gateway-ate-owner"], cwd=ROOT)

    # 2. The edge's route to the gateway, and its proxy's settings (its access log). `edge` applied the rest.
    edge_docs = yaml.safe_load_all(fill((MANIFESTS / "edge.yaml").read_text(), {
        "EKS_EDGE_CERT_ARN": o["edge_acm_certificate_arn"], "EKS_EDGE_SG": o["edge_nlb_security_group_id"],
        "EKS_CLUSTER": inst.cluster, "EKS_HOSTNAME": inst.hostname, "EKS_TAGS_CSV": tags_csv(o["tags"])}))  # fmt: skip
    apply_docs(inst, [d for d in edge_docs if d and d["kind"] in ("EnvoyProxy", "HTTPRoute")])

    # 3. Quark Cloud.
    ca = urllib.request.urlopen(o["rds_ca_bundle_url"], timeout=30).read().decode()
    tele = telemetry_env(inst)
    console.print(
        "PostHog key set: telemetry on" if tele.get("POSTHOG_KEY") else "no PostHog key: telemetry off"
    )
    console.print(f"agent sidecar on: {len(sidecar[0])} settings, {len(sidecar[1])} agent variables"
                  if sidecar else "no agent sidecar")  # fmt: skip
    text = fill((MANIFESTS / "cloud/quark-cloud.yaml").read_text(), {
        "EKS_QUARK_CONTROL_IMAGE": pinned["quark-cloud/quark-control"],
        "EKS_PUBLIC_URL": inst.url,
        "EKS_DATABASE_HOST": db.get("host") or sys.exit("no Quark Cloud database login: terraform apply first"),
        "EKS_DATABASE_PORT": str(db["port"]),
        "EKS_DATABASE_NAME": db["dbname"],
        "EKS_DATABASE_USER": db["username"],
        "EKS_ORG_ROLES_PRINCIPAL": o["org_roles_principal_arn"],
        "EKS_AWS_OWN_ACCOUNT_ROLES": "true" if o.get("agent_guard_policy_arn") else "false",
        "EKS_AWS_REGION": inst.region,
        "EKS_AGENTS_DEFAULT_AWS_REGION": inst.agents_region,
        "EKS_SIGN_IN": inst.sign_in,
        "EKS_APNS_APP": push.get("app", "systems.quark.ios"),
        "EKS_ADMINS": inst.admins,
        "EKS_RELEASE_ID": rel["id"],
    })  # fmt: skip
    docs = verified_namespaces([d for d in yaml.safe_load_all(text) if d])
    apply_docs(inst, [d for d in docs if d["kind"] == "Namespace"])
    apply_docs(inst, [
        secret("quark-cloud", "quark-cloud", {
            "signing-key": signing_key(inst, pinned["quark-cloud/quark-control"]),
            "database-password": db["password"],
            "github-client-id": app["client-id"], "github-client-secret": app["client-secret"],
            "github-app-id": app["app-id"], "github-app-key": app["app-key"],
            "posthog-key": tele.get("POSTHOG_KEY", ""), "posthog-host": tele.get("POSTHOG_HOST", ""),
            **{f"apns-{k}": push[k] for k in ("key", "key-id", "team") if push},
            # JSON objects for quark-control; an empty config means no sidecar, while {} is one with no settings.
            "agent-sidecar-config": json.dumps(sidecar[0]) if sidecar else "",
            "agent-sidecar-agent-env": json.dumps(sidecar[1]) if sidecar and sidecar[1] else ""}),
        secret("quark-cluster-api", "quark-cloud", {"token": token}),
        {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "rds-ca", "namespace": "quark-cloud"},
         "data": {"ca.pem": ca}},
        {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": RELEASE_CM, "namespace": "quark-cloud"},
         "data": {"release.json": json.dumps(rel)}},
    ])  # fmt: skip
    apply_docs(inst, [d for d in docs if d["kind"] != "Namespace"])
    for ns, dep in [("agent-system", "workspace-gateway"), ("agent-system", "github-credential-provider"),
                    ("agent-system", "worker-autoscaler"), ("quark-cloud", "quark-control")]:  # fmt: skip
        run(inst.kc("-n", ns, "rollout", "status", f"deployment/{dep}", "--timeout=5m"))
    console.print(f"[green]Quark Cloud is up[/] at {inst.url}, release {rel['id']}")


# ---- Releases

RELEASE_CM = "quark-cloud-release"
PR_TITLE = re.compile(r"^(?P<title>.*?)\s*\(#(?P<pr>\d+)\)\s*$")


def git(*args: str) -> str:
    return run(["git", "-C", str(kind.QUARK_ROOT), *args], capture=True).strip()


def release_guard(hotfix: bool) -> bool:
    """Refuses a checkout with uncommitted changes, and one whose commit isn't on origin/main unless hotfix. Returns
    whether it is a hotfix (a commit not on main)."""
    if git("status", "--porcelain", "--", *kind.QUARK_PATHSPEC):
        sys.exit(
            "uncommitted changes: Quark Cloud deploys only committed work. Commit and push it, or stash it."
        )
    run(["git", "-C", str(kind.QUARK_ROOT), "fetch", "-q", "origin", "main"])
    on_main = subprocess.run(["git", "-C", str(kind.QUARK_ROOT), "merge-base", "--is-ancestor", "HEAD", "origin/main"],
                             check=False).returncode == 0  # fmt: skip
    if not on_main and not hotfix:
        sys.exit(
            "HEAD isn't on origin/main: merge it first, or deploy with --hotfix to mark the release a hotfix."
        )
    return not on_main


def changes_between(previous: str | None, commit: str) -> list[dict]:
    """The first-parent commits after previous up to commit, newest first, as {pr, title} (squash merges name their
    pull request as `(#585)`). Nothing when previous isn't an ancestor (the first release, or after a hotfix)."""
    if not previous:
        return []
    ok = subprocess.run(["git", "-C", str(kind.QUARK_ROOT), "merge-base", "--is-ancestor", previous, commit],
                        check=False, capture_output=True).returncode == 0  # fmt: skip
    if not ok:
        return []
    out = []
    for subject in filter(
        None, git("log", "--first-parent", "--format=%s", f"{previous}..{commit}").splitlines()
    ):
        m = PR_TITLE.match(subject)
        out.append({"pr": int(m["pr"]), "title": m["title"]} if m else {"title": subject})
    return out


def next_release(previous: dict | None, commit: str, version: str, images: dict[str, str], now, hotfix: bool,
                 deployed_by: str | None, changes) -> dict:  # fmt: skip
    """The release this deploy is: the previous one when the commit and images are the same, else a new one dated
    `now` (UTC), numbered after any release already made that day. `changes(previous_commit)` lists what's new."""
    if previous and previous.get("commit") == commit and previous.get("images") == images:
        return previous
    day = now.strftime("%Y.%m.%d")
    n = 1
    if previous and previous.get("id", "").startswith(day + "."):
        n = int(previous["id"].rsplit(".", 1)[1]) + 1
    return {
        "id": f"{day}.{n}", "version": version, "commit": commit, "previous": previous and previous["id"],
        "deployed_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"), "deployed_by": deployed_by, "hotfix": hotfix,
        "changes": changes(previous and previous.get("commit")), "images": images,
    }  # fmt: skip


def previous_release(inst: Instance) -> dict | None:
    code, text = kind.out(inst.kc("-n", "quark-cloud", "get", "configmap", RELEASE_CM, "-o", "json"))
    if code != 0:
        return None
    return json.loads(json.loads(text).get("data", {}).get("release.json") or "null")


def release(inst: Instance, pinned: dict[str, str], hotfix: bool) -> dict:
    import datetime

    commit = git("rev-parse", "HEAD")
    previous = previous_release(inst)
    r = next_release(
        previous, commit, kind.quark_build_version(), pinned, datetime.datetime.now(datetime.UTC), hotfix,
        git("config", "user.name") or None, lambda prev: changes_between(prev, commit),
    )  # fmt: skip
    if r is previous:
        console.print(f"same commit and images as release {r['id']}: no new release")
    else:
        console.print(f"release [bold]{r['id']}[/]: {r['version']}, {len(r['changes'])} pull requests since "
                      f"{r['previous'] or 'the first release'}{' (hotfix)' if hotfix else ''}")  # fmt: skip
    return r


def up(inst: Instance, hotfix: bool = False) -> None:
    release_guard(hotfix)  # before the long steps, so a dirty checkout stops at once
    kubeconfig(inst)
    karpenter(inst)
    edge(inst)
    substrate(inst)
    cloud_db(inst)
    deploy(inst, hotfix)


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument(
        "--instance", required=True, help="the deployment's settings directory (outside this repo)"
    )
    sub = p.add_subparsers(dest="cmd", required=True)
    for name in ("state-bucket", "init", "plan", "apply", "kubeconfig", "karpenter", "edge", "substrate", "cloud-db",
                 "images", "image-policy", "monitoring", "deploy", "up"):  # fmt: skip
        sp = sub.add_parser(name)
        if name in ("images", "deploy", "up"):
            sp.add_argument("--hotfix", action="store_true", help="deploy a commit that isn't on origin/main")
    gh = sub.add_parser("github-app", help="store Quark Cloud's GitHub App, from files")
    gh.add_argument("--app-file", help="the JSON github_app_setup.py create --secret-file F --keep-key wrote")
    for f in ("client-id-file", "client-secret-file", "app-id-file", "app-key-file"):
        gh.add_argument(f"--{f}")
    pk = sub.add_parser(
        "push-key", help="store Apple's push key for the iPhone and iPad app, from its .p8 file"
    )
    pk.add_argument("--key-file", required=True)
    pk.add_argument("--key-id", required=True, help="the key's id, as Apple lists it")
    pk.add_argument("--team", required=True, help="the Apple developer team's id")
    pk.add_argument("--app", default="systems.quark.ios", help="the app's bundle id")
    sc = sub.add_parser("agent-sidecar-secrets", help="store the agent sidecar's secrets, from a file")
    sc.add_argument("--file", required=True, help="KEY=VALUE lines: AGENT_SIDECAR_<KEY> or AGENT_ENV_<NAME>")
    a = p.parse_args()
    inst = Instance(a.instance)
    commands = {
        "state-bucket": state_bucket, "init": tf_init, "plan": tf_plan, "apply": tf_apply, "kubeconfig": kubeconfig,
        "karpenter": karpenter, "edge": edge, "substrate": substrate, "cloud-db": cloud_db,
        "images": lambda i: console.print(images(i, a.hotfix)), "image-policy": image_policy, "monitoring": monitoring,
        "deploy": lambda i: deploy(i, a.hotfix), "up": lambda i: up(i, a.hotfix),
    }  # fmt: skip
    if a.cmd == "github-app":
        github_app(inst, a)
    elif a.cmd == "push-key":
        push_key(inst, a)
    elif a.cmd == "agent-sidecar-secrets":
        agent_sidecar_secrets(inst, a)
    else:
        commands[a.cmd](inst)
    return 0


if __name__ == "__main__":
    sys.exit(main())
