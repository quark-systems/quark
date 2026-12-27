# Operating this deployment from GitHub Actions instead of someone's machine: IAM roles that workflows of one private
# deployment repo assume with GitHub's OIDC token, so no AWS key is stored anywhere. Off unless var.github_actions is set.
#
#   <cluster>-github-logs    reads pods and their logs (AmazonEKSViewPolicy: no Kubernetes secrets)
#   <cluster>-github-deploy  runs `eks.py deploy`: admin inside the cluster, but in AWS only what a release touches
#   <cluster>-github-infra   runs `eks.py plan`, `apply` and `up` (only with infra = true). Terraform manages this whole
#                            environment, IAM included, so this role is an administrator of the account, and it is
#                            one of the cluster too: `up` upgrades Substrate and the cluster's add-ons
#
# Whoever can get a trusted subject can use the role. Give deploy_subjects a GitHub environment with required reviewers
# (repo:OWNER/REPO:environment:NAME) so that a person approves each run; a branch subject trusts everyone who can push.

variable "github_actions" {
  description = "Lets GitHub Actions operate this deployment. logs_subjects and deploy_subjects: the exact OIDC `sub` claims each role trusts, for example repo:OWNER/REPO:ref:refs/heads/main or repo:OWNER/REPO:environment:production (repos with immutable subjects have OWNER@ID/REPO@ID). deploy_subjects also covers infra. state_bucket: the Terraform state bucket (backend.hcl). create_provider: true when the account has no token.actions.githubusercontent.com provider yet. infra: also make the role that applies Terraform."
  type = object({
    logs_subjects   = list(string)
    deploy_subjects = list(string)
    state_bucket    = string
    create_provider = optional(bool, false)
    infra           = optional(bool, false)
  })
  default = null
  validation {
    condition = var.github_actions == null ? true : (
      length(var.github_actions.logs_subjects) > 0 && length(var.github_actions.deploy_subjects) > 0 &&
      alltrue([
        for s in concat(var.github_actions.logs_subjects, var.github_actions.deploy_subjects) :
        can(regex("^repo:[^*?]+$", s))
      ])
    )
    error_message = "github_actions needs at least one logs and one deploy subject, each exact: starting with repo: and without wildcards."
  }
}

variable "operator_role_arn" {
  description = "IAM role of the people who operate this deployment by hand (for SSO, the AWSReservedSSO_... role's ARN with its path). It stays the cluster's admin and its KMS key's administrator whoever runs Terraform. Empty: whoever runs Terraform is. Set it before anyone else, such as GitHub Actions, applies."
  type        = string
  default     = ""
  validation {
    condition     = var.operator_role_arn == "" || can(regex("^arn:aws[a-z-]*:iam::[0-9]{12}:role/", var.operator_role_arn))
    error_message = "operator_role_arn is an IAM role ARN."
  }
}

data "aws_partition" "current" {}

locals {
  partition    = data.aws_partition.current.partition
  github       = var.github_actions != null
  github_infra = local.github && try(var.github_actions.infra, false)
  github_subjects = merge(
    local.github ? {
      logs   = var.github_actions.logs_subjects
      deploy = var.github_actions.deploy_subjects
    } : {},
    local.github_infra ? { infra = var.github_actions.deploy_subjects } : {},
  )

  # The operator keeps the key the module gives whoever runs Terraform (cluster_creator), so naming them replaces
  # nothing.
  cluster_access = merge(
    var.operator_role_arn == "" ? {} : {
      cluster_creator = { role = var.operator_role_arn, key = "admin", policy = "AmazonEKSClusterAdminPolicy" }
    },
    local.github ? {
      github_logs   = { role = aws_iam_role.github["logs"].arn, key = "view", policy = "AmazonEKSViewPolicy" }
      github_deploy = { role = aws_iam_role.github["deploy"].arn, key = "admin", policy = "AmazonEKSClusterAdminPolicy" }
    } : {},
    local.github_infra ? {
      github_infra = { role = aws_iam_role.github["infra"].arn, key = "admin", policy = "AmazonEKSClusterAdminPolicy" }
    } : {},
  )
}

resource "aws_iam_openid_connect_provider" "github" {
  count = local.github && try(var.github_actions.create_provider, false) ? 1 : 0

  url            = "https://token.actions.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
}

data "aws_iam_openid_connect_provider" "github" {
  count = local.github && !try(var.github_actions.create_provider, false) ? 1 : 0

  url = "https://token.actions.githubusercontent.com"
}

