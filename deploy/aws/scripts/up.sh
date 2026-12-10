#!/usr/bin/env bash
# Stand Quark up on AWS, step by step or all at once (docs/engine/remote-aws.md).
#
#   up.sh network                 VPC, NAT, private DNS, artifacts bucket
#   up.sh control                 control plane: image, Postgres, Fargate, CloudFront
#   up.sh artifacts               Linux arm64 quarkd + quark-relay, Litestream
#   up.sh dataplane SLUG          bootstrap the org and data plane, then its core
#   up.sh node-image SLUG         bake the node image and point the launch template at it
#   up.sh all SLUG                all of the above, in order
#
# Settings: see lib.sh, plus for `dataplane`:
#   QUARK_ADMIN_GITHUB_LOGIN  the first admin's GitHub login (required)
#   QUARK_ORG                 the org's name, default the login
#   QUARK_LISTENER_PRIORITY   the data plane's ALB rule priority, default 10
#   QUARK_NODE_AMI            the node image (node-image sets it)
#   QUARK_NODE_HIBERNATE      true to hibernate sleeping nodes (AWS-6 spike)

# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "$0")/lib.sh"

network() {
  say "network stack $NAME-network"
  deploy "$NAME-network" "$STACKS/network.yaml" "Name=$NAME"
}

control_image() {
  local repo tag
  repo="$(output "$NAME-control" Repository)"
  tag="$(git -C "$ROOT" rev-parse --short=12 HEAD)"
  say "building quark-control $tag"
  aws ecr get-login-password | docker login --username AWS --password-stdin "${repo%%/*}" >&2
  docker buildx build --platform linux/arm64 --provenance=false -f "$AWS_DIR/control/Dockerfile" \
    -t "$repo:$tag" --push "$ROOT" >&2
  printf '%s' "$tag"
}

cloudfront_prefix_list() {
  aws ec2 describe-managed-prefix-lists \
    --filters Name=prefix-list-name,Values=com.amazonaws.global.cloudfront.origin-facing \
    --query 'PrefixLists[0].PrefixListId' --output text
}

control() {
  say "control stack $NAME-control (no tasks yet)"
  local pl
  pl="$(cloudfront_prefix_list)"
  local running=0 tag=latest
  if stack_exists "$NAME-control"; then
    running="$(aws ecs describe-services --cluster "$NAME" --services control \
      --query 'services[0].desiredCount' --output text 2>/dev/null || echo 0)"
    [ "$running" = "None" ] && running=0
  fi
  deploy "$NAME-control" "$STACKS/control.yaml" "Name=$NAME" "CloudFrontPrefixList=$pl" "DesiredCount=$running"
  tag="$(control_image)"

  # The signing key, made once and kept in Secrets Manager.
  local secret
  secret="$(output "$NAME-control" SigningKeySecret)"
  if ! aws secretsmanager get-secret-value --secret-id "$secret" --query SecretString \
    --output text | grep -q '\.'; then
    say "making the control plane's signing key"
    local key
    key="$(docker run --rm --platform linux/arm64 --entrypoint /usr/local/bin/quark-control \
      "$(output "$NAME-control" Repository):$tag" keygen)"
    [ -n "$key" ] || die "quark-control keygen printed nothing"
    printf '%s' "$key" | put_secret "$secret"
    unset key
  fi

  say "starting quark-control $tag"
  deploy "$NAME-control" "$STACKS/control.yaml" "Name=$NAME" "CloudFrontPrefixList=$pl" "DesiredCount=1" "ImageTag=$tag"
  say "control plane: $(output "$NAME-control" ControlUrl)"
}

