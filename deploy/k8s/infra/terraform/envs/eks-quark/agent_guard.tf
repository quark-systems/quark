# Agents in this account (allow_own_account_roles): an org admin may add a role in the account Quark Cloud itself runs
# in, so projects can use its services (S3, Bedrock, anything the role allows). Quark protects itself with a guard
# policy that it attaches as a session policy to every such session (services/workspace-gateway aws_roles.go), so
# whatever the role allows, the session can never touch this deployment:
#   - anything tagged Stack = <cluster> (every resource here, through default_tags) and, by name, what tags can't
#     protect (S3 buckets and their objects, the state bucket, KMS keys, secrets, tables, roles);
#   - IAM outside /quark-agents/: no new roles, users or policies elsewhere, and roles and users made under
#     /quark-agents/ must carry this guard as their permissions boundary;
#   - passing roles to services (iam:PassRole): only roles under /quark-agents/, and the roles an org admin listed
#     on the account (Connections, "Roles agents may pass"), which only to CloudFormation and EC2. The gateway hands
#     those to AWS as the session's tags QuarkPassRole0..9; a session can't change its own tags, and a tag that isn't
#     there matches no role, so nothing listed means nothing passed. Quark's own roles stay refused by name and tag;
#   - assuming other roles, AWS Organizations and account settings, and turning off CloudTrail.
# Roles must live under /quark-agents/, carry the tag QuarkAgentRole = true (the gateway's IAM assumes no other role
# here) and require the org's external id (the gateway checks that a wrong one is refused).
locals {
  agent_role_path = "/quark-agents/"
  agent_role_tag  = "QuarkAgentRole"
  agent_guard_arn = "arn:aws:iam::${local.account_id}:policy/quark/${var.cluster_name}-agent-guard"
  # The roles an admin let agents pass, read from the session's tags (workspace-gateway aws_roles.go maxPassRoles).
  pass_role_slots  = [for i in range(10) : "arn:aws:iam::${local.account_id}:role/$${aws:PrincipalTag/QuarkPassRole${i}}"]
  pass_to_services = ["cloudformation.amazonaws.com", "ec2.amazonaws.com"]
  quark_arns = concat(
    [for b in aws_s3_bucket.this : b.arn],
    [for b in aws_s3_bucket.this : "${b.arn}/*"],
    [
      "arn:aws:s3:::quark-tfstate-*", # eks.py state-bucket
      aws_kms_key.sealed.arn,
      aws_kms_key.substrate.arn,
      "arn:aws:secretsmanager:*:${local.account_id}:secret:${var.cluster_name}/*",
      "arn:aws:dynamodb:*:${local.account_id}:table/${var.cluster_name}-*",
      "arn:aws:iam::${local.account_id}:role/${var.cluster_name}-*",
      "arn:aws:iam::${local.account_id}:policy/quark/*",
      "arn:aws:eks:*:${local.account_id}:*/${var.cluster_name}",
      "arn:aws:eks:*:${local.account_id}:*/${var.cluster_name}/*",
      "arn:aws:ecr:*:${local.account_id}:repository/*",
    ],
  )
}

data "aws_iam_policy_document" "agent_guard" {
  # A session policy and a permissions boundary only limit: this lets the role's own policies decide the rest.
  statement {
    sid       = "RoleDecides"
    actions   = ["*"]
    resources = ["*"]
  }
  statement {
    sid       = "NotQuarkTagged"
    effect    = "Deny"
    actions   = ["*"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/Stack"
      values   = [var.cluster_name]
    }
  }
  statement {
    sid       = "NotQuarkByName"
    effect    = "Deny"
    actions   = ["*"]
    resources = local.quark_arns
  }
  statement {
    sid    = "IamOnlyUnderAgentPath"
    effect = "Deny"
    actions = [
      "iam:Add*", "iam:Attach*", "iam:Create*", "iam:Delete*", "iam:Detach*", "iam:Put*",
      "iam:Remove*", "iam:Set*", "iam:Tag*", "iam:Untag*", "iam:Update*", "iam:Upload*",
    ]
    not_resources = [
      "arn:aws:iam::${local.account_id}:role${local.agent_role_path}*",
      "arn:aws:iam::${local.account_id}:user${local.agent_role_path}*",
      "arn:aws:iam::${local.account_id}:policy${local.agent_role_path}*",
      "arn:aws:iam::${local.account_id}:instance-profile${local.agent_role_path}*",
    ]
  }
  statement {
    sid     = "PassOnlyAgentOrListedRoles"
    effect  = "Deny"
    actions = ["iam:PassRole"]
    not_resources = concat([
      "arn:aws:iam::${local.account_id}:role${local.agent_role_path}*",
    ], local.pass_role_slots)
  }
  statement {
    sid       = "ListedRolesOnlyToCloudFormationOrEc2"
    effect    = "Deny"
    actions   = ["iam:PassRole"]
    resources = local.pass_role_slots
    condition {
      test     = "StringNotEquals"
      variable = "iam:PassedToService"
      values   = local.pass_to_services
    }
  }
  statement {
    # NotQuarkTagged and NotQuarkByName already cover these; IAM's own tag key too, whatever an admin listed.
    sid       = "NeverPassQuarkRoles"
    effect    = "Deny"
    actions   = ["iam:PassRole"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "iam:ResourceTag/Stack"
      values   = [var.cluster_name]
    }
  }
  statement {
    sid       = "NewRolesCarryTheGuard"
    effect    = "Deny"
    actions   = ["iam:CreateRole", "iam:CreateUser", "iam:PutRolePermissionsBoundary", "iam:PutUserPermissionsBoundary"]
    resources = ["*"]
    condition {
      test     = "StringNotEquals"
      variable = "iam:PermissionsBoundary"
      values   = [local.agent_guard_arn]
    }
  }
  statement {
    # The guard itself lives under /quark/, which IamOnlyUnderAgentPath already keeps agents out of.
    sid    = "KeepTheGuardOnRoles"
    effect = "Deny"
    actions = [
      "iam:DeleteRolePermissionsBoundary", "iam:DeleteUserPermissionsBoundary",
      "iam:CreateOpenIDConnectProvider", "iam:CreateSAMLProvider",
    ]
    resources = ["*"]
  }
  statement {
    sid       = "NoOtherRolesOrAccountSettings"
    effect    = "Deny"
    actions   = ["sts:AssumeRole", "sts:AssumeRoleWithSAML", "sts:AssumeRoleWithWebIdentity", "organizations:*", "account:*", "sso:*", "cloudtrail:StopLogging", "cloudtrail:DeleteTrail", "cloudtrail:UpdateTrail", "cloudtrail:PutEventSelectors"]
    resources = ["*"]
  }
}

resource "aws_iam_policy" "agent_guard" {
  count       = var.allow_own_account_roles ? 1 : 0
  name        = "${var.cluster_name}-agent-guard"
  path        = "/quark/"
  description = "${var.cluster_name}: limits agents' sessions in this account so they can't reach Quark itself"
  policy      = data.aws_iam_policy_document.agent_guard.json
}

output "agent_guard_policy_arn" {
  description = "The guard on agents' sessions in this account; null unless allow_own_account_roles"
  value       = var.allow_own_account_roles ? aws_iam_policy.agent_guard[0].arn : null
}

output "agent_role_path" {
  value = local.agent_role_path
}

output "agent_role_tag" {
  value = local.agent_role_tag
}
