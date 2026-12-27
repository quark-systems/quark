# EBS disks for worker hosts (k8s/platform/actor-disks, worker_host_disk_gib): made, attached and deleted by actor-disks'
# own EBS CSI driver, under a role that reaches only this cluster's disks. The driver tags each with quark.dev/cluster.
locals {
  actor_disks = var.worker_host_disk_gib > 0
  # A disk can't leave its zone, so with disks every gVisor worker node is in one.
  worker_zone = var.worker_zone != "" ? var.worker_zone : local.azs[0]
  ec2_arn     = "arn:aws:ec2:${var.region}:${local.account_id}"
}

data "aws_iam_policy_document" "actor_disks" {
  statement {
    sid = "Look"
    actions = [
      "ec2:DescribeAvailabilityZones", "ec2:DescribeInstances", "ec2:DescribeInstanceTypes", "ec2:DescribeTags",
      "ec2:DescribeVolumes", "ec2:DescribeVolumesModifications", "ec2:DescribeVolumeStatus",
    ]
    resources = ["*"] # these take no resource
  }
  statement {
    sid       = "MakeTagged"
    actions   = ["ec2:CreateVolume"]
    resources = ["${local.ec2_arn}:volume/*"]
    condition {
      test     = "StringEquals"
      variable = "aws:RequestTag/quark.dev/cluster"
      values   = [var.cluster_name]
    }
  }
  statement {
    sid       = "TagWhenMade"
    actions   = ["ec2:CreateTags"]
    resources = ["${local.ec2_arn}:volume/*"]
    condition {
      test     = "StringEquals"
      variable = "ec2:CreateAction"
      values   = ["CreateVolume"]
    }
  }
  # Only the mark of a deleted actor's disk, kept a while before it goes (disks_trash.go).
  statement {
    sid       = "MarkDeleted"
    actions   = ["ec2:CreateTags"]
    resources = ["${local.ec2_arn}:volume/*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/quark.dev/cluster"
      values   = [var.cluster_name]
    }
    condition {
      test     = "ForAllValues:StringEquals"
      variable = "aws:TagKeys"
      values   = ["quark.dev/deleted-at"]
    }
  }
  statement {
    sid       = "UseOwn"
    actions   = ["ec2:AttachVolume", "ec2:DetachVolume", "ec2:DeleteVolume"]
    resources = ["${local.ec2_arn}:volume/*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/quark.dev/cluster"
      values   = [var.cluster_name]
    }
  }
  # The other side of an attachment: this cluster's Karpenter nodes.
  statement {
    sid       = "AttachToWorkers"
    actions   = ["ec2:AttachVolume", "ec2:DetachVolume"]
    resources = ["${local.ec2_arn}:instance/*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/kubernetes.io/cluster/${var.cluster_name}"
      values   = ["owned"]
    }
  }
}

resource "aws_iam_role" "actor_disks" {
  count              = local.actor_disks ? 1 : 0
  name               = "${var.cluster_name}-actor-disks"
  assume_role_policy = data.aws_iam_policy_document.pod_identity_trust.json
}

resource "aws_iam_role_policy" "actor_disks" {
  count  = local.actor_disks ? 1 : 0
  name   = "disks"
  role   = aws_iam_role.actor_disks[0].name
  policy = data.aws_iam_policy_document.actor_disks.json
}

resource "aws_eks_pod_identity_association" "actor_disks" {
  count           = local.actor_disks && !var.hibernate ? 1 : 0
  cluster_name    = module.eks[0].cluster_name
  namespace       = local.agent_namespace
  service_account = "actor-disks"
  role_arn        = aws_iam_role.actor_disks[0].arn
}

output "worker_host_disk_gib" {
  value = var.worker_host_disk_gib
}

output "worker_zone" {
  value = local.actor_disks ? local.worker_zone : ""
}
