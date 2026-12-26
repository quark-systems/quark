#!/bin/sh
# Tests for ci-already-checked.sh, with a fake gh on PATH (it ignores
# --jq and answers from the env, by endpoint). Each case builds a small
# git repo: a merge commit whose first parent is main before the push,
# and a pull-request head with the same tree. Run with:
#   sh .github/scripts/ci-already-checked.test.sh
set -u

SCRIPT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)/ci-already-checked.sh
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT INT TERM

BIN="$TMP/bin"
mkdir -p "$BIN"
cat > "$BIN/gh" <<'EOF'
#!/bin/sh
# Fake gh: api <endpoint> --jq <expr>. It stands in for --jq by
# returning exactly what the script's expressions select.
[ "${FAKE_GH_FAIL:-}" = "1" ] && exit 1
endpoint=$2
case $endpoint in
  */commits/*/pulls)
    printf '%s' "$HEAD_SHA" ;;
  */git/commits/*)
    printf '%s' "$HEAD_TREE" ;;
  *"/actions/workflows/ci.yml/runs?head_sha="*)
    case $endpoint in
      *head_sha="$HEAD_SHA"*)
        if [ "$HEAD_RUN_STATUS" = completed ] && [ "$HEAD_RUN_CONCLUSION" = success ]; then
          printf '1'
        fi ;;
      *)
        [ "${FAKE_GH_FAIL_PARENT:-}" = "1" ] && exit 1
        # Newest finished run's conclusion, or "none" when there is
        # none finished; failure only when that one failed.
        case $PARENT_RUNS_JSON in
          *'"status":"completed","conclusion":"failure"'*) printf 'failure' ;;
          *'"status":"completed"'*) printf 'other' ;;
          *) printf 'none' ;;
        esac ;;
    esac ;;
  */actions/runs/*/jobs*)
    printf 'ok' ;;
  *)
    exit 1 ;;
esac
EOF
chmod +x "$BIN/gh"

setup_repo() {
  cd "$TMP" || exit 1
  rm -rf "$TMP/repo"
  git init -q -b main "$TMP/repo"
  cd "$TMP/repo" || exit 1
  git config user.email test@example.com
  git config user.name test
  git config commit.gpgsign false
  printf 'base\n' > file.txt
  git add file.txt
  git commit -qm base
  git checkout -qb feature
  printf 'changed\n' > file.txt
  git commit -qam feature
  HEAD_SHA=$(git rev-parse HEAD)
  git checkout -q main
  git merge -q --no-ff feature -m "Merge pull request #1"
  GITHUB_SHA=$(git rev-parse HEAD)
  HEAD_TREE=$(git rev-parse "$HEAD_SHA^{tree}")
}

fail=0
expect() {
  # expect <want> <label> [env assignments...]
  want=$1; label=$2; shift 2
  setup_repo
  got=$(cd "$TMP/repo" && env PATH="$BIN:$PATH" GITHUB_SHA="$GITHUB_SHA" GITHUB_REPOSITORY=o/r \
    HEAD_SHA="$HEAD_SHA" HEAD_TREE="$HEAD_TREE" \
    HEAD_RUN_STATUS=${HEAD_RUN_STATUS:-completed} \
    HEAD_RUN_CONCLUSION=${HEAD_RUN_CONCLUSION:-success} \
    PARENT_RUNS_JSON=${PARENT_RUNS_JSON:-'{"workflow_runs":[]}'} \
    "$@" sh "$SCRIPT" 2>/dev/null)
  if [ "$got" = "$want" ]; then
    echo "ok: $label -> $got"
  else
    echo "FAIL: $label -> $got (want $want)"
    fail=1
  fi
}

# Parent checks.
expect run "parent's newest finished run failed" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":2,"status":"in_progress","conclusion":null},{"id":1,"status":"completed","conclusion":"failure"}]}'
expect skip "parent has no runs" \
  PARENT_RUNS_JSON='{"workflow_runs":[]}'
expect skip "parent only cancelled and unfinished runs" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":2,"status":"in_progress","conclusion":null},{"id":1,"status":"completed","conclusion":"cancelled"}]}'
expect run "parent API call fails" FAKE_GH_FAIL_PARENT=1
expect skip "parent's newest finished run succeeded" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":1,"status":"completed","conclusion":"success"}]}'
# The head itself must be green.
expect run "head run failed" HEAD_RUN_CONCLUSION=failure

exit $fail
