data "aws_availability_zones" "available" {
  filter {
    name   = "opt-in-status"
    values = ["opt-in-not-required"]
  }
}

locals {
  azs = slice(data.aws_availability_zones.available.names, 0, 3)

  # IMDSv2 only, hop limit 1: pods (and the Substrate egress gateway) cannot reach node credentials.
  imds_locked = {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }
}

module "vpc" {
  source  = "terraform-aws-modules/vpc/aws"
  version = "~> 6.7"

  name = var.cluster_name
  cidr = var.vpc_cidr
  azs  = local.azs

  private_subnets = [for i, _ in local.azs : cidrsubnet(var.vpc_cidr, 3, i)]       # /19s
  public_subnets  = [for i, _ in local.azs : cidrsubnet(var.vpc_cidr, 8, 200 + i)] # /24s

  enable_nat_gateway = !var.hibernate # RDS needs no egress, so the NAT (and its EIP) go while hibernated.
  single_nat_gateway = true           # Single NAT gateway for cost; set false for per-AZ HA.

  public_subnet_tags = { "kubernetes.io/role/elb" = 1 }
  private_subnet_tags = {
    "kubernetes.io/role/internal-elb" = 1
    "karpenter.sh/discovery"          = var.cluster_name # where Karpenter launches gVisor workers (karpenter.tf)
  }
}

# Hibernation (`just sleep`): the whole cluster goes; everything it would need on `just wake` lives outside it.
moved {
  from = module.eks
  to   = module.eks[0]
}

module "eks" {
  source  = "terraform-aws-modules/eks/aws"
  version = "~> 21.29"
  count   = var.hibernate ? 0 : 1

  name               = var.cluster_name
  kubernetes_version = var.kubernetes_version

  # Provider default_tags don't reach what EC2 launches (node instances, their volumes and ENIs); the module copies
  # these into the launch templates' tag specifications.
  tags = local.tags

  # No public API endpoint. Nodes reach the private one directly, operators through the bastion (bastion.tf).
  endpoint_private_access = true
  endpoint_public_access  = false
  security_group_additional_rules = {
    bastion_to_api = {
      description              = "Operators to the Kubernetes API, through the SSM bastion"
      from_port                = 443
      to_port                  = 443
      source_security_group_id = aws_security_group.bastion.id
    }
  }

  authentication_mode = "API" # IAM access entries only; the aws-auth ConfigMap is ignored

  # Whoever runs Terraform administers the cluster and its KMS key, unless operator_role_arn names who does. Without it,
  # an apply from GitHub Actions would take the operator's access away (github_actions.tf).
  enable_cluster_creator_admin_permissions = var.operator_role_arn == ""
  kms_key_administrators                   = var.operator_role_arn == "" ? [] : [var.operator_role_arn]
  access_entries = { for name, a in local.cluster_access : name => {
    principal_arn = a.role
    type          = "STANDARD"
    policy_associations = {
      (a.key) = {
        policy_arn   = "arn:${local.partition}:eks::aws:cluster-access-policy/${a.policy}"
        access_scope = { type = "cluster" }
      }
    }
  } }

  # Minimal EKS uses the cluster's default AWS-owned encryption instead of a customer-managed key.
  create_kms_key    = !local.minimal_aws
  encryption_config = local.minimal_aws ? null : {}

  vpc_id     = module.vpc.vpc_id
  subnet_ids = module.vpc.private_subnets

  addons = {
    coredns    = {}
    kube-proxy = {}
    vpc-cni = {
      before_compute = true
      # Required for NetworkPolicy enforcement; without it NetworkPolicies are ignored.
      configuration_values = jsonencode({ enableNetworkPolicy = "true" })
    }
    eks-pod-identity-agent = {
      before_compute = true
    }
    # gp3 PVCs (k8s/platform/monitoring/storageclass.yaml). The association is set on the addon so the
    # controller has credentials from its first start.
    aws-ebs-csi-driver = {
      pod_identity_association = [{
        role_arn        = module.ebs_csi_pod_identity.iam_role_arn
        service_account = "ebs-csi-controller-sa"
      }]
    }
  }

  # The module's default node SG only allows node<->node TCP 1025-65535 and DNS. Substrate pods talk
  # pod-to-pod on privileged ports (ate-api-server :443, worker atunnel :443/:8443, router, egress),
  # so atelet/workers on one node cannot reach the control plane on another without this.
  node_security_group_tags = { "karpenter.sh/discovery" = var.cluster_name }

  node_security_group_additional_rules = {
    ingress_self_all_tcp = {
      description = "Node to node all TCP (Substrate pod-to-pod on 443/8443/80)"
      protocol    = "tcp"
      from_port   = 0
      to_port     = 65535
      type        = "ingress"
      self        = true
    }
  }

  # System nodes only. gVisor workers come from Karpenter (karpenter.tf, k8s/eks/karpenter.yaml): it launches a node
  # when a Substrate WorkerPool replica can't be placed and removes it when the replica goes.
  eks_managed_node_groups = {
    system = {
      ami_type       = "AL2023_ARM_64_STANDARD"
      instance_types = [var.system_instance_type]
      min_size       = 2
      max_size       = 4
      desired_size   = 2

      metadata_options = local.imds_locked
    }
  }
}

module "ebs_csi_pod_identity" {
  source  = "terraform-aws-modules/eks-pod-identity/aws"
  version = "~> 2.11"

  name                      = "${var.cluster_name}-ebs-csi-controller"
  attach_aws_ebs_csi_policy = true
  # The association lives on the aws-ebs-csi-driver addon (module.eks), so it goes with the cluster on sleep.
}
