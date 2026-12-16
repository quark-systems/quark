terraform {
  required_version = ">= 1.11" # write-only attributes (secret_string_wo) need 1.11

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.73"
    }
    # ephemeral "random_password" (3.7+): DB passwords never enter state or plan files.
    random = {
      source  = "hashicorp/random"
      version = "~> 3.7"
    }
  }

  # Partial backend: bucket, key, region and profile come from the instance's backend config file
  # (`terraform init -backend-config=<instance>/backend.hcl`, see README.md). S3 native locking.
  backend "s3" {
    encrypt      = true
    use_lockfile = true
  }
}

locals {
  # extra_tags carries whatever the account's tag policy requires (for example Environment and Service).
  tags = merge({
    Project   = "quark"
    Owner     = var.owner
    ManagedBy = "terraform"
    Stack     = var.cluster_name
  }, var.extra_tags)
}

provider "aws" {
  region  = var.region
  profile = var.aws_profile

  default_tags { tags = local.tags }
}

# CloudFront takes its certificate and its WAF web ACL from us-east-1 only.
provider "aws" {
  alias   = "us_east_1"
  region  = "us-east-1"
  profile = var.aws_profile

  default_tags { tags = local.tags }
}