data "aws_iam_policy_document" "github_trust" {
  for_each = local.github_subjects

  statement {
    actions = ["sts:AssumeRoleWithWebIdentity"]
    principals {
      type = "Federated"
      identifiers = [one(concat(
        aws_iam_openid_connect_provider.github[*].arn, data.aws_iam_openid_connect_provider.github[*].arn,
      ))]
    }
    condition {
      test     = "StringEquals"
      variable = "token.actions.githubusercontent.com:aud"
      values   = ["sts.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "token.actions.githubusercontent.com:sub"
      values   = each.value
    }
  }
}

resource "aws_iam_role" "github" {
  for_each = local.github_subjects

  name                 = "${var.cluster_name}-github-${each.key}"
  assume_role_policy   = data.aws_iam_policy_document.github_trust[each.key].json
  max_session_duration = each.key == "logs" ? 3600 : 7200
}

# The way to the private Kubernetes API (scripts/eks_tunnel.py): find the bastion and forward a port through it.
data "aws_iam_policy_document" "github_tunnel" {
  statement {
    sid       = "FindBastion"
    actions   = ["ec2:DescribeInstances", "ssm:DescribeInstanceInformation"]
    resources = ["*"] # these actions don't support resource-level permissions
  }
  statement {
    sid       = "TunnelThroughBastion"
    actions   = ["ssm:StartSession"]
    resources = ["arn:${local.partition}:ec2:${var.region}:${local.account_id}:instance/*"]
    condition {
      test     = "StringEquals"
      variable = "ssm:resourceTag/Name"
      values   = ["${var.cluster_name}-bastion"]
    }
    # A request that names no document would open a shell; this makes IAM check the document too.
    condition {
      test     = "BoolIfExists"
      variable = "ssm:SessionDocumentAccessCheck"
      values   = ["true"]
    }
  }
  statement {
    sid       = "PortForwardingOnly"
    actions   = ["ssm:StartSession"]
    resources = ["arn:${local.partition}:ssm:${var.region}::document/AWS-StartPortForwardingSessionToRemoteHost"]
  }
  # Session Manager tags each session with the aws:userid that started it (role-id:session-name for these roles).
  statement {
    sid       = "OwnSessions"
    actions   = ["ssm:TerminateSession", "ssm:ResumeSession", "ssmmessages:OpenDataChannel"]
    resources = ["arn:${local.partition}:ssm:${var.region}:${local.account_id}:session/*"]
    condition {
      test     = "StringEquals"
      variable = "ssm:resourceTag/aws:ssmmessages:session-id"
      values   = ["$${aws:userid}"]
    }
  }
  statement {
    sid       = "ClusterAddress"
    actions   = ["eks:DescribeCluster"]
    resources = ["arn:${local.partition}:eks:${var.region}:${local.account_id}:cluster/${var.cluster_name}"]
  }
}

resource "aws_iam_role_policy" "github_tunnel" {
  for_each = toset(local.github ? ["logs", "deploy"] : [])

  name   = "kubernetes-api"
  role   = aws_iam_role.github[each.key].name
  policy = data.aws_iam_policy_document.github_tunnel.json
}

data "aws_iam_policy_document" "github_deploy" {
  count = local.github ? 1 : 0

  # `terraform output`: read-only, so a deploy can't change what Terraform manages.
  statement {
    sid     = "ReadTerraformState"
    actions = ["s3:ListBucket", "s3:GetObject"]
    resources = [
      "arn:${local.partition}:s3:::${var.github_actions.state_bucket}",
      "arn:${local.partition}:s3:::${var.github_actions.state_bucket}/*",
    ]
  }
  statement {
    sid       = "EcrLogin"
    actions   = ["ecr:GetAuthorizationToken"]
    resources = ["*"]
  }
  statement {
    sid = "MirrorSignedImages"
    actions = [
      "ecr:BatchCheckLayerAvailability", "ecr:BatchGetImage", "ecr:CompleteLayerUpload", "ecr:DescribeImages",
      "ecr:GetDownloadUrlForLayer", "ecr:InitiateLayerUpload", "ecr:PutImage", "ecr:UploadLayerPart",
    ]
    resources = [for r in aws_ecr_repository.this : r.arn]
  }
  # Read only: the GitHub App, signing key and cluster API token exist once a deployment is up (`eks.py up`, by hand).
  statement {
    sid     = "QuarkCloudSecrets"
    actions = ["secretsmanager:GetSecretValue"]
    resources = [
      "arn:${local.partition}:secretsmanager:${var.region}:${local.account_id}:secret:${var.cluster_name}/quark-cloud/*",
    ]
  }
  statement {
    sid       = "QuarkCloudSecretsKeys"
    actions   = ["kms:Decrypt"]
    resources = [aws_kms_key.sealed.arn, aws_kms_key.substrate.arn]
    condition {
      test     = "StringEquals"
      variable = "kms:ViaService"
      values   = ["secretsmanager.${var.region}.amazonaws.com"]
    }
  }
}

resource "aws_iam_role_policy" "github_deploy" {
  count = local.github ? 1 : 0

  name   = "deploy"
  role   = aws_iam_role.github["deploy"].name
  policy = data.aws_iam_policy_document.github_deploy[0].json
}

resource "aws_iam_role_policy_attachment" "github_infra" {
  count = local.github_infra ? 1 : 0

  role       = aws_iam_role.github["infra"].name
  policy_arn = "arn:${local.partition}:iam::aws:policy/AdministratorAccess"
}

output "github_actions_role_arns" {
  value = { for k, r in aws_iam_role.github : k => r.arn }
}
