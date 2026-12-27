#!/usr/bin/env bash
# Nightly gate for images.yml: build only when main's newest commit has no
# published images yet. Every one of the four images must answer for the
# sha-<commit> tag; if any check fails, times out, or answers anything
# unclear, this says "needed" (build) -- an uncertain check must never skip
# a build silently. Runs started by a tag, a hotfix branch or a person never
# call this: they always build.
#
# Usage: images-needed.sh <full-commit-id>   (REGISTRY env: ghcr.io/<owner>/<repo>)
# Writes needed=true|false to $GITHUB_OUTPUT when set, and prints it.
set -u

SHA=${1:-}
REGISTRY=${REGISTRY:-ghcr.io/${GITHUB_REPOSITORY:-quark-systems/quark}}
HOST=${REGISTRY%%/*}
REPO=${REGISTRY#*/}

needed=true
reason=""

case "$SHA" in
  ''|*[!0-9a-f]*) reason="no usable commit id ('$SHA')" ;;
esac
if [ -z "$reason" ] && [ "${#SHA}" -ne 40 ]; then
  reason="commit id is not a full 40-hex id ('$SHA')"
fi

if [ -z "$reason" ]; then
  for image in quark-control workspace-gateway github-credential-provider workspace; do
    token=$(curl -fsS --max-time 30 \
      "https://$HOST/token?service=$HOST&scope=repository:$REPO/$image:pull" 2>/dev/null |
      sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p') || token=
    if [ -z "$token" ]; then
      reason="could not get a registry token for $image"
      break
    fi
    code=$(curl -sS --max-time 30 -o /dev/null -w '%{http_code}' \
      -H "Authorization: Bearer $token" \
      -H 'Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
      "https://$HOST/v2/$REPO/$image/manifests/sha-$SHA" 2>/dev/null) || code=
    if [ "$code" != 200 ]; then
      if [ -z "$code" ]; then
        reason="registry check for $image:sha-$SHA failed"
      else
        reason="$image:sha-$SHA not published (registry answered $code)"
      fi
      break
    fi
  done
fi

if [ -z "$reason" ]; then
  needed=false
  reason="all four images already published for $SHA"
fi

echo "$reason"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "needed=$needed" >> "$GITHUB_OUTPUT"
fi
exit 0
