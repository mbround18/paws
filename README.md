<p align="center">
  <img src="./docs/assets/paws.webp" alt="logo" width="400rem" height="400rem">
</p>

# paws

**Run-anywhere CI/CD pipelines, built on [Dagger](https://dagger.io), shipped as a single Rust
binary.**

`paws` runs the same build/test/audit/release pipeline whether it's executing inside GitHub
Actions or on your laptop. No YAML lock-in, no "works in CI but not locally" — one binary, one
set of commands, everywhere.

[![CI](https://github.com/mbround18/paws/actions/workflows/ci.yaml/badge.svg?branch=main)](https://github.com/mbround18/paws/actions/workflows/ci.yaml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

## Why

Most CI setups tie your build logic to your CI provider's YAML dialect. Debugging a failing
check usually means pushing a commit and waiting, because there's no easy way to reproduce the
exact pipeline locally. `paws` exists to remove that dependency: every subcommand is a normal CLI
program that runs the same way on your machine as it does in CI, built on
[Dagger](https://dagger.io) for portable, cacheable container execution rather than
provider-specific scripting.

## What it does

| Command | What it does |
| --- | --- |
| `paws init` | Install the `dagger` CLI, which most other subcommands need on `PATH` |
| `paws ci` | Build, lint, and test a project in any of 14 toolchains — Rust, Node, Python, Go, Java, Kotlin, Ruby, PHP, .NET, Elixir, Tauri (desktop + Android), Flatpak, or ESP32 firmware. Rust and Tauri builds take `paws run`'s container flags too (`--apt`, `--env`, `--cache`, `--export`), build from the repo filtered by `.gitignore`, and follow a Tauri app to its Cargo workspace root |
| `paws run` | Run your own commands in a container — an image or a toolchain's, optional apt packages, env passthrough, named cache volumes, `--export` of a result directory back to the host — against the repo filtered by `.gitignore` on the host, so a local run sees what a fresh CI checkout sees |
| `paws semver` | Compute the next version from PR labels, branch name, or an explicit bump; `--push` tags and pushes it |
| `paws docker` | Build/tag/publish a container image to docker.io, ghcr.io, and (natively) any other registry |
| `paws changelog` | Generate a `CHANGELOG.md` entry from commit/PR history between two refs; `--commit` writes it back to the repo |
| `paws audit` | Run a security/compliance scanner suite and summarize the findings |
| `paws provision` | Install multiple toolchains (Rust, Node, Python, ...) concurrently, not one at a time |
| `paws docs` | Build workspace documentation |
| `paws release` | Cross-compile, smoke-test, package, and publish a release binary for Linux, Windows, and macOS; `sign` and `verify` releases with your own SSH key |
| `paws helm` | Lint, package, and publish Helm chart(s) as a real `index.yaml` repo |
| `paws assign` | Assign an issue or PR to its `CODEOWNERS`: PRs by the files they change, issues by the catch-all `*` rule |

Run `paws --help` or `paws <command> --help` for the full flag reference.

## Status

Early and actively developed — pre-1.0, versions like `0.0.1-prerelease.N`. The core subcommands
work and are tested against real fixtures and a real Dagger engine, not just unit tests, but the
surface is still growing. See [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md) for exactly what's
verified where.

## Installation

Prebuilt binaries are published as prereleases on the
[Releases page](https://github.com/mbround18/paws/releases) for Linux (x86_64/aarch64, glibc and
musl), Windows (x86_64), and macOS (x86_64/aarch64) — still pre-1.0, so expect breaking changes
between prereleases. Pick whichever of these fits how you're using `paws`:

### Local install script (recommended for local dev)

Detects your OS/arch, downloads the matching binary, and puts it on `PATH` (`~/.local/bin` by
default) — the same logic `actions/paws-up` uses in CI, as a standalone script:

```sh
curl -fsSL https://raw.githubusercontent.com/mbround18/paws/main/scripts/install.sh | sh
```

Pin a version, or change the install directory, via env vars:

```sh
PAWS_VERSION=v0.0.1-prerelease.18 PAWS_INSTALL_DIR=/usr/local/bin \
  curl -fsSL https://raw.githubusercontent.com/mbround18/paws/main/scripts/install.sh | sh
```

This is also the pattern to wire into a downstream repo's own `Makefile`/setup docs — see
[`mbround18/helm-charts`'s `make install-paws`](https://github.com/mbround18/helm-charts/blob/main/Makefile)
for a real example.

### GitHub Actions

`actions/paws-up` installs `paws` and (by default) runs `paws init` to install `dagger` too —
most subcommands need both:

```yaml
- uses: mbround18/paws/actions/paws-up@main
- run: paws ci --toolchain rust
```

| Input | Default | Description |
| --- | --- | --- |
| `version` | `latest` | Pin a specific release, e.g. `v0.0.1-prerelease.18`, or `action-ref` to install the release matching the action's own pinned tag or SHA, instead of tracking the newest one. |
| `github-token` | `${{ github.token }}` | Token used to query/download the release — override if the default token's rate limit is a problem. |
| `install-dagger` | `true` | Set to `false` to skip `paws init` (e.g. a self-hosted runner that already has `dagger` on `PATH`). |
| `verify` | `false` | Set to `true` to check the archive's build-provenance attestation with `gh attestation verify` before unzipping it. Releases without an attestation fail the step. |

**Pinning in release pipelines.** `@main` follows this repo's `main` branch, and `version: latest`
follows the newest release, prereleases included. Pinning only the action (`@<sha>`) still
downloads the latest binary (the action warns about this). In any job that holds publish
credentials (registry tokens, a `contents: write` token), pin the action and make the binary
follow it:

```yaml
- uses: mbround18/paws/actions/paws-up@<commit-sha> # v0.0.1-prerelease.56
  with:
    version: action-ref # the release tagged at that commit; or an explicit tag
```

`action-ref` fails on a branch ref such as `@main`, and on a commit with no release tag. A future
major release will make it the default; see
[`actions/paws-up/README.md`](actions/paws-up/README.md#pinning-in-release-pipelines).

Pin the install script the same way: fetch it from a tag rather than `main`, and set `PAWS_VERSION`.

To also check the binary's build-provenance attestation, set `verify: "true"` on `paws-up`, or
`PAWS_VERIFY=1` for the install script (needs a recent `gh` CLI). Releases from before attestations were
added have none and fail the check; see
[`actions/paws-up`](actions/paws-up/README.md#verifying-the-binary).

<details>
<summary><strong>From source</strong> (only if you're building/modifying <code>paws</code> itself — see <a href="#contributing--development">Contributing / development</a>)</summary>

Needs a [Rust toolchain](https://rustup.rs):

```sh
git clone https://github.com/mbround18/paws.git
cd paws
cargo install --path crates/paws-cli
```

</details>

### Cache volumes and a full disk

`--cache` volumes (and the cargo registry / `target/` volumes `paws ci` mounts) live in the
Dagger engine, and the engine's default garbage collector keeps 20% of its disk free. Below
that it prunes everything it can after every run, cache volumes included, so a warm `target/`
never reaches the next build. `paws` measures the engine's disk before each run and prints a
`cache: the Dagger engine's disk has N% free …` line when that is the case. Free disk, or lower
`minFreeSpace` in the engine's gc settings (`~/.config/dagger/engine.json`, see
[Dagger's engine configuration](https://docs.dagger.io/configuration/engine)) and restart the
engine.

### Build cache on GitHub Actions

A few additional knobs are available to control cache saves and artifacts:

- PAWS_CACHE_MAX_BYTES: maximum archive size (bytes) to attempt to upload to the Actions cache. Default: 104857600 (100 MiB). If the packed engine-state exceeds this, `paws` skips uploading to avoid 413 errors and excessive memory use.
- PAWS_UPLOAD_ARTIFACT: when set to `1` or `true` in a GitHub Actions job, `paws` will copy the compressed engine-state archive to `$GITHUB_WORKSPACE/paws-artifacts/` so the workflow can upload it as a normal workflow artifact (useful for debugging oversized archives).
- PAWS_ARTIFACT_FILENAME: optional filename template for the copied artifact (defaults to `artifact-engine_state-{timestamp}.tar.zst`).

These defaults are conservative to avoid hitting provider limits; set them from your workflow if you want to store larger archives as artifacts for debugging or long-term storage.


Dagger keeps its cache in the engine's own volume, which a fresh runner does not have, so
`paws` archives that volume into the Actions cache and restores it on the next run. Two
things about that are worth knowing, because the archive is large (several GB on a real
project):

- **Restores happen on every run; saves only on a push.** A pull-request run restores and
  builds but does not pay to pack and upload the volume, which otherwise costs more than
  the build it is meant to save and burns through GitHub's 10 GB per-repository cache
  budget. Set `PAWS_CACHE_SAVE` to change it:

  | Value | Behaviour |
  | --- | --- |
  | unset, or `auto` | Save on `push`, `workflow_dispatch` and `schedule` runs; skip on pull requests. |
  | `always` / `1` | Save on every run. For a pipeline that is testing caching itself. |
  | `never` / `0` | Never save. Restores still happen. |

- **One save per workflow run.** Every job of a run resolves the same cache key, so the
  first job to claim it saves and the rest say so and move on. Saves are keyed per run and
  restored by the prefix they share, so the cache follows the repository instead of
  freezing at whatever the first run ever stored.

### Rust compiler cache (sccache)

`paws ci --toolchain rust` and `paws run --toolchain rust` can run cargo through
[sccache](https://github.com/mozilla/sccache) backed by any S3-compatible bucket, so a fresh runner reuses compiled crates instead of
rebuilding them. It is off unless the environment has `SCCACHE_BUCKET` **and**
`SCCACHE_AWS_ACCESS_KEY_ID`/`SCCACHE_AWS_SECRET_ACCESS_KEY`; without them (a fork's pull request,
say) the build is the ordinary uncached one. The generic `AWS_*` variables are never read, so
deploy credentials don't end up in a container that runs `build.rs` and tests. `--no-sccache`
turns it off regardless, and `paws release` never uses it. Credentials reach the container only
as Dagger secrets, and a failed sccache download only costs the cache, never the build. Setup, including a read-only
key for pull requests, is in [docs/guides/rust-sccache.md](docs/guides/rust-sccache.md).

### After installing

Most subcommands also need the `dagger` CLI on your `PATH` — run `paws init` to install it
(or see https://docs.dagger.io/install for other options). `actions/paws-up` already does this
for you unless `install-dagger: false` is set.

## Quickstart

```sh
# Compute the next version — works fully offline, no dagger needed
paws semver --base v1.0.0 --prefix v --branch main
# -> v1.0.1

# Compute it, push it as an annotated tag (attributed to "paws-bot" by
# default), AND create the matching GitHub Release with auto-generated
# notes — replacing a hand-rolled `git tag && git push && gh release
# create` CI step. Needs $GITHUB_TOKEN/$GH_TOKEN + $GITHUB_REPOSITORY/
# $GITHUB_SHA (already set in GitHub Actions) — no local git identity or
# worktree required.
paws semver --branch main --push

# Attach built files to that release. Files are checked before the tag is
# created, and the release stays a draft until every upload is done, so
# releases/latest never points at a release missing its files.
paws semver --branch main --push --asset dist/addon.xpi --asset dist/updates.json

# If an upload failed, the tag already exists; finish that release instead
# of cutting another version. Pass every file again.
paws release upload-assets --tag v1.0.1 --asset dist/addon.xpi --asset dist/updates.json

# Sign a release before anyone can download it: stage it as a draft in CI,
# then rebuild, compare and sign on your own machine. See
# docs/guides/signed-releases.md for the setup.
paws semver --branch main --push --asset dist/addon.xpi --draft
paws release sign --tag v1.0.1 --key ~/.ssh/release --publish
paws release verify --tag v1.0.1

# On a push to main, this automatically looks up the merged PR for that
# commit and honors its major/minor/patch label (configurable via
# --major-label/--minor-label/--patch-label) — no need to thread
# `github.event.pull_request.labels` through yourself, since that context
# doesn't exist on a push event anyway. Falls back to branch-name inference,
# then patch, if there's no labeled PR. Pass --labels explicitly to override
# auto-detection (e.g. from a pull_request-triggered workflow).

# Build and test a project
paws ci --toolchain rust

# Resolve how a container image would be built/tagged/pushed
paws docker --image ghcr.io/you/app --version 1.0.0

# Actually publish (needs $DOCKER_TOKEN/$GHCR_TOKEN and the matching
# --dockerhub-username/--ghcr-username, or their $DOCKERHUB_USERNAME/
# $GHCR_USERNAME env fallbacks)
DOCKER_TOKEN=*** paws docker --image you/app --with-latest --dockerhub-username you

# Label the image and pass build args (OCI labels are how a registry links a
# package back to its repository)
paws docker --image you/app \
  --label org.opencontainers.image.source=https://github.com/you/app \
  --label org.opencontainers.image.revision="$GITHUB_SHA" \
  --build-arg GITHUB_SHA="$GITHUB_SHA"
# A matching compose service's `build.args` are read too, with Compose's
# interpolation (`${VAR:-default}`, `$$`, ...) against the environment;
# --build-arg overrides them per key

# Pass a credential to the build as a secret, not a build arg (build args land
# in the image history). Read it in the Dockerfile with
#   RUN --mount=type=secret,id=npm_token NPM_TOKEN="$(cat /run/secrets/npm_token)" npm ci
# Only the variable's name is passed to Dagger; $NPM_TOKEN must be set.
paws docker --image you/app --build-secret npm_token=env:NPM_TOKEN

# Build several images out of one Dockerfile in a single run - one --image
# per --target, in order. They build against one engine, so whatever the
# stages share (a builder stage, the compile inside it) is built once for
# all of them instead of once per `paws docker` process
paws docker --image you/cli,you/server --target cli,server

# Also publish to a private registry / Artifactory / anything else beyond
# docker.io+ghcr.io (needs $<REGISTRY>_TOKEN, e.g. $MYCO_JFROG_IO_TOKEN
# for myco.jfrog.io - built natively through Dagger, not gh-reusable,
# which only knows how to authenticate to docker.io/ghcr.io)
MYCO_JFROG_IO_TOKEN=*** paws docker --image you/app --with-latest \
  --registries myco.jfrog.io --registry-username myco.jfrog.io=you

# Lint every Helm chart in the repo
paws helm

# Publish them as a real chart repo (needs $GITHUB_TOKEN/$GH_TOKEN) —
# per-chart GitHub Release + index.yaml, so `helm repo add` just works
GITHUB_TOKEN=*** paws helm --publish --repository you/your-charts

# See who CODEOWNERS would assign PR #42 to, without assigning anyone
GITHUB_TOKEN=*** paws assign --repository you/app --number 42 --dry-run
```

### Auto-assigning issues and PRs

GitHub has no default-assignee setting, and `CODEOWNERS` on its own only requests reviews. Drop
this into any repo with a `CODEOWNERS` file and new issues and PRs get assigned to their owners
(teams and emails are skipped, since GitHub can't assign them; anything already assigned is left
alone unless you pass `--force`):

```yaml
name: Auto assign
on:
  issues:
    types: [opened]
  # `pull_request_target` so PRs from forks get a token that can assign. Safe here: the job
  # never checks out PR code, and `paws assign` reads CODEOWNERS from the default branch.
  pull_request_target:
    types: [opened]
permissions:
  contents: read
  issues: write
  pull-requests: write
jobs:
  assign:
    runs-on: ubuntu-latest
    steps:
      - uses: mbround18/paws/actions/paws-up@main
        with:
          install-dagger: "false"
      - run: paws assign --skip-bots
        env:
          GITHUB_TOKEN: ${{ github.token }}
```

See [`specs/001-paws-core-cli/quickstart.md`](specs/001-paws-core-cli/quickstart.md) for a full,
subcommand-by-subcommand walkthrough with real example output.

## Language / stack support

`paws ci --toolchain <x>` accepts fifteen values today: `rust`, `node`, `python`, `ansible`, `go`,
`java`, `kotlin`, `ruby`, `php`, `dotnet`, `elixir`, `tauri`, `tauri-android`, `flatpak`, and
`esp32`.
`paws ci --help` prints that list from the same registry the dispatch itself reads
(`paws_core::TOOLCHAINS`), so it is always current — this paragraph is the summary, `--help` is
the source of truth.

Each toolchain detects its own project layout rather than needing extra flags: Node across all
four major package managers (npm, yarn, pnpm, bun) with Vite/Next.js framework detection and
automatic Playwright e2e handling, `uv`-based Python, Maven vs Gradle for Java, the Ruby test
runner (`rake` vs `rspec`), and whether a PHPUnit or `Microsoft.NET.Test.Sdk` suite exists at all
before trying to run one. `ansible` covers both shapes an Ansible repo comes in — a `uv`-managed
control repo (`ansible-galaxy install -r requirements.yml`, `ansible-lint`, then
`ansible-playbook --syntax-check` per playbook, all under `uv run`) and a bare role/collection
repo with no Python packaging, which gets `ansible-core` and `ansible-lint` installed into the
image instead. Molecule scenarios are detected and named, but not run: molecule drives a real
container per role, and a Dagger build has no Docker daemon to hand it — run those as a separate
job on a Docker-enabled runner. ### Toolchain versions

`paws` reads the version file your ecosystem already uses, so `paws ci` builds
against the same toolchain a local build does — no extra configuration:

| Toolchain | Files read (in order) |
| --- | --- |
| `rust`, `esp32` | `rust-toolchain.toml`, `rust-toolchain`, `.tool-versions` |
| `node`, `tauri` | `.nvmrc`, `.node-version`, `.tool-versions` |
| `python`, `ansible` | `.python-version`, `.tool-versions` |
| `go` | `go.mod`'s `go` directive, `.go-version`, `.tool-versions` |
| `ruby` | `.ruby-version`, `.tool-versions` |
| `php`, `dotnet`, `elixir`, `java`, `kotlin` | their conventional file, `.tool-versions` |

Precedence, highest first:

1. `--toolchain-version` on the command line
2. the ecosystem's own version file
3. `paws.toml`
4. paws's built-in default

For `node` the version picks the `node:<version>` image, and `nvm` aliases
(`lts/*`, `lts/iron`) work too; with nothing pinned it is `node:lts-trixie`.
Bun projects build in the Bun image whatever the Node version.

A native version file deliberately outranks `paws.toml`: `rustup` and `nvm`
already obey those files, so if `paws` disagreed, `paws ci` would build against
a different compiler than `cargo build` in the same directory. Every run prints
what it resolved and why:

```
$ paws ci --toolchain rust
ci: rust 1.90.0 (rust-toolchain.toml)
```

### `paws.toml`

Optional, and only needed for toolchains with no native version file — or to
pin the tools `paws` itself installs and runs:

```toml
[toolchains]
ruby = "3.3.0"
dotnet = "9.0"

[tools]
dagger = "0.18.10"    # what `paws init` installs
semgrep = "1.99.0"    # scanner images `paws audit` runs
```

Unpinned, `paws init` installs the dagger release this paws version was tested
with. Either way it checks the download against that release's `checksums.txt`
and refuses to install on a mismatch. Pin `dagger` here to keep the engine fixed
across paws upgrades.

A `[release.signing]` section sets up `paws release sign`; see
[signed releases](docs/guides/signed-releases.md).

`paws docker` and `paws helm` are stack-agnostic —
they work from a `Dockerfile`/`docker-compose.yml` or a `charts/*/Chart.yaml` layout respectively,
regardless of what language the project underneath is written in. See
[`docs/ROADMAP.md`](docs/ROADMAP.md) for the full target stack list (JVM, Go, .NET, mobile, and
more) and an honest read of what's actually built versus planned. See
[`docs/mbround18.md`](docs/mbround18.md) for a per-repo tracker of real-world adoption across the
author's own public repos.

## Contributing / development

Architecture, crate layout, CI internals, and the reasoning behind non-obvious decisions live in
[`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md) and [`docs/adr/`](docs/adr/README.md). Start there
if you're looking to build or modify `paws` itself rather than just use it.

## License

[MIT](LICENSE) © MBRound18
