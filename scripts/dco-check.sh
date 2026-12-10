#!/usr/bin/env bash
# Checks that every non-merge commit in a range carries a Developer
# Certificate of Origin sign-off (see CONTRIBUTING.md and DCO):
#   Signed-off-by: <author name> <author email>
# The sign-off must name the commit's author email. Bot authors
# (`*[bot]`) are exempt.
#
# Usage: scripts/dco-check.sh <base> <head>   (default origin/main HEAD)
set -euo pipefail

base="${1:-origin/main}"
head="${2:-HEAD}"
failed=0

while IFS= read -r sha; do
  author_name=$(git show -s --format='%an' "$sha")
  author_email=$(git show -s --format='%ae' "$sha")
  case "$author_name" in *"[bot]") continue ;; esac
  signoffs=$(git show -s --format='%(trailers:key=Signed-off-by,valueonly)' "$sha")
  if ! grep -Fiq "<$author_email>" <<<"$signoffs"; then
    echo "::error::$(git show -s --format='%h %s' "$sha"): no 'Signed-off-by: $author_name <$author_email>'"
    failed=1
  fi
done < <(git rev-list --no-merges "$base..$head")

if [ "$failed" -ne 0 ]; then
  cat <<'MSG'

Some commits are missing a DCO sign-off. Sign them off and force-push:
  git rebase --signoff origin/main
  git push --force-with-lease
See CONTRIBUTING.md#sign-off-your-commits-dco.
MSG
  exit 1
fi
echo "All commits are signed off."
