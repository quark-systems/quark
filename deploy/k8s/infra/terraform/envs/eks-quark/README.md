# eks-quark

A production Quark deployment on EKS: Quark Cloud and the Quark Cluster platform in one
cluster per environment, sized to scale workers to zero.

What it creates:

- VPC and EKS with a small arm64 `system` node group. gVisor worker nodes come from
  **Karpenter** (`karpenter.tf`, NodePool in `k8s/eks/karpenter.yaml`), one per
  WorkerPool worker. `worker-autoscaler` (`k8s/eks/platform/autoscaler.yaml`) sizes the pool
  between `worker_warm_nodes` and `worker_max_nodes`: it adds a worker when a runtime or
  worker host finds no room, and removes one that has been empty for 10 minutes.
- One **RDS Postgres** for Substrate and Quark Cloud (`rds.tf`). Quark Cloud's login is a
  Secrets Manager secret (`quark_cloud_db_secret_arn`).
- **DynamoDB** tables for workspace-gateway (`dynamodb.tf`) and a **KMS key** that seals
  cluster secrets and agent sign-ins (`gateway_iam.tf`). Workloads get AWS access through
  EKS Pod Identity only.
- **Edge** (`edge.tf`): a Route 53 zone for `platform_hostname`, ACM certificates,
  CloudFront with WAF in front of an NLB that only accepts CloudFront's origin-facing
  ranges, and Envoy Gateway behind it.
- ECR repositories, S3 buckets for snapshots, assets and copies of runtimes' state, and an SSM bastion for the private API
  endpoint.

Keep deployment-specific values (account profile, hostname, tags, state bucket) outside
this repository, for example in a private deployment repo: a directory with
`terraform.tfvars` (see `example.tfvars`) and `backend.hcl` (see `backend.hcl.example`).
`scripts/eks.py --instance <dir>` drives everything from it:

```sh
scripts/eks.py --instance ~/deploy/my-quark state-bucket   # once
scripts/eks.py --instance ~/deploy/my-quark init
scripts/eks.py --instance ~/deploy/my-quark plan            # review it
scripts/eks.py --instance ~/deploy/my-quark apply
scripts/eks.py --instance ~/deploy/my-quark github-app --app-file ~/deploy/my-quark-app.json  # once, see below
scripts/eks.py --instance ~/deploy/my-quark up              # cluster add-ons, Substrate, images, Quark Cloud
scripts/eks.py --instance ~/deploy/my-quark plan && scripts/eks.py --instance ~/deploy/my-quark apply  # origin record
```

Images come from CI, not from the machine running `eks.py`: it deploys the signed images
`.github/workflows/images.yml` published for the checked-out commit, and the cluster refuses unsigned Quark pods
(docs/images-supply-chain.md). The machine needs `cosign` 3.x and `crane`, not a Docker build.

`eks.py deploy` also installs monitoring (kube-prometheus-stack from `k8s/platform/monitoring`, in namespace
`monitoring`, a 50 GiB gp3 volume on the system nodes): the gateway reads it for the instance admin's fleet view
(nodes' CPU, memory and disk). `eks.py monitoring` runs that step alone. In-cluster only; reach Grafana with a
port-forward.

Later releases can run from GitHub Actions in that private repo instead of someone's machine, with no AWS key stored:
set `operator_role_arn` and `github_actions` (see `example.tfvars`), apply once by hand, and have its workflows assume
the roles in the `github_actions_role_arns` output. `logs` reads pods and logs, `deploy` runs `eks.py deploy`, and the
optional `infra` applies Terraform and runs `eks.py up`, and so administers the account and the cluster. Trust `deploy` through a GitHub environment with
required reviewers, so that a person approves each run. The roles trust exact subjects: a repo's own `sub` claim may
carry owner and repo ids (`repo:OWNER@ID/REPO@ID:...`), and changes when the repo is transferred or renamed.

After the first apply, delegate `platform_hostname` from the parent domain by adding the
`route53_name_servers` output as NS records at your DNS provider; the ACM certificates
validate once that resolves.

Substrate's only bootstrap owner is the ServiceAccount `ate-operators/quark-operator`
(`k8s/eks/operator.yaml`), not upstream's shared `ate-system/ate-client`. Admin steps with
`kubectl-ate` need its token: `kubectl create token quark-operator -n ate-operators
--audience api.ate-system.svc --duration 10m > F`, then `--token-file F` (or
`just ate_token_file=F ...`). `eks.py deploy` does this itself.

Quark Cloud needs its own GitHub App, owned by whoever runs the deployment. Create it with
the manifest flow, which sets the callback and permissions (`scripts/github_app_setup.py`):

```sh
scripts/github_app_setup.py create --name <unique-name> --keep-key --secret-file ~/deploy/my-quark-app.json --org-members-read \
    --public-url https://<platform_hostname> --callback-path /v1/auth/github/callback \
    --setup-url https://<platform_hostname>/ [--org <org>] [--private]
```

Then install it on the accounts and repos people's projects use. Only an org owner can link an
org's installation in Quark Cloud (it checks with the Members: read permission above).

`hibernate = true` removes the cluster, NAT and bastion and keeps data (RDS, DynamoDB, S3, KMS).

Agents in this account (`allow_own_account_roles = true`): by default org admins can only add roles in other AWS
accounts. With this on, they may also add a role in the account Quark Cloud runs in, so projects can use its services.
The role must be under `/quark-agents/`, be tagged `QuarkAgentRole = true` (the gateway's IAM assumes no other role
here), and require the org's external id (the gateway checks that a wrong one is refused). Give it whatever policies
the projects need: the gateway adds the guard policy (`agent_guard.tf`, output `agent_guard_policy_arn`) to every such
session, so whatever the role allows, an agent can't reach this deployment's resources, change IAM outside
`/quark-agents/`, make roles or users without the guard as their boundary, assume other roles, or turn off CloudTrail.
Use the trust policy the console's Add account dialog copies (two statements: AssumeRole with the external id, and
TagSession).