artifacts() {
  local bucket tag dir
  bucket="$(output "$NAME-network" ArtifactsBucket)"
  tag="$(git -C "$ROOT" rev-parse --short=12 HEAD)"
  dir="$(mktemp -d)"
  say "building quarkd and quark-relay for Linux arm64"
  docker run --rm --platform linux/arm64 -v "$ROOT":/src -v quark-cargo-registry:/usr/local/cargo/registry \
    -w /src rust:1-bookworm \
    cargo build --release --locked -p quarkd -p quark-relay --target-dir /src/target/aws-linux-arm64 >&2
  cp "$ROOT/target/aws-linux-arm64/release/quarkd" "$ROOT/target/aws-linux-arm64/release/quark-relay" "$dir/"
  # Cargo in Docker on macOS can leave the binaries 0600; ship them 0755,
  # owned by root, without macOS extended attributes.
  chmod 0755 "$dir/quarkd" "$dir/quark-relay"
  COPYFILE_DISABLE=1 tar -C "$dir" --uid 0 --gid 0 --no-xattrs -czf "$dir/quark.tar.gz" quarkd quark-relay
  aws s3 cp --only-show-errors "$dir/quark.tar.gz" "s3://$bucket/quark/quark-$tag-linux-arm64.tar.gz"
  aws s3 cp --only-show-errors "$dir/quark-relay" "s3://$bucket/quark/quark-relay-$tag-linux-arm64"

  local ls=litestream-v0.3.13-linux-arm64.tar.gz
  if ! aws s3 ls "s3://$bucket/litestream/$ls" >/dev/null 2>&1; then
    say "staging Litestream v0.3.13"
    curl -fsSL -o "$dir/$ls" "https://github.com/benbjohnson/litestream/releases/download/v0.3.13/$ls"
    tar -tzf "$dir/$ls" litestream >/dev/null
    aws s3 cp --only-show-errors "$dir/$ls" "s3://$bucket/litestream/$ls"
  fi
  rm -rf "$dir"
  printf '%s' "quark/quark-$tag-linux-arm64.tar.gz"
}

# Run `quark-control bootstrap` as a one-off task; print the data plane id.
bootstrap() {
  local slug="$1" code_hash="$2"
  local login="${QUARK_ADMIN_GITHUB_LOGIN:?set QUARK_ADMIN_GITHUB_LOGIN to the first admin}"
  local org="${QUARK_ORG:-$login}" gid
  gid="$(curl -fsS "https://api.github.com/users/$login" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')"
  local subnets sg td overrides task
  subnets="$(aws cloudformation list-exports --query "Exports[?Name=='$NAME-private-subnets'].Value | [0]" --output text)"
  sg="$(output "$NAME-control" TaskSg)"
  td="$(output "$NAME-control" TaskDefinition)"
  overrides="$(python3 - "$gid" "$login" "$org" "$slug" "$AWS_REGION" "$code_hash" <<'PY'
import json, sys
gid, login, org, slug, region, h = sys.argv[1:]
env = {"QUARK_BOOTSTRAP_GITHUB_ID": gid, "QUARK_BOOTSTRAP_GITHUB_LOGIN": login,
       "QUARK_BOOTSTRAP_ORG": org, "QUARK_BOOTSTRAP_DATA_PLANE": slug,
       "QUARK_BOOTSTRAP_REGION": region, "QUARK_BOOTSTRAP_REGISTRATION_SHA256": h}
print(json.dumps({"containerOverrides": [{"name": "control", "command": ["bootstrap"],
    "environment": [{"name": k, "value": v} for k, v in env.items()]}]}))
PY
)"
  say "bootstrapping org $org and data plane $slug"
  task="$(aws ecs run-task --cluster "$NAME" --launch-type FARGATE --task-definition "$td" \
    --network-configuration "awsvpcConfiguration={subnets=[${subnets}],securityGroups=[$sg],assignPublicIp=DISABLED}" \
    --overrides "$overrides" --query 'tasks[0].taskArn' --output text)"
  aws ecs wait tasks-stopped --cluster "$NAME" --tasks "$task"
  local code
  code="$(aws ecs describe-tasks --cluster "$NAME" --tasks "$task" --query 'tasks[0].containers[0].exitCode' --output text)"
  local stream="control/control/${task##*/}"
  local line
  line="$(aws logs get-log-events --log-group-name "/$NAME/control" --log-stream-name "$stream" \
    --query 'events[].message' --output text | tr '\t' '\n' | grep '"data_plane"' | tail -1 || true)"
  [ "$code" = "0" ] && [ -n "$line" ] || die "bootstrap failed (exit $code); see log stream $stream"
  printf '%s' "$line" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data_plane"])'
}

