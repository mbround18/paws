#!/usr/bin/env bash
# Has CI already passed on main for the commit checked out here? release.yaml
# asks before running ci.yaml again on code main has just tested.
#
#   scripts/main-ci-passed.sh [commit]     (default: HEAD)
#
# Prints the answer and, in GitHub Actions, writes `passed=true|false` to
# $GITHUB_OUTPUT. "Passed" means a completed, successful ci.yaml run for a
# push to main at that exact commit. The one commit it looks past is the
# `llms.txt` refresh CI pushes after a merge ([skip ci], so it never has a run
# of its own), and only when llms.txt is all it changed. Anything else, an API
# error included, answers false, and the release runs CI itself.
#
# Needs: gh with GH_TOKEN (actions: read), GITHUB_REPOSITORY, and enough
# history to see the commit's parent.
set -euo pipefail

: "${GITHUB_REPOSITORY:?}"
sha="$(git rev-parse --verify "${1:-HEAD}^{commit}")"

answer() {
    echo "$2"
    [[ -z "${GITHUB_OUTPUT:-}" ]] || echo "passed=$1" >>"$GITHUB_OUTPUT"
    exit 0
}

while parent="$(git rev-parse --verify --quiet "$sha^1")" &&
    [[ "$(git diff --name-only "$parent" "$sha")" == llms.txt ]]; do
    echo "$sha only refreshes llms.txt; looking at its parent"
    sha="$parent"
done

url="$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/workflows/ci.yaml/runs" \
    -f head_sha="$sha" -f branch=main -f event=push -f status=success -f per_page=1 \
    -q '.workflow_runs[0].html_url // empty')" ||
    answer false "could not look up CI runs for $sha; running CI"

[[ -n "$url" ]] || answer false "no passing main CI run for $sha; running CI"
answer true "CI passed on main for $sha: $url"
