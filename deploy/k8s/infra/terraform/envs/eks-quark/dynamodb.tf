# workspace-gateway's registry (people, Quark Clusters, sealed sign-ins and org agent keys), its request log, and
# the ledger and realtime tables its admin pages and idle controller read. Same shapes as kind's moto tables
# (scripts/kind.py TABLES); here they are real and durable.
locals {
  gateway_tables = {
    users    = { range_key = null, ttl = false }
    requests = { range_key = "sk", ttl = true }
    ledger   = { range_key = "sk", ttl = true }
    realtime = { range_key = null, ttl = true }
  }
}

resource "aws_dynamodb_table" "gateway" {
  for_each     = local.gateway_tables
  name         = "${var.cluster_name}-${each.key}"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "pk"
  range_key    = each.value.range_key

  attribute {
    name = "pk"
    type = "S"
  }
  dynamic "attribute" {
    for_each = each.value.range_key == null ? [] : [each.value.range_key]
    content {
      name = attribute.value
      type = "S"
    }
  }

  ttl {
    enabled        = each.value.ttl
    attribute_name = each.value.ttl ? "ttl" : ""
  }

  point_in_time_recovery { enabled = true }
  deletion_protection_enabled = true
  lifecycle { prevent_destroy = true }
}

output "gateway_tables" {
  value = { for k, t in aws_dynamodb_table.gateway : k => t.name }
}
