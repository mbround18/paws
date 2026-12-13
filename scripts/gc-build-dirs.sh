#!/usr/bin/env bash
# Prune cargo 1.100+'s per-crate build dirs (target/<profile>/build/<crate>/<hash>),
# which cargo-sweep 0.8 does not understand: drop any <hash> dir whose newest
# file is older than GC_DAYS days. Each profile is pruned under cargo's own
# build locks, so a running build is skipped, never disturbed. Hygiene: always
# exits 0.
#   scripts/gc-build-dirs.sh [--dry-run]
# TODO(shared): replace with the mbr-gen template's build-dir pass once its spec lands.
set -u
days=${GC_DAYS:-14}
dry=${1:-}
target=${CARGO_TARGET_DIR:-target}

prune() { # $1 = profile build dir; runs while holding the profile lock
  local build=$1 freed=0 d kb
  while IFS= read -r d; do
    # Keep the dir if anything inside it changed within the window.
    [[ -n $(find "$d" -newermt "-${days} days" -print -quit 2>/dev/null) ]] && continue
    kb=$(du -sk "$d" | cut -f1); freed=$((freed + kb))
    [[ $dry == --dry-run ]] || rm -rf -- "$d"
  done < <(find "$build" -mindepth 2 -maxdepth 2 -type d 2>/dev/null)
  [[ $dry == --dry-run ]] || find "$build" -mindepth 1 -maxdepth 1 -type d -empty -delete 2>/dev/null
  (( freed >= 1024 )) && echo "gc: $([[ $dry == --dry-run ]] && echo would free || echo freed) $((freed / 1024)) MiB in $build"
  return 0
}
export -f prune; export days dry

[[ -d $target ]] || exit 0
command -v flock >/dev/null || { echo "gc: flock not found; build dirs not pruned"; exit 0; }
for build in "$target"/*/build "$target"/*/*/build; do
  [[ -d $build ]] || continue
  cmd=(bash -c 'prune "$1"' _ "$build")
  for lock in "${build%/build}"/.cargo-{lock,build-lock,artifact-lock}; do
    [[ -e $lock ]] && cmd=(flock -n "$lock" "${cmd[@]}")
  done
  [[ ${cmd[0]} == flock ]] || continue   # no cargo lock: not a cargo build dir
  "${cmd[@]}" || echo "gc: ${build%/build} is building; build dirs not pruned"
done
exit 0
