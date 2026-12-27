# Quark Cloud images: where they're built, and how a deployment trusts them

Quark Cloud and its Quark Clusters run four images. They are built in one place, GitHub Actions in this public repo
(`.github/workflows/images.yml`), and every deployment runs the same bytes. Nobody builds a deployment's images on
their own machine.

| Image | Source | Runs as |
| :--- | :--- | :--- |
| `ghcr.io/quark-systems/quark/quark-control` | `deploy/aws/control/Dockerfile` | Quark Cloud (pod) |
| `ghcr.io/quark-systems/quark/workspace-gateway` | `deploy/k8s/services/workspace-gateway` | pod |
| `ghcr.io/quark-systems/quark/github-credential-provider` | `deploy/k8s/services/github-credential-provider` | pod |
| `ghcr.io/quark-systems/quark/workspace` | `deploy/k8s/images/base`, target `base` | Cluster actors (core, worker hosts) |

## What CI does

Main is built once a night (03:17 UTC), plus `hotfix/*` branches, `v*` tags and hand-started runs -- not on every
push to `main`. The nightly run first checks whether main's newest commit already has `sha-<commit>` images for
all four; if it does, it does not build. Tag, hotfix and hand-started runs always build. A hand run builds the
newest commit of the branch it is started on; there is no input for an older commit, because cosign's identity
and the SLSA provenance are bound to the run's ref and sha, not to a checked-out commit.

1. **Build** each image natively on `linux/amd64` and `linux/arm64` runners with buildx. Its Quark source is the
   commit itself (`git archive`, without `deploy/k8s`, plus `.quark-build` from `git describe`), like
   `scripts/kind.py stage_quark_source`. Pushed by digest, with no tag yet.
2. **Join** the two into one multi-arch index, tagged `sha-<commit>`, plus `main` or the release tag.
3. **Scan** the index with Trivy. A critical finding that has a fix stops the job here, and the image stays
   **unsigned**, so no deployment will take it. `.trivyignore` lists any exception, with a reason.
4. **Sign** it keylessly with cosign: a short-lived Fulcio certificate for the workflow's GitHub OIDC identity,
   recorded in Rekor, the public transparency log. There is no key to keep or leak.
5. **Attest** its SLSA build provenance and a CycloneDX SBOM as GitHub artifact attestations, pushed beside the image.
   Check them with `gh attestation verify oci://ghcr.io/quark-systems/quark/<image>@<digest> -R quark-systems/quark`.

Base images and Actions are pinned by digest
and commit sha. Dependabot (`.github/dependabot.yml`) keeps them current, and tools inside the workspace image are
pinned in `images/base`. Every workflow runs with least-privilege `permissions:`. Only the `publish` job can request
an OIDC token or write packages and attestations.

## What a deployment does (`scripts/eks.py`)

`deploy`, or `images` on its own, for the checked-out commit (a clean commit on `origin/main`, or `--hotfix`):

1. Waits for CI to publish `sha-<commit>` for all four images, for up to 3 hours. It stops at once if the commit
   has no Images run (main is only built once a night, so most commits have none yet) or if its run finished
   without publishing: start the Images workflow by hand on `main` and wait about 20 minutes (it builds main's
   newest commit, so it only helps while this commit is still the tip), or deploy the newest commit that
   already has images.
2. Checks each image's signature with `cosign verify`. The signer must be
   `https://github.com/quark-systems/quark/.github/workflows/images.yml@refs/heads/main` or `@refs/tags/v*`. With
   `--hotfix`, a `hotfix/*` branch is also accepted. Anything else stops the deploy.
3. Copies each index by digest into the cluster's ECR (`crane copy`). The digest doesn't change, and atelet pulls
   actor images from ECR. Each ECR tag is immutable: `sha-<commit>-<digest prefix>`.
4. Rolls out pods and Cluster templates pinned by those ECR digests, as a Quark Cloud release (dated id, such as
   `2026.12.18.2`).

**In the cluster**, `image-policy` (run by `deploy`) installs the sigstore policy-controller. It adds one
`ClusterImagePolicy` for each pod image, and labels `quark-cloud` and `agent-system` with
`policy.sigstore.dev/include=true`. A pod in those namespaces whose image is a Quark ECR repo must carry the same
signature, which is read from GHCR (`source.oci`). Otherwise the admission webhook refuses the pod. Other images in
those namespaces only produce a warning. Actor images aren't pods, so step 2 covers them, and only `eks.py` gives the
gateway a template.

The policy-controller fails closed: while its webhook is down, new pods in the labelled namespaces are refused, and
running ones keep running. To switch the check off in an emergency, run
`kubectl label ns quark-cloud agent-system policy.sigstore.dev/include-`.

## Nothing deployment-specific in an image

The images are public and shared by every deployment, so none of them may hold one deployment's settings: accounts,
tags, domains, keys, or analytics keys. Those reach Quark at run time from the deployment's own instance directory
(`terraform.tfvars`, `backend.hcl`, `telemetry.env`), Secrets Manager and ConfigMaps. Keep the instance directory in
the deployment's own private repo.

The one optional exception is an **agent sidecar** (`agent-sidecar.env`, see `images/README.md`). `eks.py` adds it
as one extra layer on top of the signed workspace image (`crane append`) and pushes the result only to that
deployment's ECR. The base under it is still the signed public image.

## Forks

`QUARK_IMAGE_REPO=<owner>/<repo> scripts/eks.py ...` deploys a fork's images: its own `images.yml` runs publish
them to `ghcr.io/<owner>/<repo>/...`, and the signer and cluster policy follow that repo.

## First run

New GHCR packages start **private**. After the first publish, an org owner sets each of the four packages under
github.com/orgs/quark-systems/packages to **Public** (Package settings › Change visibility). The `cache` package can
stay private.
