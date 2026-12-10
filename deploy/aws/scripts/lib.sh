# shellcheck shell=bash disable=SC2034
# Shared by the deploy scripts. Source it; don't run it.
#
# Settings, from the environment:
#   QUARK_AWS_PROFILE  the AWS CLI profile to deploy with (required)
#   QUARK_AWS_REGION   default us-west-2
#   QUARK_NAME         prefix of every stack and resource, default quark
#   QUARK_OWNER        who to tag resources with, default $USER
#
# Secrets never go on a command line: values reach the AWS CLI on stdin
# (file:///dev/stdin), and stacks read them as Secrets Manager dynamic
# references.

set -euo pipefail

: "${QUARK_AWS_PROFILE:?set QUARK_AWS_PROFILE to the AWS CLI profile to deploy with}"
export AWS_PROFILE="$QUARK_AWS_PROFILE"
export AWS_REGION="${QUARK_AWS_REGION:-us-west-2}"
export AWS_PAGER=""
NAME="${QUARK_NAME:-quark}"
OWNER="${QUARK_OWNER:-${USER:-unknown}}"

AWS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(cd "$AWS_DIR/../.." && pwd)"
STACKS="$AWS_DIR/stacks"

say() { printf '\033[1m==> %s\033[0m\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# Every stack carries these; CloudFormation copies them to what it makes.
TAGS=("quark:stack=$NAME" "quark:owner=$OWNER" "quark:managed-by=cloudformation")

# deploy STACK TEMPLATE [Key=Value ...]
deploy() {
  local stack="$1" template="$2"
  shift 2
  local args=(cloudformation deploy --stack-name "$stack" --template-file "$template"
    --capabilities CAPABILITY_IAM --no-fail-on-empty-changeset --tags "${TAGS[@]}")
  if [ "$#" -gt 0 ]; then
    args+=(--parameter-overrides "$@")
  fi
  aws "${args[@]}" >&2
}

# output STACK KEY
output() {
  aws cloudformation describe-stacks --stack-name "$1" \
    --query "Stacks[0].Outputs[?OutputKey=='$2'].OutputValue | [0]" --output text
}

stack_exists() {
  aws cloudformation describe-stacks --stack-name "$1" >/dev/null 2>&1
}

# put_secret NAME [KMS_KEY] < value
# Creates or updates a secret with the value read from stdin.
put_secret() {
  local name="$1" key="${2:-}"
  if aws secretsmanager describe-secret --secret-id "$name" >/dev/null 2>&1; then
    aws secretsmanager put-secret-value --secret-id "$name" \
      --secret-string file:///dev/stdin >/dev/null
  else
    local args=(secretsmanager create-secret --name "$name" --secret-string file:///dev/stdin
      --tags "Key=quark:stack,Value=$NAME" "Key=quark:owner,Value=$OWNER")
    if [ -n "$key" ]; then
      args+=(--kms-key-id "$key")
    fi
    aws "${args[@]}" >/dev/null
  fi
}

# The account, for ECR addresses; never written to the repository.
account() {
  aws sts get-caller-identity --query Account --output text
}
