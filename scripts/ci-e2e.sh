#!/usr/bin/env bash
# The `ci-e2e` job of .github/workflows/ci.yaml, as one script that CI and
# `make ci-e2e` both call, so a leg that fails in CI fails the same way
# locally first. Each leg runs the debug `paws` binary (PAWS_BIN overrides)
# against its fixture under examples/, through a real Dagger engine.
#
# Usage: scripts/ci-e2e.sh [all|rust|node|python|python-no-tests|coverage]...
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
paws="${PAWS_BIN:-$repo_root/target/debug/paws}"
if [[ ! -x "$paws" ]]; then
    echo "error: $paws not found -- run 'cargo build -p paws-cli' first" >&2
    exit 2
fi

in_fixture() { cd "$repo_root/examples/$1"; }

leg_rust() { (in_fixture rust-fixture && "$paws" ci --toolchain rust); }
leg_node() { (in_fixture node-fixture && "$paws" ci --toolchain node); }
leg_python() { (in_fixture python-fixture && "$paws" ci --toolchain python); }

# A project with no pytest and no tests must build and skip the test step,
# not fail on a tool it never asked for. Asserting the message (not just the
# exit code) keeps a silently-skipped real test suite from passing too.
leg_python_no_tests() {
    (
        in_fixture python-no-tests-fixture
        output="$("$paws" ci --toolchain python)"
        echo "$output"
        grep -q "no tests to run" <<<"$output"
    )
}

# specs/004-rust-coverage/quickstart.md §4: cargo llvm-cov must measure a real
# gap (the fixture has one deliberately untested branch), so the TOTAL
# region coverage must be strictly between 0% and 100%.
leg_coverage() {
    (
        in_fixture rust-coverage-fixture
        output="$("$paws" ci --toolchain rust --coverage)"
        echo "$output"
        total_line="$(grep -E '^TOTAL' <<<"$output" | head -1)"
        if [[ -z "$total_line" ]]; then
            echo "::error::no TOTAL line in cargo llvm-cov output"
            exit 1
        fi
        # Columns: Filename Regions "Missed Regions" Cover ... -- "Missed
        # Regions" is two tokens, so the region Cover% is field 4.
        cover_pct="$(awk '{print $4}' <<<"$total_line" | tr -d '%')"
        echo "region coverage: ${cover_pct}%"
        awk -v pct="$cover_pct" 'BEGIN { exit !(pct > 0 && pct < 100) }' || {
            echo "::error::expected coverage strictly between 0% and 100%, got ${cover_pct}%"
            exit 1
        }
    )
}

legs=("$@")
[[ ${#legs[@]} -eq 0 || "${legs[0]}" == all ]] && legs=(rust node python python-no-tests coverage)

for leg in "${legs[@]}"; do
    fn="leg_${leg//-/_}"
    if ! declare -F "$fn" >/dev/null; then
        echo "error: unknown leg '$leg'" >&2
        exit 2
    fi
    echo "==> ci-e2e: $leg"
    "$fn"
done
