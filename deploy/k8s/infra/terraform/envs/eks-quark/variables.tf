variable "region" {
  type = string
}

variable "aws_profile" {
  type    = string
  default = "default"
}

variable "owner" {
  type    = string
  default = "quark"
}

variable "extra_tags" {
  description = "Tags added to every resource, for example the ones an account's tag policy requires on new instances."
  type        = map(string)
  default     = {}
}

variable "hibernate" {
  description = "true removes EKS (control plane, nodes, Pod Identity associations) and the NAT gateway; data stores, KMS, secrets, ECR, RDS and the VPC stay. Set by `just eks-sleep` / `just eks-wake`, not by hand."
  type        = bool
  default     = false
}

variable "cluster_name" {
  type    = string
  default = "eks-quark"
}

variable "kubernetes_version" {
  type    = string
  default = "1.37"
}

variable "vpc_cidr" {
  type    = string
  default = "10.44.0.0/16"
}

variable "system_instance_type" {
  description = "Graviton (arm64) system nodes: Quark Cloud, the gateway, Substrate's control plane, Envoy, Karpenter."
  type        = string
  default     = "m8g.xlarge"
}

variable "worker_instance_types" {
  description = "Instance types Karpenter may launch for gVisor worker nodes (arm64, on demand). One WorkerPool replica fills one node and holds about 19 runtimes."
  type        = list(string)
  default     = ["r8g.4xlarge"]
}

variable "worker_warm_nodes" {
  description = "gVisor worker nodes kept running while idle (the fewest worker-autoscaler keeps): 1 keeps the first wake fast, 0 costs nothing when nobody works."
  type        = number
  default     = 1
}

variable "worker_max_nodes" {
  description = "Most gVisor worker nodes at once (a cost ceiling): worker-autoscaler adds one when a runtime or worker host finds no room, and removes one that has been empty for 10 minutes."
  type        = number
  default     = 3
}

variable "cluster_worker_hosts" {
  description = "General worker hosts each person's runtime may wake (the gateway's CLUSTER_WORKER_HOSTS, 0 to 8). Each is a 24 GiB sandbox; a runtime's core reads the count when it boots fresh."
  type        = number
  default     = 1
  validation {
    condition     = var.cluster_worker_hosts >= 0 && var.cluster_worker_hosts <= 8 && floor(var.cluster_worker_hosts) == var.cluster_worker_hosts
    error_message = "cluster_worker_hosts is a whole number from 0 to 8."
  }
}

variable "cluster_snapshot_every" {
  description = "How often the gateway snapshots each running runtime core (CLUSTER_SNAPSHOT_EVERY, a Go duration such as 4h); 0 turns scheduled snapshots off. A snapshot pauses the core briefly."
  type        = string
  default     = "4h"
  validation {
    condition     = can(regex("^(0|([0-9]+(h|m|s))+)$", var.cluster_snapshot_every))
    error_message = "cluster_snapshot_every is 0 or a duration such as 4h or 90m."
  }
}

variable "worker_disk_gib" {
  description = "Root volume for gVisor workers; holds /var/lib/ate (live durableDirs + node-local snapshots), sized for ~19 actors x (20 GiB live + 20 GiB snapshot) + headroom."
  type        = number
  default     = 800
}

variable "worker_host_disk_gib" {
  description = "An EBS disk (gp3) of this many GiB for each new worker host, which keeps clones, builds and conversations through a crash; 0 keeps them on the node, saved only when the host sleeps. A disk is billed while its host sleeps too, and can't be resized. Puts every gVisor worker node in worker_zone."
  type        = number
  default     = 0
  validation {
    condition     = var.worker_host_disk_gib == 0 || (var.worker_host_disk_gib >= 20 && var.worker_host_disk_gib <= 1000 && floor(var.worker_host_disk_gib) == var.worker_host_disk_gib)
    error_message = "worker_host_disk_gib is 0, or a whole number from 20 to 1000."
  }
}

