-- Roles agents may pass to AWS services with an account (iam:PassRole), in
-- Quark Cluster's own AWS account: its edge's guard refuses passing any other
-- role there (deploy/k8s/infra/terraform/envs/eks-quark/agent_guard.tf). Full
-- role ARNs in the account's own AWS account; at most 10. Elsewhere the role's
-- own policies decide and this stays empty.
ALTER TABLE cloud_accounts ADD COLUMN pass_roles TEXT[] NOT NULL DEFAULT '{}';
