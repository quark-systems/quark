# Who may assume the GitHub Actions roles, and what each may do (github_actions.tf). Mocked: no AWS access.
mock_provider "aws" {
  override_during = plan

  mock_data "aws_availability_zones" {
    defaults = { names = ["us-west-2a", "us-west-2b", "us-west-2c"] }
  }
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_iam_openid_connect_provider" {
    defaults = { arn = "arn:aws:iam::123456789012:oidc-provider/token.actions.githubusercontent.com" }
  }
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
  }
  mock_data "aws_lbs" {
    defaults = { arns = [] }
  }
  mock_resource "aws_acm_certificate" {
    defaults = { domain_validation_options = [] }
  }
  mock_resource "aws_db_instance" {
    defaults = { master_user_secret = [{ secret_arn = "arn:aws:secretsmanager:us-west-2:123456789012:secret:rds" }] }
  }
}

mock_provider "aws" {
  alias           = "us_east_1"
  override_during = plan
}

override_module {
  target = module.vpc
  outputs = {
    vpc_id                  = "vpc-1234567890abcdef0"
    vpc_cidr_block          = "10.44.0.0/16"
    private_subnets         = ["subnet-1234567890abcdef0", "subnet-1234567890abcdef1", "subnet-1234567890abcdef2"]
    private_route_table_ids = []
  }
}

override_module {
  target = module.eks
  outputs = {
    cluster_name           = "eks-quark"
    node_security_group_id = "sg-1234567890abcdef0"
  }
}

override_module {
  target = module.karpenter
}

override_module {
  target = module.ebs_csi_pod_identity
}

override_module {
  target = module.aws_lb_controller_pod_identity
}

variables {
  region            = "us-west-2"
  platform_hostname = "quark.example.com"
  github_actions = {
    logs_subjects   = ["repo:example/deploy:ref:refs/heads/main"]
    deploy_subjects = ["repo:example/deploy:environment:production"]
    state_bucket    = "example-tfstate"
  }
}

run "off_by_default" {
  command = plan
  variables {
    github_actions = null
  }
  assert {
    condition     = length(aws_iam_role.github) == 0 && length(aws_iam_openid_connect_provider.github) == 0 && length(local.cluster_access) == 0
    error_message = "Without github_actions there must be no roles, OIDC provider or cluster access."
  }
}

run "each_role_trusts_only_its_own_subjects" {
  command = plan
  variables {
    github_actions = {
      logs_subjects   = ["repo:example/deploy:ref:refs/heads/main"]
      deploy_subjects = ["repo:example/deploy:environment:production"]
      state_bucket    = "example-tfstate"
      infra           = true
    }
  }
  assert {
    condition = {
      for role, doc in data.aws_iam_policy_document.github_trust :
      role => [for s in doc.statement : { actions = s.actions, conditions = { for c in s.condition : c.variable => "${c.test} ${join(",", c.values)}" } }]
      } == {
      for role, subject in {
        logs   = "repo:example/deploy:ref:refs/heads/main"
        deploy = "repo:example/deploy:environment:production"
        infra  = "repo:example/deploy:environment:production"
        } : role => [{
          actions = toset(["sts:AssumeRoleWithWebIdentity"])
          conditions = {
            "token.actions.githubusercontent.com:aud" = "StringEquals sts.amazonaws.com"
            "token.actions.githubusercontent.com:sub" = "StringEquals ${subject}"
          }
      }]
    }
    error_message = "A role must accept only the sts.amazonaws.com audience and exactly its own subjects."
  }
}

run "wildcard_subject_is_refused" {
  command = plan
  variables {
    github_actions = {
      logs_subjects   = ["repo:example/deploy:ref:refs/heads/main"]
      deploy_subjects = ["repo:example/deploy:*"]
      state_bucket    = "example-tfstate"
    }
  }
  expect_failures = [var.github_actions]
}

run "single_character_wildcard_is_refused" {
  command = plan
  variables {
    github_actions = {
      logs_subjects   = ["repo:example/deploy:ref:refs/heads/mai?"]
      deploy_subjects = ["repo:example/deploy:environment:production"]
      state_bucket    = "example-tfstate"
    }
  }
  expect_failures = [var.github_actions]
}

run "role_without_a_subject_is_refused" {
  command = plan
  variables {
    github_actions = {
      logs_subjects   = ["repo:example/deploy:ref:refs/heads/main"]
      deploy_subjects = []
      state_bucket    = "example-tfstate"
    }
  }
  expect_failures = [var.github_actions]
}

run "tunnel_reaches_only_the_bastion_by_port_forwarding" {
  command = plan
  assert {
    condition = [
      for s in data.aws_iam_policy_document.github_tunnel.statement : s.resources if contains(s.actions, "ssm:StartSession")
      ] == [
      toset(["arn:aws:ec2:us-west-2:123456789012:instance/*"]),
      toset(["arn:aws:ssm:us-west-2::document/AWS-StartPortForwardingSessionToRemoteHost"]),
    ]
    error_message = "Sessions may start only on instances of this account and with the port-forwarding document (no shell)."
  }
  assert {
    condition = {
      for c in one([for s in data.aws_iam_policy_document.github_tunnel.statement : s if s.sid == "TunnelThroughBastion"]).condition :
      c.variable => "${c.test} ${join(",", c.values)}"
      } == {
      "ssm:resourceTag/Name"           = "StringEquals eks-quark-bastion"
      "ssm:SessionDocumentAccessCheck" = "BoolIfExists true"
    }
    error_message = "Only the bastion may be reached, and IAM must check the session document."
  }
}

