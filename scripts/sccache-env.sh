#!/usr/bin/env bash
# sccache for paws's own CI jobs, which run cargo directly on the runner.
#
#   scripts/sccache-env.sh          set up: install sccache and turn it on
#   scripts/sccache-env.sh summary  append sccache's stats to the job summary
#
# Set-up is a no-op (one note, exit 0) unless SCCACHE_BUCKET and both
# SCCACHE_AWS_ACCESS_KEY_ID and SCCACHE_AWS_SECRET_ACCESS_KEY are non-empty,
# so a fork's pull request, a Dependabot run or a release build, none of which
# is given a key, builds exactly as before. The generic AWS_* variables are
# never read: a job's deploy credentials must not switch this on or end up in
# the cache server. With the keys, it installs the pinned sccache release
# (checked against its published SHA-256), starts the server with the S3
# settings, handing it the keys as AWS_ACCESS_KEY_ID/... in the server
# process's environment only, and writes RUSTC_WRAPPER/CARGO_INCREMENTAL to
# $GITHUB_ENV. The credentials stay in this step and the server process
# (never in $GITHUB_ENV); later cargo steps only talk to the server. If the
# server is gone by then, SCCACHE_IGNORE_SERVER_IO_ERROR makes them compile
# locally rather than fail.
#
# Every failure (no build for the architecture, download, checksum mismatch,
# unpacking, server start) prints one note, installs nothing and exits 0, the
# same as the install inside `paws ci --toolchain rust`'s container.
#
# Reads: SCCACHE_AWS_ACCESS_KEY_ID, SCCACHE_AWS_SECRET_ACCESS_KEY,
# SCCACHE_AWS_SESSION_TOKEN (optional), SCCACHE_BUCKET, SCCACHE_ENDPOINT,
# SCCACHE_REGION (default us-east-1), SCCACHE_S3_KEY_PREFIX,
# SCCACHE_S3_RW_MODE (READ_ONLY for pull requests). Outside GitHub Actions it
# prints the variables to export instead of writing $GITHUB_ENV.
#
# The version and checksums match crates/paws-rust/src/sccache.rs, which
# installs the same release inside `paws ci --toolchain rust`'s container; a
# test there fails if the two drift.
set -euo pipefail

SCCACHE_VERSION=v0.21.0
INSTALL_DIR="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sccache-${SCCACHE_VERSION}"
BIN="$INSTALL_DIR/sccache"

summary() {
  # Never fails the job: stats are informational.
  if [ "${RUSTC_WRAPPER:-}" != "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "sccache: not in use for this job"
    return 0
  fi
  local stats
  stats="$("$BIN" --show-stats 2>&1 || true)"
  echo "$stats"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
      echo "### sccache (${GITHUB_JOB:-job}, ${SCCACHE_S3_RW_MODE:-READ_WRITE})"
      echo '```'
      echo "$stats"
      echo '```'
    } >>"$GITHUB_STEP_SUMMARY"
  fi
}

setup() {
  if [ -z "${SCCACHE_AWS_ACCESS_KEY_ID:-}" ] || [ -z "${SCCACHE_AWS_SECRET_ACCESS_KEY:-}" ]; then
    echo "sccache: no S3 credentials for this run (fork PR, release or local); building without it"
    return 0
  fi
  if [ -z "${SCCACHE_BUCKET:-}" ]; then
    echo "sccache: SCCACHE_BUCKET not set; building without it"
    return 0
  fi

  local target sha
  case "$(uname -m)" in
    x86_64)
      target=x86_64-unknown-linux-musl
      sha=178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80
      ;;
    aarch64 | arm64)
      target=aarch64-unknown-linux-musl
      sha=3665b29aa28a6bf40eb13cbc559a0597822d3cf6c868015de1dacd8372266918
      ;;
    *)
      echo "sccache: no ${SCCACHE_VERSION} build for $(uname -m); building without it"
      return 0
      ;;
  esac

  if [ ! -x "$BIN" ]; then
    local name="sccache-${SCCACHE_VERSION}-${target}" work
    work="$(mktemp -d)"
    if ! curl -fsSL --retry 3 -o "$work/$name.tar.gz" \
      "https://github.com/mozilla/sccache/releases/download/${SCCACHE_VERSION}/$name.tar.gz"; then
      echo "sccache: download failed; building without it"
      rm -rf "$work"
      return 0
    fi
    # A mismatch means the asset is not the one pinned: never run it.
    if ! echo "$sha  $work/$name.tar.gz" | sha256sum -c - >/dev/null 2>&1; then
      echo "sccache: checksum mismatch for $name; building without it"
      rm -rf "$work"
      return 0
    fi
    if ! { tar -xzf "$work/$name.tar.gz" -C "$work" &&
      mkdir -p "$INSTALL_DIR" &&
      install -m 0755 "$work/$name/sccache" "$BIN"; }; then
      echo "sccache: unpacking failed; building without it"
      rm -rf "$work" "$BIN"
      return 0
    fi
    rm -rf "$work"
  fi

  export SCCACHE_REGION="${SCCACHE_REGION:-us-east-1}"
  # The server outlives this step (the runner reaps it at the end of the
  # job), so it must not idle out between steps.
  export SCCACHE_IDLE_TIMEOUT=0
  "$BIN" --stop-server >/dev/null 2>&1 || true
  # The keys go to the server process only, under the names sccache reads;
  # any generic AWS_* already in this environment is dropped for it.
  local creds=(
    AWS_ACCESS_KEY_ID="$SCCACHE_AWS_ACCESS_KEY_ID"
    AWS_SECRET_ACCESS_KEY="$SCCACHE_AWS_SECRET_ACCESS_KEY"
  )
  if [ -n "${SCCACHE_AWS_SESSION_TOKEN:-}" ]; then
    creds+=(AWS_SESSION_TOKEN="$SCCACHE_AWS_SESSION_TOKEN")
  fi
  if ! env -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN \
    -u AWS_PROFILE "${creds[@]}" "$BIN" --start-server; then
    echo "sccache: server did not start against the bucket; building without it"
    return 0
  fi

  local env_file="${GITHUB_ENV:-/dev/stdout}"
  {
    echo "RUSTC_WRAPPER=$BIN"
    echo "CARGO_INCREMENTAL=0"
    echo "SCCACHE_IGNORE_SERVER_IO_ERROR=1"
  } >>"$env_file"
  echo "sccache: ${SCCACHE_VERSION} on (${SCCACHE_S3_RW_MODE:-READ_WRITE})"
}

case "${1:-setup}" in
  setup) setup ;;
  summary) summary ;;
  *)
    echo "usage: $0 [setup|summary]" >&2
    exit 2
    ;;
esac
