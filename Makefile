.PHONY: ci ci-e2e ci-all hooks build release fixtures clean gc gc-incremental gc-build-dirs complexity quality clippy complexity-clippy llvm-lines deps-check cargo-chef cargo-chef-plan cargo-chef-cook

PARALLEL ?= 4

# `make gc` (and `make build`, which runs it first) prunes stale build output.
# GC_DAYS: age after which unused target/ output goes. GC_DOCKER_KEEP: cap on
# the Docker build cache (least recently used layers go first).
# scripts/gc-incremental.sh also reads GC_INCREMENTAL_KEEP / GC_INCREMENTAL_MAX_MB;
# scripts/gc-build-dirs.sh reads GC_BUILD_KEEP (newest builds kept per unit, 3).
GC_DAYS        ?= 14
GC_DOCKER_KEEP ?= 40GB

# Toolchain images paws ci/docker pulls directly (see docs/ROADMAP.md's
# "Base image version policy") -- kept as an explicit allowlist rather than
# any blanket `docker image prune -a`/`system prune`, since this machine's
# Docker daemon is shared with other, unrelated projects (their images/
# volumes/containers must never be touched by paws's own cleanup).
PAWS_IMAGES := \
	rust:1-bookworm \
	golang:1-bookworm \
	node:lts-trixie \
	oven/bun:1-debian \
	astral/uv:python3.13-trixie-slim \
	eclipse-temurin:21-jdk-jammy

build: gc
	cargo build --workspace

# The CI gate, run locally before pushing. `ci` is the "build, test, lint"
# job of .github/workflows/ci.yaml step for step (keep the two in sync);
# `ci-e2e` is the "paws ci end-to-end (dagger)" job via the same script CI
# calls. `ci-all` is both: what the required checks and a release run.
ci:
	cargo fetch --locked
	cargo build --workspace
	cargo test --workspace
	cargo clippy --workspace --all-targets
	./scripts/check-dagger-callsites.sh
	@if cargo deny --version >/dev/null 2>&1; then cargo deny check; else echo "cargo-deny not installed, CI will run it; install with: cargo install cargo-deny --locked"; fi

ci-e2e:
	cargo build -p paws-cli
	./scripts/ci-e2e.sh all

ci-all: ci ci-e2e

# Installs .githooks/pre-push into this checkout's .git/hooks, so every push
# runs `make ci` (and `make ci-e2e` when Docker and dagger are available).
# Copies the file rather than setting core.hooksPath; re-run after it changes.
hooks:
	install -m 0755 .githooks/pre-push "$$(git rev-parse --git-path hooks)/pre-push"
	@echo "installed pre-push hook (PAWS_PREPUSH_E2E=0 skips the dagger legs)"


release:
	cargo build --workspace --release

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

complexity-clippy:
	cargo clippy --workspace --all-targets -- -W clippy::cognitive_complexity -W clippy::too_many_lines

cargo-chef:
	@cargo install --locked cargo-chef >/dev/null 2>&1 || cargo install --locked cargo-chef --force >/dev/null 2>&1 || true

cargo-chef-plan: cargo-chef
	@mkdir -p .cargo/chef
	cargo chef prepare --recipe-path .cargo/chef/recipe.json

cargo-chef-cook: cargo-chef
	@mkdir -p .cargo/chef
	cargo chef cook --release --recipe-path .cargo/chef/recipe.json

llvm-lines:
	@cargo install --locked cargo-llvm-lines >/dev/null 2>&1 || cargo install --locked cargo-llvm-lines --force >/dev/null 2>&1 || true
	cargo llvm-lines --all-targets

deps-check:
	@if cargo deny --version >/dev/null 2>&1; then cargo deny check; else echo "cargo deny not installed; install with: cargo install cargo-deny --locked"; fi
	@if cargo machete --version >/dev/null 2>&1; then cargo machete; else echo "cargo machete not installed; install with: cargo install cargo-machete --locked"; fi
	@if cargo udeps --version >/dev/null 2>&1; then cargo udeps --workspace --all-targets; else echo "cargo udeps not installed; install with: cargo install cargo-udeps --locked"; fi

quality: clippy complexity-clippy

complexity: quality llvm-lines deps-check

# Runs the full fixture gauntlet (scripts/run-fixtures.sh) for real, through
# Dagger, against every example under examples/ -- depends on release so
# it's always exercising the binary the gauntlet's failure/success claims
# are actually about. Override concurrency with `make fixtures PARALLEL=8`.
fixtures: release
	PARALLEL=$(PARALLEL) ./scripts/run-fixtures.sh

# Hygiene, never fails: cargo-sweep for stale target/ output, a cap on
# incremental dirs, cargo 1.100's per-crate build dirs (which cargo-sweep 0.8
# misses), and the Docker build cache. Never prunes volumes, containers or
# images -- this Docker daemon is shared with other projects (see `clean`).
gc: gc-incremental gc-build-dirs
	@if command -v cargo-sweep >/dev/null; then \
		cargo sweep --time $(GC_DAYS) >/dev/null || true; \
	else \
		echo "gc: cargo-sweep is not installed (cargo install cargo-sweep --locked)"; \
	fi
	@if docker info >/dev/null 2>&1; then \
		docker builder prune -f --max-used-space $(GC_DOCKER_KEEP) >/dev/null || true; \
	else \
		echo "gc: Docker is not running; build cache not pruned"; \
	fi

gc-incremental:
	@scripts/gc-incremental.sh

gc-build-dirs:
	@GC_DAYS=$(GC_DAYS) scripts/gc-build-dirs.sh

# Reclaims disk space `make fixtures` (or any real paws ci/docker run)
# accumulates: Dagger's own internal build cache (freed by recreating its
# engine container -- it's stateless from paws's point of view and
# auto-recreates on next `dagger`/`paws` invocation, so this is safe even
# though the container shows as "running"), the host Docker daemon's
# build cache, and paws's own pulled toolchain images specifically (see
# $(PAWS_IMAGES) above) -- never a blanket prune, since other projects'
# images/volumes/containers may share this same Docker daemon. Every step
# is best-effort (`-` prefix): a container/image that's already gone is
# not a failure.
clean:
	@echo "Removing the Dagger engine container (frees its internal build cache; auto-recreates on next use)..."
	-docker rm -f $$(docker ps -aq --filter "name=^dagger-engine-") 2>/dev/null
	@echo "Pruning the host Docker daemon's build cache..."
	-docker builder prune -f
	@echo "Removing paws's own pulled toolchain images..."
	-docker rmi $(PAWS_IMAGES) 2>/dev/null
	@echo "done."