dataplane() {
  local slug="${1:?usage: up.sh dataplane SLUG}"
  local stack="$NAME-dp-$slug" bundle
  bundle="${QUARK_BUNDLE:-$(artifacts)}"
  local dp
  dp="$(aws cloudformation describe-stacks --stack-name "$stack" \
    --query "Stacks[0].Parameters[?ParameterKey=='DataPlaneId'].ParameterValue | [0]" --output text 2>/dev/null || true)"
  local code=""
  if [ -z "$dp" ] || [ "$dp" = "None" ]; then
    # The registration code is made here and goes only to Secrets Manager;
    # the control plane gets its hash.
    code="dpr_$(openssl rand -hex 32)"
    local h
    h="$(printf '%s' "$code" | shasum -a 256 | cut -d' ' -f1)"
    dp="$(bootstrap "$slug" "$h")"
    say "data plane $dp"
  fi
  local prio="${QUARK_LISTENER_PRIORITY:-10}"
  local params=("Name=$NAME" "DataPlaneId=$dp" "Slug=$slug" "ListenerPriority=$prio" "QuarkBundle=$bundle")
  while IFS= read -r p; do params+=("$p"); done < <(launch_tag_params)
  if [ -n "${QUARK_NODE_AMI:-}" ]; then params+=("NodeAmi=$QUARK_NODE_AMI"); fi
  if [ -n "${QUARK_NODE_HIBERNATE:-}" ]; then params+=("NodeHibernate=$QUARK_NODE_HIBERNATE"); fi
  if [ -n "$code" ]; then
    # A new data plane: its core may start only once its code is in place.
    say "data plane stack $stack (core stopped)"
    deploy "$stack" "$STACKS/dataplane.yaml" "${params[@]}" "CoreRunning=0"
    printf '%s' "$code" | put_secret "quark/$dp/core/registration-code" "$(output "$stack" KeyArn)"
  fi
  say "starting the core"
  deploy "$stack" "$STACKS/dataplane.yaml" "${params[@]}" "CoreRunning=1"
  roll_core "$NAME-$slug-core"
  say "data plane $dp: $(output "$stack" Address)"
}

# A new bundle or setup makes a new launch template version, which the ASG
# uses only for instances it starts: replace a core still on an older one.
# Its state comes back from S3 (Litestream and home/remote).
roll_core() {
  local group="$1" want id have
  want="$(aws autoscaling describe-auto-scaling-groups --auto-scaling-group-names "$group" \
    --query "AutoScalingGroups[0].LaunchTemplate.Version" --output text)"
  read -r id have < <(aws autoscaling describe-auto-scaling-groups --auto-scaling-group-names "$group" \
    --query "AutoScalingGroups[0].Instances[?LifecycleState=='InService'] | [0].[InstanceId, LaunchTemplate.Version]" \
    --output text)
  if [[ -z "$id" || "$id" == None || "$have" == "$want" ]]; then
    return
  fi
  say "replacing the core ($id, launch template version $have -> $want)"
  aws autoscaling terminate-instance-in-auto-scaling-group --instance-id "$id" \
    --no-should-decrement-desired-capacity >/dev/null
}

node_image() {
  local slug="${1:?usage: up.sh node-image SLUG}"
  local ami
  ami="$("$AWS_DIR/scripts/node-image.sh" "$slug")"
  say "node image $ami"
  QUARK_NODE_AMI="$ami" QUARK_BUNDLE="$(aws cloudformation describe-stacks --stack-name "$NAME-dp-$slug" \
    --query "Stacks[0].Parameters[?ParameterKey=='QuarkBundle'].ParameterValue | [0]" --output text)" \
    dataplane "$slug"
}

case "${1:-}" in
  network) network ;;
  control) control ;;
  artifacts) artifacts; echo ;;
  dataplane) dataplane "${2:-}" ;;
  node-image) node_image "${2:-}" ;;
  all)
    network
    control
    dataplane "${2:?usage: up.sh all SLUG}"
    node_image "$2"
    ;;
  *) sed -n '2,16p' "$0"; exit 2 ;;
esac
