#!/usr/bin/env bash
# The default-deny probe (deploy/aws/probe/flows.tsv): dial every listed flow
# from inside a running node and the core of data plane SLUG, through
# Session Manager, and fail on any difference from the table. Run it after
# every network change.
#
#   probe.sh SLUG

# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "$0")/lib.sh"
slug="${1:?usage: probe.sh SLUG}"
stack="$NAME-dp-$slug"
dp="$(aws cloudformation describe-stacks --stack-name "$stack" \
  --query "Stacks[0].Parameters[?ParameterKey=='DataPlaneId'].ParameterValue | [0]" --output text)"
zone="$(aws cloudformation list-exports --query "Exports[?Name=='$NAME-zone-name'].Value | [0]" --output text)"
core_host="core-$slug.$zone"
alb="$(output "$NAME-control" AlbDns)"
rds="$(output "$NAME-control" DbEndpoint)"
control="$(output "$NAME-control" ControlUrl)"; control="${control#https://}"

running() {
  aws ec2 describe-instances --filters "Name=tag:quark:data-plane,Values=$dp" \
    "Name=tag:quark:role,Values=$1" "Name=instance-state-name,Values=running" \
    --query 'Reservations[0].Instances[0].InstanceId' --output text
}
core_id="$(running core)"
node_id="$(aws ec2 describe-instances --filters "Name=tag:quark:data-plane,Values=$dp" \
  "Name=instance-state-name,Values=running" \
  --query "Reservations[].Instances[?!(Tags[?Key=='quark:role'])].InstanceId | [0][0]" --output text)"

rows() {
  grep -v '^#' "$AWS_DIR/probe/flows.tsv" | awk -F'\t' -v who="$1" '$1 == who { print $2 "\t" $3 "\t" $4 "\t" $5 }' |
    sed -e "s/{core}/$core_host/" -e "s/{alb}/$alb/" -e "s/{rds}/$rds/" -e "s/{control}/$control/"
}

# Run the probe with its table on instance $2, as role $1.
probe_on() {
  local who="$1" id="$2"
  if [ -z "$id" ] || [ "$id" = "None" ]; then
    say "no running $who; skipped (start a worker there first)"
    return 2
  fi
  local script
  script="$(printf "cat > /tmp/flows.tsv <<'ROWS'\n%s\nROWS\n%s\nbash /tmp/probe.sh < /tmp/flows.tsv\n" \
    "$(rows "$who")" "$(printf "cat > /tmp/probe.sh <<'PROBE'\n%s\nPROBE" "$(cat "$AWS_DIR/probe/probe.sh")")")"
  local params cmd
  params="$(python3 -c 'import json,sys; print(json.dumps({"commands": sys.stdin.read().splitlines()}))' <<<"$script")"
  cmd="$(aws ssm send-command --instance-ids "$id" --document-name AWS-RunShellScript \
    --parameters "$params" --query Command.CommandId --output text)"
  aws ssm wait command-executed --command-id "$cmd" --instance-id "$id" 2>/dev/null || true
  say "$who $id"
  aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" \
    --query StandardOutputContent --output text
  [ "$(aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" \
    --query Status --output text)" = "Success" ]
}

status=0
probe_on node "$node_id" || status=1
probe_on core "$core_id" || status=1
exit $status