run "sessions_belong_to_whoever_started_them" {
  command = plan
  assert {
    condition = [
      for s in data.aws_iam_policy_document.github_tunnel.statement :
      [for c in s.condition : "${c.test} ${c.variable} ${join(",", c.values)}"]
      if length(setintersection(s.actions, ["ssm:TerminateSession", "ssm:ResumeSession", "ssmmessages:OpenDataChannel"])) > 0
    ] == [["StringEquals ssm:resourceTag/aws:ssmmessages:session-id $${aws:userid}"]]
    error_message = "A role may end, resume or open only sessions tagged with its own aws:userid."
  }
}

run "logs_can_only_view" {
  command = plan
  assert {
    condition     = local.cluster_access["github_logs"].policy == "AmazonEKSViewPolicy" && local.cluster_access["github_deploy"].policy == "AmazonEKSClusterAdminPolicy"
    error_message = "The logs role must have only view access to the cluster."
  }
  assert {
    condition     = aws_iam_role_policy.github_deploy[0].role == aws_iam_role.github["deploy"].name && keys(aws_iam_role_policy.github_tunnel) == ["deploy", "logs"]
    error_message = "The release permissions belong to the deploy role alone."
  }
}

run "deploy_cannot_change_state_or_read_other_secrets" {
  command = plan
  assert {
    condition = {
      for s in data.aws_iam_policy_document.github_deploy[0].statement : s.sid => s.actions if s.sid != "MirrorSignedImages"
      } == {
      ReadTerraformState    = toset(["s3:ListBucket", "s3:GetObject"])
      EcrLogin              = toset(["ecr:GetAuthorizationToken"])
      QuarkCloudSecrets     = toset(["secretsmanager:GetSecretValue"])
      QuarkCloudSecretsKeys = toset(["kms:Decrypt"])
    }
    error_message = "Outside ECR, the deploy role may only read."
  }
  assert {
    condition = {
      for s in data.aws_iam_policy_document.github_deploy[0].statement : s.sid => s.resources
      if contains(["ReadTerraformState", "QuarkCloudSecrets"], s.sid)
      } == {
      ReadTerraformState = toset(["arn:aws:s3:::example-tfstate", "arn:aws:s3:::example-tfstate/*"])
      QuarkCloudSecrets  = toset(["arn:aws:secretsmanager:us-west-2:123456789012:secret:eks-quark/quark-cloud/*"])
    }
    error_message = "The deploy role may read only this deployment's state bucket and Quark Cloud's secrets."
  }
  assert {
    condition = [
      for c in one([for s in data.aws_iam_policy_document.github_deploy[0].statement : s if s.sid == "QuarkCloudSecretsKeys"]).condition :
      "${c.test} ${c.variable} ${join(",", c.values)}"
    ] == ["StringEquals kms:ViaService secretsmanager.us-west-2.amazonaws.com"]
    error_message = "The deploy role may use the keys only through Secrets Manager."
  }
}

run "account_admin_only_when_asked_for" {
  command = plan
  assert {
    condition     = keys(aws_iam_role.github) == ["deploy", "logs"] && length(aws_iam_role_policy_attachment.github_infra) == 0
    error_message = "Without infra = true no role may administer the account."
  }
}

run "infra_is_the_only_account_admin" {
  command = plan
  variables {
    github_actions = {
      logs_subjects   = ["repo:example/deploy:ref:refs/heads/main"]
      deploy_subjects = ["repo:example/deploy:environment:production"]
      state_bucket    = "example-tfstate"
      infra           = true
    }
  }
  assert {
    condition     = aws_iam_role_policy_attachment.github_infra[0].role == "eks-quark-github-infra" && aws_iam_role_policy_attachment.github_infra[0].policy_arn == "arn:aws:iam::aws:policy/AdministratorAccess"
    error_message = "Only the infra role may administer the account."
  }
  assert {
    condition     = local.cluster_access["github_infra"].policy == "AmazonEKSClusterAdminPolicy" && local.cluster_access["github_logs"].policy == "AmazonEKSViewPolicy"
    error_message = "eks.py up runs as the infra role, so it must administer the cluster too."
  }
}

run "operator_keeps_cluster_admin" {
  command = plan
  variables {
    operator_role_arn = "arn:aws:iam::123456789012:role/operator"
  }
  assert {
    condition     = local.cluster_access["cluster_creator"] == { role = "arn:aws:iam::123456789012:role/operator", key = "admin", policy = "AmazonEKSClusterAdminPolicy" }
    error_message = "The named operator must stay the cluster's admin whoever runs Terraform."
  }
}
