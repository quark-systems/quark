# AWS access for workspace-gateway and github-credential-provider (agent-system), through EKS Pod Identity.
#
# Sign-ins are sealed at the edge: the gateway seals each person's agent sign-ins, each org's agent keys and each
# Quark Cluster's secrets key with the KMS key below, under its own encryption-context purpose, and stores the
# ciphertext in the users table. The credential provider decrypts only the agent keys, for atenet-egress to inject.
# Runtimes never see a key and hold no AWS credentials.
locals {
  agent_namespace = "agent-system"
  # Encryption-context purposes (services/workspace-gateway: clusters.go, org_agents.go, person_agents.go,
  # person_github.go, person_chatgpt.go, person_kiro_sso.go, project_secrets.go).
  cluster_secrets_purpose = "cluster-secrets-key"
  org_agent_purpose       = "org-agent-key"
  person_agent_purpose    = "person-agent-key"
  github_token_purpose    = "github-user-token"
  chatgpt_token_purpose   = "chatgpt-token"
  kiro_sso_token_purpose  = "kiro-sso-token"
  project_secret_purpose  = "project-secret"
}

# Dedicated key so only these two roles (and the account admins) can ever decrypt sealed keys.
resource "aws_kms_key" "sealed" {
  description             = "${var.cluster_name}: sign-ins, agent keys and Cluster secrets sealed by workspace-gateway"
  enable_key_rotation     = true
  deletion_window_in_days = 30

  # Losing this key makes every sealed sign-in and agent key unreadable.
  lifecycle { prevent_destroy = true }
}

resource "aws_kms_alias" "sealed" {
  name          = "alias/${var.cluster_name}-sealed"
  target_key_id = aws_kms_key.sealed.key_id
}

resource "aws_iam_role" "agent" {
  for_each           = toset(["workspace-gateway", "github-credential-provider"])
  name               = "${var.cluster_name}-${each.key}"
  assume_role_policy = data.aws_iam_policy_document.pod_identity_trust.json
}

resource "aws_eks_pod_identity_association" "agent" {
  for_each        = { for k, r in aws_iam_role.agent : k => r if !var.hibernate }
  cluster_name    = module.eks[0].cluster_name
  namespace       = local.agent_namespace
  service_account = each.key
  role_arn        = each.value.arn
}

data "aws_iam_policy_document" "gateway" {
  statement {
    sid = "Registry"
    actions = [
      "dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:UpdateItem", "dynamodb:DeleteItem",
      "dynamodb:ConditionCheckItem", "dynamodb:Scan", "dynamodb:Query", "dynamodb:BatchGetItem",
    ]
    resources = [for t in aws_dynamodb_table.gateway : t.arn]
  }
  statement {
    sid       = "Transactions" # registry.go; item-level actions above still apply to each item
    actions   = ["dynamodb:TransactWriteItems"]
    resources = ["*"]
  }
  statement {
    sid       = "SealAndUnseal"
    actions   = ["kms:Encrypt", "kms:Decrypt"]
    resources = [aws_kms_key.sealed.arn]
    condition {
      test     = "StringEquals"
      variable = "kms:EncryptionContext:purpose"
      values   = [local.cluster_secrets_purpose, local.org_agent_purpose, local.person_agent_purpose, local.github_token_purpose, local.chatgpt_token_purpose, local.kiro_sso_token_purpose, local.project_secret_purpose]
    }
  }
  # Orgs' AWS accounts (aws_roles.go): an org's role in its own account trusts this role with the external id Quark
  # Cloud keeps for it (quark-org_...). In this account, only roles under /quark-agents/ and only with
  # allow_own_account_roles (agent_guard.tf); the gateway adds the guard to each such session.
  statement {
    sid = "AssumeOrgRoles"
    # sts:TagSession too: Pod Identity sessions carry transitive session tags, which every AssumeRole passes on.
    actions   = ["sts:AssumeRole", "sts:TagSession"]
    resources = ["arn:aws:iam::*:role/*"]
    condition {
      test     = "StringLikeIfExists"
      variable = "sts:ExternalId"
      values   = ["quark-org_*"]
    }
  }
  # In this account, only roles an admin tagged as agent roles (and none without allow_own_account_roles): never
  # Quark's own roles, nor any other role that trusts the account.
  statement {
    sid       = "InThisAccountOnlyAgentRoles"
    effect    = "Deny"
    actions   = ["sts:AssumeRole", "sts:TagSession"]
    resources = ["arn:aws:iam::${local.account_id}:role/*"]
    dynamic "condition" {
      for_each = var.allow_own_account_roles ? [1] : []
      content {
        test     = "StringNotEquals"
        variable = "aws:ResourceTag/${local.agent_role_tag}"
        values   = ["true"]
      }
    }
  }
}

data "aws_iam_policy_document" "provider" {
  statement {
    sid       = "ReadSealedKeys"
    actions   = ["dynamodb:GetItem"]
    resources = [aws_dynamodb_table.gateway["users"].arn]
  }
  statement {
    sid       = "UnsealAgentKeys" # decrypt only: the gateway writes them
    actions   = ["kms:Decrypt"]
    resources = [aws_kms_key.sealed.arn]
    condition {
      test     = "StringEquals"
      variable = "kms:EncryptionContext:purpose"
      # Projects' custom secrets too: served only to a worker host pinned to the project (provider cluster.go).
      values   = [local.org_agent_purpose, local.person_agent_purpose, local.project_secret_purpose]
    }
  }
  # People's GitHub, ChatGPT and Kiro sign-ins (person_github.go, person_chatgpt.go, person_kiro_sso.go): the provider refreshes them, so it
  # writes back the new pair.
  statement {
    sid       = "RefreshGitHubSignIns"
    actions   = ["dynamodb:UpdateItem"]
    resources = [aws_dynamodb_table.gateway["users"].arn]
  }
  statement {
    sid       = "SealGitHubSignIns"
    actions   = ["kms:Encrypt", "kms:Decrypt"]
    resources = [aws_kms_key.sealed.arn]
    condition {
      test     = "StringEquals"
      variable = "kms:EncryptionContext:purpose"
      values   = [local.github_token_purpose, local.chatgpt_token_purpose, local.kiro_sso_token_purpose]
    }
  }
}

resource "aws_iam_role_policy" "agent" {
  for_each = {
    "workspace-gateway"          = data.aws_iam_policy_document.gateway.json
    "github-credential-provider" = data.aws_iam_policy_document.provider.json
  }
  name   = "sealed-keys"
  role   = aws_iam_role.agent[each.key].name
  policy = each.value
}

output "sealed_kms_key_arn" {
  value = aws_kms_key.sealed.arn
}

# The principal an org's AWS role trusts (Quark Cloud's QUARK_CONTROL_AWS_PRINCIPAL).
output "org_roles_principal_arn" {
  value = aws_iam_role.agent["workspace-gateway"].arn
}
