# Copy outside the repository (your deployment's own config) and pass with -var-file.
region            = "us-west-2"
aws_profile       = "my-profile"
owner             = "platform-team"
platform_hostname = "quark.example.com"

# Tags an account's tag policy requires on new resources, if any.
extra_tags = {
  Environment = "dev"
}

# One warm worker node keeps the first wake fast (0: nothing runs while idle); more are added up to the cap as
# runtimes and worker hosts need room, and removed once empty.
worker_warm_nodes = 1
worker_max_nodes  = 3
# cluster_worker_hosts = 1 # general worker hosts per runtime (0-8); a runtime core reads it on a fresh boot
# worker_host_disk_gib = 100 # an EBS disk per worker host, so that its files outlive a crash; workers then share one zone
# cluster_snapshot_every = "4h" # scheduled snapshots of running runtime cores; "0" turns them off

# AWS region agents default to in other orgs' accounts (empty: region). Projects may choose another.
# agents_default_aws_region = "us-east-1"

# Who may sign in to Quark Cloud. allowlist: the admins below (numeric GitHub ids, from
# https://api.github.com/users/LOGIN), the people they add on the console's Sign-in page, and pending invitees.
# quark_cloud_sign_in = "allowlist"
# quark_cloud_admins  = "1234567"

# Operating the deployment from GitHub Actions in your private deployment repo (github_actions.tf, README.md). Name the
# people's own role first, so that an apply from GitHub doesn't take their access to the cluster away.
# operator_role_arn = "arn:aws:iam::111122223333:role/aws-reserved/sso.amazonaws.com/AWSReservedSSO_Admin_0123456789abcdef"
# github_actions = {
#   logs_subjects   = ["repo:my-org/quark-deploy:ref:refs/heads/main"]
#   deploy_subjects = ["repo:my-org/quark-deploy:environment:production"]
#   state_bucket    = "my-terraform-state"
#   # create_provider = true # the account has no token.actions.githubusercontent.com identity provider yet
#   # infra           = true # also a role that applies Terraform: an administrator of the account
# }
