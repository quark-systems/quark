locals {
  # One repo per released image (k8s/substrate/README.md §5); ate-setup pulls <repo>/<name>:<tag>.
  substrate_images = [
    "ate-idp-server", "ateapi", "atecontroller", "atelet", "atenet", "ateworker-gvisor",
    "ateworker-microvm", "kubernetes-secrets", "objectstore-plugin", "podcertcontroller", "envoy-dataplane",
  ]

  ecr_repos = toset(concat(
    [for n in local.substrate_images : "substrate/${n}"],
    ["workspace/base"], # the Quark Cluster core image (Quark built from this checkout)
    [for n in ["workspace-gateway", "github-credential-provider"] : "platform/${n}"],
    ["quark-cloud/quark-control"],
  ))
}

# All IMMUTABLE, including substrate/*: the mirror is a one-shot `crane copy` per tag and ate-setup pins by digest,
# so immutability protects the pin. The mirror script must skip tags that already exist (compare digests) instead of re-pushing.
resource "aws_ecr_repository" "this" {
  for_each             = local.ecr_repos
  name                 = each.key
  image_tag_mutability = "IMMUTABLE"

  image_scanning_configuration { scan_on_push = true }

  # Pinned digests (template-base.yaml, Substrate mirror) must survive; a rebuild would not reproduce them.
  lifecycle { prevent_destroy = true }
}

# Keep the newest 90 images per repo; use tag-prefix rules if substrate/* tags churn faster than 90 pushes.
resource "aws_ecr_lifecycle_policy" "this" {
  for_each   = aws_ecr_repository.this
  repository = each.value.name
  policy = jsonencode({
    rules = [{
      rulePriority = 1
      description  = "Keep the last 90 images"
      selection    = { tagStatus = "any", countType = "imageCountMoreThan", countNumber = 90 }
      action       = { type = "expire" }
    }]
  })
}

