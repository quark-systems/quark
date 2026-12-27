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
    # Strict: only the exact full id of the head or the parent answers;
    # anything else (a "<sha>^1" sent literally, a short id) is an
    # unknown commit and fails, as GitHub would.
    case $endpoint in
      *head_sha="$HEAD_SHA"\&per_page=*)
        if [ "$HEAD_RUN_STATUS" = completed ] && [ "$HEAD_RUN_CONCLUSION" = success ]; then
          printf '1'
        fi ;;
      *head_sha="$PARENT_SHA"\&per_page=*)
        [ "${FAKE_GH_FAIL_PARENT:-}" = "1" ] && exit 1
        # The newest finished run that was not cancelled, in list
        # order: failure, timed_out and startup_failure are failures.
        for pair in $(printf '%s' "$PARENT_RUNS_JSON" \
          | grep -o '"status":"[^"]*","conclusion":[^,}]*'); do
          case $pair in
            '"status":"completed","conclusion":"cancelled"') ;;
            '"status":"completed","conclusion":"failure"'| \
            '"status":"completed","conclusion":"timed_out"'| \
            '"status":"completed","conclusion":"startup_failure"')
              printf 'failure'; exit 0 ;;
            '"status":"completed",'*) printf 'other'; exit 0 ;;
          esac
        done
        printf 'none' ;;
      *) exit 1 ;;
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
  PARENT_SHA=$(git rev-parse "$GITHUB_SHA^1")
  HEAD_TREE=$(git rev-parse "$HEAD_SHA^{tree}")
}

fail=0
expect() {
  # expect <want> <label> [env assignments...]
  want=$1; label=$2; shift 2
  setup_repo
  got=$(cd "$TMP/repo" && env PATH="$BIN:$PATH" GITHUB_SHA="$GITHUB_SHA" GITHUB_REPOSITORY=o/r \
    HEAD_SHA="$HEAD_SHA" PARENT_SHA="$PARENT_SHA" HEAD_TREE="$HEAD_TREE" \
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
expect run "a cancelled run after a failure does not hide it" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":2,"status":"completed","conclusion":"cancelled"},{"id":1,"status":"completed","conclusion":"failure"}]}'
expect run "parent's newest finished run timed out" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":1,"status":"completed","conclusion":"timed_out"}]}'
expect run "parent's newest finished run had a startup failure" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":1,"status":"completed","conclusion":"startup_failure"}]}'
expect skip "a failure behind a newer success does not run" \
  PARENT_RUNS_JSON='{"workflow_runs":[{"id":2,"status":"completed","conclusion":"success"},{"id":1,"status":"completed","conclusion":"failure"}]}'
# The head itself must be green.
expect run "head run failed" HEAD_RUN_CONCLUSION=failure

exit $fail