variable "worker_zone" {
  description = "Availability zone of the gVisor worker nodes with worker_host_disk_gib (empty: the VPC's first). Disks can't move to another zone: don't change it once worker hosts have them."
  type        = string
  default     = ""
}

variable "worker_dirty_bytes" {
  description = "vm.dirty_bytes on gVisor workers: about 1/8 of node RAM (r8g.4xlarge = 128 GiB)."
  type        = number
  default     = 17179869184 # 16 GiB
}

variable "substrate_image_tag" {
  description = "Substrate release whose images are mirrored into ECR (ATE_IMAGE_TAG)."
  type        = string
  default     = "v1.1.0"
}

variable "rds_instance_class" {
  type    = string
  default = "db.t4g.medium"
}

variable "rds_allocated_storage_gib" {
  type    = number
  default = 50
}

variable "substrate_db_name" {
  type    = string
  default = "substrate"
}

variable "substrate_owner_login" {
  description = "LOGIN user created by setup.sql that owns the substrate schema (member of NOLOGIN role substrate_owner)."
  type        = string
  default     = "substrate_owner_login"
}

variable "substrate_readwrite_login" {
  description = "LOGIN user created by setup.sql for runtime read/write (member of NOLOGIN role substrate_readwrite)."
  type        = string
  default     = "substrate_readwrite_login"
}

variable "quark_cloud_db_name" {
  description = "Quark Cloud's database, in the same RDS instance as Substrate's."
  type        = string
  default     = "quark_cloud"
}

variable "quark_cloud_db_login" {
  type    = string
  default = "quark_cloud"
}

variable "substrate_db_secret_version" {
  description = "Bump to regenerate the DB passwords / rewrite the secrets (e.g. after the RDS endpoint changes). Write-only secret values are only sent when this changes."
  type        = number
  default     = 1
}

variable "platform_hostname" {
  description = "Where people reach Quark Cloud and their runtimes. Terraform creates a Route 53 zone for it; delegate it from the parent domain's DNS with the zone's NS records (output route53_name_servers)."
  type        = string
}

variable "waf_rate_limit" {
  description = "Requests per 5 minutes one IP may send before WAF blocks it."
  type        = number
  default     = 3000
}

variable "agents_default_aws_region" {
  description = "AWS region a Project's agents default to in org accounts other than this one (empty: var.region). In this account they default to var.region; a Project may choose another. Read by scripts/eks.py."
  type        = string
  default     = ""
  validation {
    condition     = var.agents_default_aws_region == "" || can(regex("^[a-z]{2}(-[a-z]+)+-[0-9]{1,2}$", var.agents_default_aws_region))
    error_message = "agents_default_aws_region is an AWS region code, such as us-east-1."
  }
}

variable "quark_cloud_sign_in" {
  description = "Who may sign in to Quark Cloud at first start: open (any GitHub account) or allowlist (quark_cloud_admins, the people they add, and pending org invitations). After that its admins change the rule on the console's Access page; this only seeds it. Read by scripts/eks.py."
  type        = string
  default     = "open"
  validation {
    condition     = contains(["open", "allowlist"], var.quark_cloud_sign_in)
    error_message = "quark_cloud_sign_in is open or allowlist."
  }
}

variable "quark_cloud_admins" {
  description = "Deployment admins: comma-separated numeric GitHub user ids (https://api.github.com/users/LOGIN .id). They always may sign in and manage the sign-in allowlist. Read by scripts/eks.py."
  type        = string
  default     = ""
  validation {
    condition     = can(regex("^[0-9, ]*$", var.quark_cloud_admins))
    error_message = "quark_cloud_admins is a comma-separated list of numeric GitHub user ids."
  }
}

variable "allow_own_account_roles" {
  description = "Let org admins add roles under /quark-agents/ in this account, guarded by agent_guard.tf"
  type        = bool
  default     = false
}
