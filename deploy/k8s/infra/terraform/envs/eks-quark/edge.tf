# The public edge: Route 53 zone for platform_hostname, ACM certificates, CloudFront with WAF in front of the NLB that
# the AWS LB controller makes for Envoy Gateway (k8s/eks/edge.yaml).
#
#   browser -> CloudFront (ACM us-east-1, WAF) -> origin.<host> = NLB :443 (ACM, only CloudFront's prefix list may
#   connect) -> Envoy -> workspace-gateway's cluster listener (/dp/<id>/ to runtimes, everything else to Quark Cloud)
#
# The zone is new and empty: delegate platform_hostname to it from the parent domain's DNS with the NS records in
# output route53_name_servers. The ACM validations wait until that delegation resolves.

module "aws_lb_controller_pod_identity" {
  source  = "terraform-aws-modules/eks-pod-identity/aws"
  version = "~> 2.11"

  name                            = "${var.cluster_name}-aws-lb-controller"
  attach_aws_lb_controller_policy = true

  # Empty while hibernated: the association goes with the cluster, the role stays.
  associations = var.hibernate ? {} : {
    this = {
      cluster_name    = module.eks[0].cluster_name
      namespace       = "kube-system"
      service_account = "aws-load-balancer-controller"
    }
  }
}

resource "aws_route53_zone" "platform" {
  name = var.platform_hostname
}

locals {
  origin_hostname = "origin.${var.platform_hostname}"
  cert_names      = [var.platform_hostname, "*.${var.platform_hostname}"]
}

# Two certificates for the same names: the NLB's (this region) and CloudFront's (us-east-1). One set of DNS records
# validates both, since ACM gives the same record for the same name in every region.
resource "aws_acm_certificate" "edge" {
  domain_name               = var.platform_hostname
  subject_alternative_names = ["*.${var.platform_hostname}"]
  validation_method         = "DNS"
  lifecycle { create_before_destroy = true }
}

resource "aws_acm_certificate" "cloudfront" {
  provider                  = aws.us_east_1
  domain_name               = var.platform_hostname
  subject_alternative_names = ["*.${var.platform_hostname}"]
  validation_method         = "DNS"
  lifecycle { create_before_destroy = true }
}

resource "aws_route53_record" "acm_validation" {
  for_each = { for o in aws_acm_certificate.edge.domain_validation_options : o.domain_name => o }

  zone_id         = aws_route53_zone.platform.zone_id
  name            = each.value.resource_record_name
  type            = each.value.resource_record_type
  records         = [each.value.resource_record_value]
  ttl             = 300
  allow_overwrite = true # the apex and the wildcard share one record
}

resource "aws_acm_certificate_validation" "edge" {
  certificate_arn         = aws_acm_certificate.edge.arn
  validation_record_fqdns = [for r in aws_route53_record.acm_validation : r.fqdn]
}

resource "aws_acm_certificate_validation" "cloudfront" {
  provider                = aws.us_east_1
  certificate_arn         = aws_acm_certificate.cloudfront.arn
  validation_record_fqdns = [for r in aws_route53_record.acm_validation : r.fqdn]
}

# The NLB's frontend security group (k8s/eks/edge.yaml names it): HTTPS from CloudFront's origin-facing addresses only,
# so nobody reaches the edge without passing WAF.
data "aws_ec2_managed_prefix_list" "cloudfront" {
  name = "com.amazonaws.global.cloudfront.origin-facing"
}

resource "aws_security_group" "edge_nlb" {
  name_prefix = "${var.cluster_name}-edge-nlb-"
  description = "Edge NLB: HTTPS from CloudFront only"
  vpc_id      = module.vpc.vpc_id
  lifecycle { create_before_destroy = true }
}

resource "aws_vpc_security_group_ingress_rule" "edge_from_cloudfront" {
  security_group_id = aws_security_group.edge_nlb.id
  prefix_list_id    = data.aws_ec2_managed_prefix_list.cloudfront.id
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
  description       = "CloudFront origin-facing"
}

resource "aws_vpc_security_group_egress_rule" "edge_to_vpc" {
  security_group_id = aws_security_group.edge_nlb.id
  cidr_ipv4         = var.vpc_cidr
  ip_protocol       = "tcp"
  from_port         = 0
  to_port           = 65535
  description       = "To Envoy pods (ip targets)"
}

# The NLB belongs to the AWS LB controller and is tagged by k8s/eks/edge.yaml. On a fresh build it doesn't exist
# until `just eks-edge`, so the origin record and the distribution wait; run `just eks-tf-apply` again afterwards.
data "aws_lbs" "edge" {
  tags = { "quark/edge" = var.cluster_name }
}

data "aws_lb" "edge" {
  count = length(data.aws_lbs.edge.arns)
  arn   = one(data.aws_lbs.edge.arns)
}

locals {
  edge_ready = !var.hibernate && length(data.aws_lb.edge) > 0
}

resource "aws_route53_record" "origin" {
  count   = local.edge_ready ? 1 : 0
  zone_id = aws_route53_zone.platform.zone_id
  name    = local.origin_hostname
  type    = "CNAME"
  records = [data.aws_lb.edge[0].dns_name]
  ttl     = 300
}

