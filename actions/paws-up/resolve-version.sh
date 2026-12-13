#!/usr/bin/env bash
# Resolves paws-up's `version` input to what the install step should fetch,
# and prints it on stdout: a release tag, or `latest`.
#
#   INPUT_VERSION      the `version` input: `latest`, `action-ref`, or a tag
#   ACTION_REF         ${{ github.action_ref }}: the ref this action was
#                      invoked at (`v1.2.3`, a commit SHA, `main`, or empty
#                      for a local `uses: ./actions/paws-up`)
#   ACTION_REPOSITORY  ${{ github.action_repository }}
#   GH_TOKEN           for the tag lookup when ACTION_REF is a commit SHA
#
# `github.action_ref` is only reliable when passed through `env:` (it is
# empty inside `run:` for composite actions, actions/runner#2473). If
# paws-up is wrapped in another composite action, the runner reports the
# *outer* action's ref and repository; ACTION_REPOSITORY is checked so that
# case fails instead of resolving someone else's ref.
set -euo pipefail

repo="mbround18/paws"
version="${INPUT_VERSION:-latest}"
ref="${ACTION_REF:-}"
action_repo="${ACTION_REPOSITORY:-}"

is_tag() { printf '%s' "$1" | grep -Eq '^v[0-9]'; }
is_sha() { printf '%s' "$1" | grep -Eq '^[0-9a-f]{40}$'; }

# Prints the highest v* tag pointing at commit $1, or nothing. Stable tags
# win over prereleases on the same commit (sort -V alone would put
# `v1.0.0` before `v1.0.0-rc.1`).
tags_at_commit() {
  local sha="$1" tags="" ok="" i stable
  for i in 1 2 3 4; do
    # $sha is validated as 40 lowercase hex by the caller, so it is safe to
    # embed in the jq filter.
    if tags="$(gh api --paginate "repos/${repo}/tags?per_page=100" \
      --jq ".[] | select(.commit.sha == \"${sha}\") | .name")"; then
      ok=1
      break
    fi
    echo "Retrying tag lookup ($i/4)..." >&2
    sleep $((i * 3))
  done
  if [ -z "$ok" ]; then
    echo "::error::version: action-ref: could not list ${repo} tags to resolve commit ${sha}" >&2
    return 1
  fi
  tags="$(printf '%s\n' "$tags" | grep -E '^v[0-9]' || true)"
  [ -z "$tags" ] && return 0
  stable="$(printf '%s\n' "$tags" | grep -v -- '-' || true)"
  if [ -n "$stable" ]; then
    printf '%s\n' "$stable" | sort -V | tail -n 1
  else
    printf '%s\n' "$tags" | sort -V | tail -n 1
  fi
}

case "$version" in
  action-ref)
    if [ -n "$action_repo" ] && [ "$action_repo" != "$repo" ]; then
      echo "::error::version: action-ref needs paws-up to be used directly, but the runner reports the action as ${action_repo}@${ref} (paws-up nested inside another composite action reports the outer action's ref). Set version to an explicit tag instead." >&2
      exit 1
    fi
    if [ -z "$ref" ]; then
      echo "::error::version: action-ref could not read the action's ref (a local 'uses: ./actions/paws-up' has none). Pin the action to a tag or commit SHA, or set version to an explicit tag." >&2
      exit 1
    fi
    if is_tag "$ref"; then
      echo "Using paws ${ref} from the action ref" >&2
      printf '%s\n' "$ref"
    elif is_sha "$ref"; then
      tag="$(tags_at_commit "$ref")"
      if [ -z "$tag" ]; then
        echo "::error::version: action-ref: no v* release tag of ${repo} points at commit ${ref}. Pin the action to a released commit, or set version to an explicit tag." >&2
        exit 1
      fi
      echo "Using paws ${tag} (tag at action commit ${ref})" >&2
      printf '%s\n' "$tag"
    else
      echo "::error::version: action-ref: the action ref '${ref}' is a branch (or short SHA), which does not identify a release. Pin the action to a tag (@vX.Y.Z) or a full commit SHA, or set version to an explicit tag." >&2
      exit 1
    fi
    ;;
  latest)
    if [ "$action_repo" = "$repo" ] && { is_tag "$ref" || is_sha "$ref"; }; then
      echo "::warning title=paws-up binary not pinned::paws-up is pinned to ${ref}, but version: latest still installs the newest paws release (prereleases included). Set 'version: action-ref' (or an explicit tag) to install the binary matching the action ref. A future major release will make action-ref the default." >&2
    fi
    printf 'latest\n'
    ;;
  *)
    printf '%s\n' "$version"
    ;;
esac
