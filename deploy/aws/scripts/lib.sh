# shellcheck shell=bash disable=SC2034
# Shared by the deploy scripts. Source it; don't run it.
#
# Settings, from the environment:
#   QUARK_AWS_PROFILE  the AWS CLI profile to deploy with (required)
#   QUARK_AWS_REGION   default us-west-2
#   QUARK_NAME         prefix of every stack and resource, default quark
#   QUARK_OWNER        who to tag resources with, default $USER
#   QUARK_LAUNCH_TAGS  up to two Key=Value tags, comma separated, that the
#                      account's policies require on new instances, such as
#                      Environment=dev,Service=quark
#
# Secrets never go on a command line: values reach the AWS CLI on stdin
# (file:///dev/stdin), and stacks read them as Secrets Manager dynamic
# references.

set -euo pipefail
shopt -s inherit_errexit 2>/dev/null || true  # bash 4.4+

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
LAUNCH_TAGS=()
if [ -n "${QUARK_LAUNCH_TAGS:-}" ]; then
  IFS=, read -r -a LAUNCH_TAGS <<<"$QUARK_LAUNCH_TAGS"
  [ "${#LAUNCH_TAGS[@]}" -le 2 ] || die "QUARK_LAUNCH_TAGS takes at most two tags"
  TAGS+=("${LAUNCH_TAGS[@]}")
fi

# launch_tag_params: LaunchTag1=... LaunchTag2=... for the data plane stack.
launch_tag_params() {
  printf 'LaunchTag1=%s\n' "${LAUNCH_TAGS[0]:-}"
  printf 'LaunchTag2=%s\n' "${LAUNCH_TAGS[1]:-}"
}

# launch_tag_spec: extra Tags entries for `ec2 run-instances` shorthand.
launch_tag_spec() {
  local t out=""
  for t in ${LAUNCH_TAGS[@]+"${LAUNCH_TAGS[@]}"}; do
    out="$out,{Key=${t%%=*},Value=${t#*=}}"
  done
  printf '%s' "$out"
}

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
