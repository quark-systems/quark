# eks-quark

A production Quark deployment on EKS: Quark Cloud and the Quark Cluster platform in one
cluster per environment, sized to scale workers to zero.

What it creates:

- VPC and EKS with a small arm64 `system` node group. gVisor worker nodes come from
  **Karpenter** (`karpenter.tf`, NodePool in `k8s/eks/karpenter.yaml`), so worker capacity
  follows the WorkerPool instead of running fixed nodes.
- One **RDS Postgres** for Substrate and Quark Cloud (`rds.tf`). Quark Cloud's login is a
  Secrets Manager secret (`quark_cloud_db_secret_arn`).
- **DynamoDB** tables for workspace-gateway (`dynamodb.tf`) and a **KMS key** that seals
  cluster secrets and agent sign-ins (`gateway_iam.tf`). Workloads get AWS access through
  EKS Pod Identity only.
- **Edge** (`edge.tf`): a Route 53 zone for `platform_hostname`, ACM certificates,
  CloudFront with WAF in front of an NLB that only accepts CloudFront's origin-facing
  ranges, and Envoy Gateway behind it.
- ECR repositories, S3 snapshot/asset buckets and an SSM bastion for the private API
  endpoint.

Keep deployment-specific values (account profile, hostname, tags, state bucket) outside
this repository, for example in a private deployment repo, and pass them in:

```sh
terraform init -backend-config=/path/to/backend.hcl
terraform apply -var-file=/path/to/my.tfvars
```

See `example.tfvars` and `backend.hcl.example`. After the first apply, delegate
`platform_hostname` from the parent domain by adding the `route53_name_servers` output as
NS records at your DNS provider.

`hibernate = true` removes the cluster, NAT and bastion and keeps data (RDS, DynamoDB, S3, KMS).