Passing roles (iam:PassRole): agents may pass roles under `/quark-agents/` to any service. Work that hands AWS another
existing role (a CloudFormation service role, an EC2 instance role) needs an org admin to list it on the account:
console › Connections › the account's Settings › "Roles agents may pass" (full role ARNs in this account, at most 10).
The gateway puts them on the session as tags `QuarkPassRole0..9`, and the guard lets the session pass exactly those,
only to CloudFormation and EC2, and never this deployment's own roles. A role passed to CloudFormation or EC2 acts with
its own permissions, not the guard's, so list only roles whose permissions you'd give the agents directly.

Agents' AWS region: a Project's agents get `AWS_REGION` for its cloud account. In this account it defaults to
`region`; in other orgs' accounts to `agents_default_aws_region` (empty: `region`). A Project may choose another in
Settings › Connections. `scripts/eks.py deploy` passes both to Quark Cloud; no apply is needed to change it.

Who may sign in: `quark_cloud_sign_in = "open"` (the default) lets any GitHub account in. `"allowlist"` lets in only
the deployment admins in `quark_cloud_admins` (comma-separated numeric GitHub user ids), the people they add on the
console's Access page, and anyone with a pending org invitation. Removing someone ends their sign-ins. The rule only
seeds the first start: after that an instance admin switches it on the Access page, with no deploy. Changing the
admins needs only `scripts/eks.py deploy`.

## Upgrading Substrate

`eks.py substrate` (part of `up`, not of `deploy`) installs the pinned Substrate release. An upgrade migrates its
database, which can't be undone, and replaces every gVisor worker. Files are kept. Saved memory is not: runtimes and
worker hosts start fresh when they next wake, so agents start again in their conversations. Until then `deploy` refuses
a commit that pins another release than the one that runs.

1. Pause the work, and wait until every worker host is asleep. The installer refuses while one is awake, being put to
   sleep, or its last save is still being uploaded (`--evict-worker-hosts` goes ahead and loses that work).
2. `aws rds create-db-snapshot --db-instance-identifier <cluster>-substrate --db-snapshot-identifier <name>`, and wait
   for it.
3. `eks.py up`. It installs Substrate before the gateway that needs it. From GitHub Actions it takes the `infra` role:
   `deploy` can't read the database's logins or write the gVisor assets. Keep the work paused until it is done.

## Disks for worker hosts

With `worker_host_disk_gib` a new worker host's home folder is an EBS disk, so clones, builds and conversations outlive
a crash. All gVisor workers are then in `worker_zone`. Those in another zone are replaced, so choose the one most are
in. `eks.py karpenter` (part of `up`) refuses while a worker host is awake or its save is still being uploaded.
Karpenter leaves nodes marked `karpenter.sh/do-not-disrupt` where they are: remove the mark first.

1. Set both variables, then `eks.py plan` and `apply` (the disk adapter's IAM role).
2. `eks.py up`, for the zone rule (`karpenter`), Substrate and the gateway's settings.
3. `scripts/disk-test.py --context <cluster> --in-use` breaks a test host of its own and checks its files.
4. Upgrade the runtimes. Only then are worker hosts from before replaced, each once it is idle with nothing on it that
   is only there. Until that, they stay as they are.

Disks can't grow or change zone, and are billed while their hosts sleep. A deleted host's disk is kept for seven days
(`quark.dev/deleted-at`).
