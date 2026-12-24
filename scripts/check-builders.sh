#!/usr/bin/env bash
# Builds a real project with each builder image `paws ci` ships but ci.yaml
# never exercises: ESP32, Tauri (Linux and Android) and Flatpak. paws carries
# those Dockerfiles inside its binary, so PAWS_BIN must be built from the tree
# being checked. .github/workflows/builders.yaml runs one leg per runner;
# locally the images need several GB each.
#
# Usage: scripts/check-builders.sh [esp32|tauri-linux|tauri-android|flatpak]...
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
paws="${PAWS_BIN:-$repo_root/target/debug/paws}"
if [[ ! -x "$paws" ]]; then
    echo "error: $paws not found -- run 'cargo build -p paws-cli' first" >&2
    exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Copies a fixture out of the repo and enters it: inside, cargo takes it for a
# stray member of paws's own workspace.
in_copy() {
    cp -r "$repo_root/examples/$1" "$work/$2"
    cd "$work/$2"
}

leg_esp32() { (in_copy esp32-fixture esp32 && "$paws" ci --toolchain esp32); }
leg_tauri_linux() { (in_copy tauri-fixture tauri-linux && "$paws" ci --toolchain tauri); }
leg_flatpak() { (in_copy flatpak-fixture flatpak && "$paws" ci --toolchain flatpak); }

# `paws ci --toolchain tauri-android` expects a committed src-tauri/gen/android.
# Generate it in the container instead of committing some 50 scaffold files:
# paws runs a project's `lint` script before the build.
leg_tauri_android() {
    (
        in_copy tauri-fixture tauri-android
        jq '.scripts.lint = "tauri android init --ci"' package.json >package.json.new
        mv package.json.new package.json
        "$paws" ci --toolchain tauri-android
    )
}

legs=("$@")
[[ ${#legs[@]} -gt 0 ]] || legs=(esp32 tauri-linux tauri-android flatpak)

for leg in "${legs[@]}"; do
    fn="leg_${leg//-/_}"
    if ! declare -F "$fn" >/dev/null; then
        echo "error: unknown leg '$leg'" >&2
        exit 2
    fi
    echo "==> check-builders: $leg"
    "$fn"
done
