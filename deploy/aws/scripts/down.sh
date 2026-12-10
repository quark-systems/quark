#!/usr/bin/env bash
# Take Quark down on AWS.
#
#   down.sh dataplane SLUG [--purge]   nodes, the data plane stack, its images
#   down.sh all [--purge]              every data plane, then control and network
#
# Without --purge, what holds a team's work is kept: the data plane's state
# bucket (Litestream), its secrets (deleted with the 7-day recovery window
# instead), and the control plane's final Postgres snapshot. --purge empties
# and deletes the state bucket and deletes secrets at once. Snapshots taken
# when Postgres is deleted stay until you delete them.

# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "$0")/lib.sh"

purge=false
for a in "$@"; do [ "$a" = "--purge" ] && purge=true; done

empty_bucket() {
  local b="$1"
  aws s3api head-bucket --bucket "$b" >/dev/null 2>&1 || return 0
  say "emptying s3://$b"
  python3 - "$b" <<'PY'
import json, subprocess, sys
b = sys.argv[1]
while True:
    out = subprocess.run(["aws", "s3api", "list-object-versions", "--bucket", b, "--max-items", "1000",
                          "--output", "json"], check=True, capture_output=True, text=True).stdout
    v = json.loads(out or "{}")
    objs = [{"Key": o["Key"], "VersionId": o["VersionId"]}
            for o in (v.get("Versions") or []) + (v.get("DeleteMarkers") or [])]
    if not objs:
        break
    subprocess.run(["aws", "s3api", "delete-objects", "--bucket", b, "--delete",
                    json.dumps({"Objects": objs, "Quiet": True})], check=True, capture_output=True)
PY
}

delete_stack() {
  local s="$1"
  stack_exists "$s" || return 0
  say "deleting stack $s"
  aws cloudformation delete-stack --stack-name "$s"
  aws cloudformation wait stack-delete-complete --stack-name "$s"
}

dataplane() {
  local slug="$1"
  local stack="$NAME-dp-$slug" dp bucket
  stack_exists "$stack" || { say "no stack $stack"; return 0; }
  dp="$(aws cloudformation describe-stacks --stack-name "$stack" \
    --query "Stacks[0].Parameters[?ParameterKey=='DataPlaneId'].ParameterValue | [0]" --output text)"
  bucket="$(output "$stack" StateBucket)"

  # Nodes are the core's, not the stack's: stop the core first so it makes
  # no more, then terminate every instance tagged with this data plane.
  say "stopping the core of $dp"
  aws autoscaling update-auto-scaling-group --auto-scaling-group-name "$NAME-$slug-core" \
    --min-size 0 --desired-capacity 0 2>/dev/null || true
  local ids
  ids="$(aws ec2 describe-instances \
    --filters "Name=tag:quark:data-plane,Values=$dp" "Name=instance-state-name,Values=pending,running,stopping,stopped" \
    --query 'Reservations[].Instances[].InstanceId' --output text)"
  if [ -n "$ids" ]; then
    say "terminating $ids"
    # shellcheck disable=SC2086
    aws ec2 terminate-instances --instance-ids $ids >/dev/null
    # shellcheck disable=SC2086
    aws ec2 wait instance-terminated --instance-ids $ids
  fi

  delete_stack "$stack"

  local secrets
  secrets="$(aws secretsmanager list-secrets --filters "Key=name,Values=quark/$dp/" \
    --query 'SecretList[].Name' --output text)"
  for s in $secrets; do
    if $purge; then
      aws secretsmanager delete-secret --secret-id "$s" --force-delete-without-recovery >/dev/null
    else
      aws secretsmanager delete-secret --secret-id "$s" --recovery-window-in-days 7 >/dev/null
    fi
    say "deleted secret $s"
  done

  if $purge && [ -n "$bucket" ] && [ "$bucket" != "None" ]; then
    empty_bucket "$bucket"
    aws s3api delete-bucket --bucket "$bucket"
    say "deleted s3://$bucket"
  elif [ -n "$bucket" ] && [ "$bucket" != "None" ]; then
    say "kept s3://$bucket (state); down.sh ... --purge deletes it"
  fi
}

images() {
  local amis
  amis="$(aws ec2 describe-images --owners self --filters "Name=tag:quark:stack,Values=$NAME" \
    --query 'Images[].ImageId' --output text)"
  for ami in $amis; do
    local snaps
    snaps="$(aws ec2 describe-images --image-ids "$ami" \
      --query 'Images[0].BlockDeviceMappings[].Ebs.SnapshotId' --output text)"
    aws ec2 deregister-image --image-id "$ami"
    for s in $snaps; do aws ec2 delete-snapshot --snapshot-id "$s"; done
    say "deleted image $ami"
  done
  # A builder left behind by an interrupted node-image.sh.
  local builders
  builders="$(aws ec2 describe-instances \
    --filters "Name=tag:quark:stack,Values=$NAME" "Name=tag:quark:role,Values=builder" \
      "Name=instance-state-name,Values=pending,running,stopping,stopped" \
    --query 'Reservations[].Instances[].InstanceId' --output text)"
  # shellcheck disable=SC2086
  [ -z "$builders" ] || aws ec2 terminate-instances --instance-ids $builders >/dev/null
}

all() {
  local stacks
  stacks="$(aws cloudformation list-stacks \
    --stack-status-filter CREATE_COMPLETE UPDATE_COMPLETE UPDATE_ROLLBACK_COMPLETE ROLLBACK_COMPLETE \
    --query "StackSummaries[?starts_with(StackName, '$NAME-dp-')].StackName" --output text)"
  for s in $stacks; do dataplane "${s#"$NAME-dp-"}"; done
  images
  delete_stack "$NAME-control"
  local art
  art="$(output "$NAME-network" ArtifactsBucket 2>/dev/null || true)"
  if [ -n "$art" ] && [ "$art" != "None" ]; then empty_bucket "$art"; fi
  delete_stack "$NAME-network"
  # CloudFormation deletes secrets with a 30-day recovery window, which
  # blocks standing the same name up again until it passes.
  if $purge; then
    for s in "$NAME/control/signing-key" "$NAME/control/github-oauth" "$NAME/control/github-app" "$NAME/origin-secret"; do
      aws secretsmanager delete-secret --secret-id "$s" --force-delete-without-recovery >/dev/null 2>&1 || true
    done
  else
    say "the stacks' own secrets wait out their recovery window; --purge drops them now"
  fi
  say "done. The control plane's final Postgres snapshot, if any, is kept:"
  aws rds describe-db-snapshots --snapshot-type manual \
    --query "DBSnapshots[?starts_with(DBSnapshotIdentifier, '$NAME-control')].DBSnapshotIdentifier" --output text >&2 || true
}

case "${1:-}" in
  dataplane) dataplane "${2:?usage: down.sh dataplane SLUG [--purge]}" ;;
  all) all ;;
  *) sed -n '2,12p' "$0"; exit 2 ;;
esac
