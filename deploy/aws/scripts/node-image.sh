#!/usr/bin/env bash
# Bake a node image for data plane SLUG and print its AMI id.
#
# A builder instance starts from Amazon Linux 2023 arm64 in the data plane's
# private subnet with its node security group, runs deploy/aws/node/setup.sh
# (packages, harness CLIs, quark-relay and its dial service), and powers off.
# The image is made from it, then the builder is terminated.
#
#   node-image.sh SLUG

# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "$0")/lib.sh"
slug="${1:?usage: node-image.sh SLUG}"
stack="$NAME-dp-$slug"

bucket="$(output "$NAME-network" ArtifactsBucket)"
bundle="$(aws cloudformation describe-stacks --stack-name "$stack" \
  --query "Stacks[0].Parameters[?ParameterKey=='QuarkBundle'].ParameterValue | [0]" --output text)"
relay_key="${bundle/quark\/quark-/quark/quark-relay-}"
relay_key="${relay_key%.tar.gz}"
aws s3api head-object --bucket "$bucket" --key "$relay_key" >/dev/null \
  || die "no s3://$bucket/$relay_key; run up.sh artifacts"
relay_url="$(aws s3 presign "s3://$bucket/$relay_key" --expires-in 3600)"

base="$(aws ssm get-parameter --name /aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64 \
  --query Parameter.Value --output text)"
subnet="$(aws cloudformation list-exports --query "Exports[?Name=='$NAME-private-a'].Value | [0]" --output text)"
sg="$(output "$stack" NodeSecurityGroup)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
{
  echo '#!/bin/bash'
  echo "cat > /tmp/quark-relay-dial.service <<'UNIT'"
  cat "$AWS_DIR/node/quark-relay-dial.service"
  echo 'UNIT'
  echo "cat > /tmp/setup.sh <<'SETUP'"
  cat "$AWS_DIR/node/setup.sh"
  echo 'SETUP'
  printf 'if bash /tmp/setup.sh %q; then echo QUARK-IMAGE-OK > /dev/console; else echo QUARK-IMAGE-FAILED > /dev/console; fi\n' "$relay_url"
  echo 'sync; poweroff'
} > "$work/user-data"

tags="ResourceType=instance,Tags=[{Key=Name,Value=$NAME-node-builder},{Key=quark:stack,Value=$NAME},{Key=quark:owner,Value=$OWNER},{Key=quark:role,Value=builder}$(launch_tag_spec)]"
say "starting a builder from $base"
builder="$(aws ec2 run-instances --image-id "$base" --instance-type t4g.medium \
  --subnet-id "$subnet" --security-group-ids "$sg" \
  --metadata-options HttpTokens=required,HttpPutResponseHopLimit=1 \
  --block-device-mappings 'DeviceName=/dev/xvda,Ebs={VolumeSize=30,VolumeType=gp3,Encrypted=true}' \
  --instance-initiated-shutdown-behavior stop \
  --user-data "file://$work/user-data" \
  --tag-specifications "$tags" \
  --query 'Instances[0].InstanceId' --output text)"
cleanup() {
  aws ec2 terminate-instances --instance-ids "$builder" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

say "waiting for $builder to finish (about 10 minutes)"
aws ec2 wait instance-running --instance-ids "$builder"
for _ in $(seq 1 90); do
  state="$(aws ec2 describe-instances --instance-ids "$builder" \
    --query 'Reservations[0].Instances[0].State.Name' --output text)"
  [ "$state" = "stopped" ] && break
  sleep 20
done
[ "$state" = "stopped" ] || die "the builder did not finish in 30 minutes"
console="$(aws ec2 get-console-output --instance-id "$builder" --latest --output text 2>/dev/null || true)"
if ! grep -q QUARK-IMAGE-OK <<<"$console"; then
  grep -q QUARK-IMAGE-FAILED <<<"$console" && die "node setup failed; console of $builder:
$(tail -40 <<<"$console")"
  say "no result on the console yet; making the image anyway"
fi

name="$NAME-node-$(date -u +%Y%m%d-%H%M%S)"
say "making image $name"
ami="$(aws ec2 create-image --instance-id "$builder" --name "$name" \
  --description "Quark node: AL2023 arm64, quark-relay dial" \
  --tag-specifications "ResourceType=image,Tags=[{Key=quark:stack,Value=$NAME},{Key=quark:owner,Value=$OWNER}]" \
    "ResourceType=snapshot,Tags=[{Key=quark:stack,Value=$NAME},{Key=quark:owner,Value=$OWNER}]" \
  --query ImageId --output text)"
aws ec2 wait image-available --image-ids "$ami"
printf '%s\n' "$ami"