# No request samples: WAF would keep whole requests for three hours, Authorization and Cookie headers and invitation
# links included. The metrics still show which rule blocked how much.
resource "aws_wafv2_web_acl" "edge" {
  provider    = aws.us_east_1
  name        = "${var.cluster_name}-edge"
  description = "Quark edge: AWS managed common rules, known bad inputs, per-IP rate limit"
  scope       = "CLOUDFRONT"

  default_action {
    allow {}
  }

  rule {
    name     = "rate-limit"
    priority = 0
    action {
      block {}
    }
    statement {
      rate_based_statement {
        limit              = var.waf_rate_limit
        aggregate_key_type = "IP"
      }
    }
    visibility_config {
      cloudwatch_metrics_enabled = true
      metric_name                = "rate-limit"
      sampled_requests_enabled   = false
    }
  }

  rule {
    name     = "common"
    priority = 1
    override_action {
      none {}
    }
    statement {
      managed_rule_group_statement {
        vendor_name = "AWS"
        name        = "AWSManagedRulesCommonRuleSet"
        # Agents' API calls, pasted logs and large uploads have big bodies; the rest of the set stays on.
        rule_action_override {
          name = "SizeRestrictions_BODY"
          action_to_use {
            count {}
          }
        }
        # Browsers can't set headers on a WebSocket, so older desktop apps send their Cluster token as
        # ?access_token= on /dp/<id>/v1/events; a user token makes the query string longer than this
        # rule's 2 KB, and CloudFront answered every such upgrade 403.
        rule_action_override {
          name = "SizeRestrictions_QUERYSTRING"
          action_to_use {
            count {}
          }
        }
      }
    }
    visibility_config {
      cloudwatch_metrics_enabled = true
      metric_name                = "common"
      sampled_requests_enabled   = false
    }
  }

  rule {
    name     = "known-bad-inputs"
    priority = 2
    override_action {
      none {}
    }
    statement {
      managed_rule_group_statement {
        vendor_name = "AWS"
        name        = "AWSManagedRulesKnownBadInputsRuleSet"
      }
    }
    visibility_config {
      cloudwatch_metrics_enabled = true
      metric_name                = "known-bad-inputs"
      sampled_requests_enabled   = false
    }
  }

  visibility_config {
    cloudwatch_metrics_enabled = true
    metric_name                = "${var.cluster_name}-edge"
    sampled_requests_enabled   = false
  }
}

data "aws_cloudfront_cache_policy" "disabled" {
  name = "Managed-CachingDisabled"
}

data "aws_cloudfront_origin_request_policy" "all_viewer" {
  name = "Managed-AllViewer" # forwards Host, so Envoy and the gateway see platform_hostname
}

resource "aws_cloudfront_distribution" "edge" {
  count   = local.edge_ready ? 1 : 0
  enabled = true
  comment = "${var.cluster_name} edge"
  aliases = [var.platform_hostname]

  web_acl_id      = aws_wafv2_web_acl.edge.arn
  http_version    = "http2and3"
  is_ipv6_enabled = true
  price_class     = "PriceClass_100"

  origin {
    origin_id   = "nlb"
    domain_name = local.origin_hostname
    custom_origin_config {
      http_port                = 80
      https_port               = 443
      origin_protocol_policy   = "https-only"
      origin_ssl_protocols     = ["TLSv1.2"]
      origin_read_timeout      = 60 # long requests stream; WebSockets are not bound by it
      origin_keepalive_timeout = 60
    }
  }

  default_cache_behavior {
    target_origin_id         = "nlb"
    viewer_protocol_policy   = "redirect-to-https"
    allowed_methods          = ["GET", "HEAD", "OPTIONS", "PUT", "POST", "PATCH", "DELETE"]
    cached_methods           = ["GET", "HEAD"]
    cache_policy_id          = data.aws_cloudfront_cache_policy.disabled.id
    origin_request_policy_id = data.aws_cloudfront_origin_request_policy.all_viewer.id
    compress                 = true
  }

  restrictions {
    geo_restriction {
      restriction_type = "none"
    }
  }

  viewer_certificate {
    acm_certificate_arn      = aws_acm_certificate_validation.cloudfront.certificate_arn
    ssl_support_method       = "sni-only"
    minimum_protocol_version = "TLSv1.2_2021"
  }

  depends_on = [aws_route53_record.origin]
}

resource "aws_route53_record" "platform" {
  for_each = local.edge_ready ? toset(["A", "AAAA"]) : toset([])
  zone_id  = aws_route53_zone.platform.zone_id
  name     = var.platform_hostname
  type     = each.key
  alias {
    name                   = aws_cloudfront_distribution.edge[0].domain_name
    zone_id                = aws_cloudfront_distribution.edge[0].hosted_zone_id
    evaluate_target_health = false
  }
}

output "route53_name_servers" {
  description = "Add these as NS records for platform_hostname at the parent domain's DNS."
  value       = aws_route53_zone.platform.name_servers
}

output "edge_acm_certificate_arn" {
  value = aws_acm_certificate_validation.edge.certificate_arn
}

output "edge_nlb_security_group_id" {
  value = aws_security_group.edge_nlb.id
}

output "aws_lb_controller_role_arn" {
  value = module.aws_lb_controller_pod_identity.iam_role_arn
}

output "platform_hostname" {
  value = var.platform_hostname
}

output "cloudfront_domain_name" {
  value = one(aws_cloudfront_distribution.edge[*].domain_name)
}
