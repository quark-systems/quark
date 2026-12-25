# Karpenter: gVisor worker nodes follow demand. Terraform makes its IAM (controller role through Pod Identity, node
# role and instance profile, access entry) and the interruption queue; `just eks-karpenter` installs the chart and
# k8s/eks/karpenter.yaml (EC2NodeClass and NodePool). Goes with the cluster on sleep.
module "karpenter" {
  source  = "terraform-aws-modules/eks/aws//modules/karpenter"
  version = "~> 21.29"
  count   = var.hibernate ? 0 : 1

  cluster_name = module.eks[0].cluster_name

  # The chart's ServiceAccount in kube-system.
  namespace                       = "kube-system"
  service_account                 = "karpenter"
  create_pod_identity_association = true

  node_iam_role_use_name_prefix = false
  node_iam_role_name            = "${var.cluster_name}-karpenter-node"
  node_iam_role_additional_policies = {
    # Session Manager on worker nodes, the same way operators reach the bastion; no SSH keys.
    ssm = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
  }
}

output "karpenter_queue_name" {
  value = one(module.karpenter[*].queue_name)
}

output "karpenter_node_role_name" {
  value = one(module.karpenter[*].node_iam_role_name)
}

output "worker_instance_types" {
  value = var.worker_instance_types
}

output "worker_warm_nodes" {
  value = var.worker_warm_nodes
}

output "worker_max_nodes" {
  value = var.worker_max_nodes
}

output "cluster_worker_hosts" {
  value = var.cluster_worker_hosts
}

output "cluster_snapshot_every" {
  value = var.cluster_snapshot_every
}

output "worker_disk_gib" {
  value = var.worker_disk_gib
}

output "worker_dirty_bytes" {
  value = var.worker_dirty_bytes
}
