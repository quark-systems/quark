#!/bin/sh
# Decide whether a push to main has already been checked on its pull
# request's head, so ci.yml can skip the rust, macos-check, desktop-app,
# go-services and python-workspace-tests jobs.
#
# Prints "skip" only when every condition holds, "run" otherwise:
#   - the push is a single pull request's merge, merged into main,
#   - the pushed commit's tree is exactly its pull request head's tree
#     (`<sha>^{tree}`), so the head was brought up to date before merging,
#   - no cache-key file changed (see below), and
#   - the CI run on that head finished successfully, with its rust,
#     macos-check, desktop-app, go-services and python-workspace-tests
#     jobs each successful or skipped by the changes rules, and
#   - the newest finished ci.yml run on the pushed commit's first parent
#     did not end in failure: a skipped job on the pushed commit can mean
#     only that the pull request skipped it too, not that main's check
#     works, so a parent that failed must be confirmed on main itself.
# Anything missing, unclear, or a failed API call prints "run": a direct
# push, or a merge that was not up to date, always runs.
#
# Inputs (env, never interpolated into shell commands):
#   GITHUB_SHA         the pushed commit
#   GITHUB_REPOSITORY  owner/repo
#   GH_TOKEN           the workflow's own token (gh reads it itself)
# Uses plain git and gh (its --jq, so no jq binary is needed).
# No third-party action.
set -u

run() {
  echo "run"
  exit 0
}

# Cache-key files: a pull request can only restore caches saved on its
# own branch or on main, so main must save a fresh cache under its own
# scope when the key changes. Swatinem/rust-cache hashes the workspace's
# Cargo.lock, every Cargo.toml, rust-toolchain files and
# .cargo/config.toml (plus the rustc version); setup-node's npm cache
# hashes app/package-lock.json; setup-go's cache hashes the three
# services' go.sum files (ci.yml's cache-dependency-path). ci.yml itself
# can change what runs.
# If any of these changed, main runs in full even when the tree matches.
# The script itself is one of them: a pull request that changes the rule
# must not be the one let off by it.

is_cache_key_file() {
  case "$1" in
    Cargo.lock | app/src-tauri/Cargo.lock | app/package-lock.json | */go.sum | \
    .github/workflows/ci.yml | .github/scripts/ci-already-checked.sh | \
    rust-toolchain | rust-toolchain.toml | \
    */rust-toolchain | */rust-toolchain.toml | \
    Cargo.toml | */Cargo.toml | .cargo/config.toml | */.cargo/config.toml)
      return 0 ;;
  esac
  return 1
}

SHA=${GITHUB_SHA:-}
REPO=${GITHUB_REPOSITORY:-}
[ -n "$SHA" ] && [ -n "$REPO" ] || run
command -v gh >/dev/null 2>&1 || run

# The first parent is main before this push; a diff that will not read
# (e.g. a shallow checkout with no parent) means unsure. The `|| run`
# must stay outside $( ): inside it, `run` would end only the subshell
# and `files` would become the word "run".
files="$(git diff --name-only "$SHA^1" "$SHA" 2>/dev/null)" || run
[ -n "$files" ] || run
while IFS= read -r file; do
  [ -n "$file" ] || continue
  is_cache_key_file "$file" && run
done <<EOF
$files
EOF

# The pull request this commit came from. Exactly one, merged into main.
head_sha="$(gh api "repos/$REPO/commits/$SHA/pulls" --jq '
  if length == 1 and .[0].merged_at != null and .[0].base.ref == "main"
     and .[0].head.sha != null and .[0].head.sha != ""
  then .[0].head.sha else empty end' 2>/dev/null)" || run
[ -n "$head_sha" ] || run

# The tree of the pushed commit must be the tree of the pull request head.
local_tree="$(git rev-parse "$SHA^{tree}" 2>/dev/null)" || run
head_tree="$(gh api "repos/$REPO/git/commits/$head_sha" --jq .tree.sha 2>/dev/null)" || run
[ -n "$local_tree" ] && [ -n "$head_tree" ] && [ "$local_tree" = "$head_tree" ] || run

# The newest CI run on that head must have finished successfully.
run_id="$(gh api "repos/$REPO/actions/workflows/ci.yml/runs?head_sha=$head_sha&per_page=20" --jq '
  if (.workflow_runs | length) >= 1
     and .workflow_runs[0].status == "completed"
     and .workflow_runs[0].conclusion == "success"
  then .workflow_runs[0].id else empty end' 2>/dev/null)" || run
[ -n "$run_id" ] || run

# Its rust, macos-check, desktop-app, go-services and
# python-workspace-tests jobs must each have succeeded or been skipped
# (a skip is the changes job's own decision, so main need not redo it).
jobs_ok="$(gh api "repos/$REPO/actions/runs/$run_id/jobs?per_page=100" --jq '
  if ([.jobs[] | select(.name == "rust")] | length) > 0
     and ([.jobs[] | select(.name == "macos-check")] | length) > 0
     and ([.jobs[] | select(.name == "desktop-app")] | length) > 0
     and ([.jobs[] | select(.name == "go-services")] | length) > 0
     and ([.jobs[] | select(.name == "python-workspace-tests")] | length) > 0
     and (all(.jobs[] | select(.name == "rust" or .name == "macos-check" or .name == "desktop-app" or .name == "go-services" or .name == "python-workspace-tests");
              .status == "completed"
              and (.conclusion == "success" or .conclusion == "skipped")))
  then "ok" else empty end' 2>/dev/null)" || run
[ "$jobs_ok" = "ok" ] || run

# Main before this push: if its newest finished ci.yml run (other than
# a cancelled one: a cancellation after a failure must not hide it)
# failed, the pushed commit's skip of that check may only repeat the
# pull request's skip, not prove the check works, so run it on main
# itself. A parent with no run, or only cancelled or unfinished runs,
# is no reason to run; a failed API call is unsure and runs. Resolve
# the parent first: GitHub knows commit ids, not "$SHA^1".
parent="$(git rev-parse --verify --quiet "$SHA^1")" || run
parent_outcome="$(gh api "repos/$REPO/actions/workflows/ci.yml/runs?head_sha=$parent&per_page=20" --jq '
  (first(.workflow_runs[] | select(.status == "completed" and .conclusion != "cancelled")) // null)
  | if . == null then "none"
    elif (.conclusion == "failure" or .conclusion == "timed_out"
          or .conclusion == "startup_failure") then "failure" else "other" end' 2>/dev/null)" || run
[ "$parent_outcome" != "failure" ] || run

echo "skip"
