#!/usr/bin/env sh
# Installs the latest (or a pinned) `paws` release binary for the current
# platform to ~/.local/bin. Mirrors `actions/paws-up`'s own install logic
# (the CI equivalent) - kept here as a single reusable, non-CI script so a
# repo's local dev setup (e.g. `mbround18/helm-charts`' `make install-paws`)
# doesn't have to duplicate the OS/arch-detection + download logic itself.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/mbround18/paws/main/scripts/install.sh | sh
# Pin a version:
#   PAWS_VERSION=v0.0.1-prerelease.18 curl -fsSL .../install.sh | sh
# Check the archive's build-provenance attestation before unzipping it
# (needs the `gh` CLI, logged in; fails if the release has no attestation):
#   PAWS_VERIFY=1 curl -fsSL .../install.sh | sh
set -eu

verify="${PAWS_VERIFY:-0}"
case "$verify" in
  0|1) ;;
  *)
    echo "PAWS_VERIFY must be 0 or 1, got: $verify" >&2
    exit 1
    ;;
esac
if [ "$verify" = 1 ] && ! command -v gh >/dev/null 2>&1; then
  echo "PAWS_VERIFY=1 needs the gh CLI (https://cli.github.com) to check the attestation, and it is not on PATH" >&2
  exit 1
fi
# An older gh fails the check itself with "unknown command" or "unknown flag",
# which would read as a bad archive.
if [ "$verify" = 1 ]; then
  case "$(gh attestation verify --help 2>&1 || true)" in
    *--signer-workflow*) ;;
    *)
      echo "PAWS_VERIFY=1 needs a newer gh CLI: this one ($(gh --version | head -n 1)) has no \`gh attestation verify --signer-workflow\`. Update it (https://cli.github.com) and try again. Nothing was downloaded or installed." >&2
      exit 1
      ;;
  esac
fi

os=""
case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  MINGW*|MSYS*|CYGWIN*) os=windows ;;
  *)
    echo "Unsupported OS: $(uname -s)" >&2
    exit 1
    ;;
esac

arch=""
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  arm64|aarch64) arch=aarch64 ;;
  *)
    echo "Unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

case "$os" in
  linux)
    # Auto-detect musl vs gnu rather than assuming - a plain uname can't
    # tell you this, but the presence of musl's loader can.
    libc=gnu
    if ls /lib/ld-musl-*.so.1 >/dev/null 2>&1; then
      libc=musl
    fi
    target="${arch}-unknown-linux-${libc}"
    exe_name="paws"
    ;;
  macos)
    target="${arch}-apple-darwin"
    exe_name="paws"
    ;;
  windows)
    target="x86_64-pc-windows-gnu"
    exe_name="paws.exe"
    ;;
esac
echo "Resolved target: $target"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

version="${PAWS_VERSION:-}"
if [ -z "$version" ]; then
  # `/releases/latest` skips prereleases, and paws is pre-1.0 (every
  # release so far is one) - and `/releases` itself (list every release)
  # turned out, verified directly and repeatably, to 504 specifically for
  # this repo (not GitHub API generally: same call against a different
  # repo, and paws's own `/tags`/`/git/refs/tags` endpoints, all worked
  # fine) - some backend issue with this repo's release-listing response
  # specifically, not this script or a network problem. `/tags` (confirmed
  # newest-first, same order `gh release list --limit 1` relies on) gets
  # the same answer via a working endpoint instead. `--retry` covers
  # ordinary transient network flakiness any install script should expect.
  # Fetched to a temp file first, not piped straight into `grep -m1` -
  # grep exiting after its first match closes the pipe while curl is
  # still writing the rest of the response body, which curl reports as a
  # spurious "Failure writing output to destination" even though the
  # version was already resolved correctly by then.
  curl -fsSL --retry 3 --retry-delay 2 \
    "https://api.github.com/repos/mbround18/paws/tags?per_page=1" \
    -o "$tmp_dir/tags.json"
  version="$(grep -m1 '"name"' "$tmp_dir/tags.json" | sed -E 's/.*"name": *"([^"]+)".*/\1/')"
  if [ -z "$version" ]; then
    echo "Could not resolve the latest paws release" >&2
    exit 1
  fi
fi
echo "Resolved version: $version"

version_no_v="${version#v}"
archive="paws-${version_no_v}-${target}.zip"
url="https://github.com/mbround18/paws/releases/download/${version}/${archive}"
echo "Downloading: $url"

install_dir="${PAWS_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$install_dir"

curl -fsSL -o "$tmp_dir/$archive" "$url"

# Opt-in provenance check, before anything from the archive is unpacked or
# run. Fails closed: releases from before the release workflow started
# attesting have no attestation, and are rejected rather than installed.
if [ "$verify" = 1 ]; then
  echo "Verifying build provenance of $archive"
  if ! gh attestation verify "$tmp_dir/$archive" --repo mbround18/paws \
      --signer-workflow mbround18/paws/.github/workflows/release.yaml; then
    echo "Attestation check failed for $archive ($version): it has no valid build-provenance attestation from mbround18/paws, either because it was modified or because $version predates attested releases. Not installing it. Set PAWS_VERSION to an attested release, or unset PAWS_VERIFY." >&2
    exit 1
  fi
fi

unzip -o -j "$tmp_dir/$archive" -d "$install_dir" >/dev/null
chmod +x "$install_dir/$exe_name"

echo "Installed $exe_name to $install_dir"
case ":$PATH:" in
  *":$install_dir:"*) ;;
  *)
    echo "Note: $install_dir is not on your PATH - add it, e.g.:"
    echo "  export PATH=\"$install_dir:\$PATH\""
    ;;
esac

# Sanity check before trusting this install - same "verify it actually
# runs, not just that the download succeeded" standard the release
# pipeline itself holds every binary to.
"$install_dir/$exe_name" --version
