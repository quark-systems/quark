# Copy outside the repository (your deployment's own config) and pass with -var-file.
region            = "us-west-2"
aws_profile       = "my-profile"
owner             = "platform-team"
platform_hostname = "quark.example.com"

# Tags an account's tag policy requires on new resources, if any.
extra_tags = {
  Environment = "dev"
}

# One warm worker node keeps the first wake fast (0: nothing runs while idle); Karpenter adds nodes up to the cap.
worker_warm_nodes = 1
worker_max_nodes  = 3
