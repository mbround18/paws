# Development guide

Architecture, crate layout, CI/release internals, and contributor-facing detail. For "what is
`paws` and how do I use it," see the top-level [`README.md`](../README.md). For what language/
stack support is planned versus already wired, see [`docs/ROADMAP.md`](ROADMAP.md).

## Origin

`paws` is a full rebuild, not an extension, of [gh-reusable](https://github.com/MBRound18/gh-reusable)'s
reusable-workflow library — `gh-reusable` is inspiration and, for logic being ported for real
parity (`rustBuildAndTest`, `pythonBuildAndTest`, etc.), a reference to read directly rather than
reimplement from memory, never a runtime dependency `paws` calls into or relies on. That repo's
`specs/002-reusable-rust-pipeline/` spec (copied here under `specs/`) is the original inspiration
for a first-class Rust pipeline contract, but `paws` takes the idea in a different direction
entirely: instead of adding Rust as one more supported language inside a TypeScript-orchestrated
system, the orchestrator itself is Rust, and every language `paws` supports gets built natively —
see `docs/ROADMAP.md`'s "Current coverage" for the running tally of what's been fully ported off
`gh-reusable` versus still calling into it (as of 2026-08-19, nothing does, for any subcommand).

## Layout

- `crates/paws-cli` — thin binary crate: parses `Cli` and dispatches to `paws-cli-core`, except
  `mcp serve` which it dispatches to `paws-mcp` directly (kept out of `paws-cli-core` to avoid a
  build-graph cycle, since `paws-mcp` itself depends on `paws-cli-core`).
- `crates/paws-cli-core` — the actual `clap`-based subcommand definitions (`ci`, `docker`, `semver`,
  `audit`, `docs`, `mcp`, `llms`, `workflow`, ...) and their `run_*` implementations; the
  narrative/user-facing layer, split out of the binary so `paws-mcp` can call the same functions
  directly instead of shelling out to the `paws` binary. Also owns `action_metadata.rs` (GitHub
  Actions manifests embedded at compile time via `include_str!`, so they're readable even when
  `paws` runs inside a consumer repo, not paws's own checkout).
- `crates/paws-mcp` — MCP server (stdio transport) exposing every `paws-cli-core` subcommand
  (including `actions`, the GitHub Actions metadata lookup) as an MCP tool. See `docs/ROADMAP.md`'s
  "MCP + llms.txt" and "CI/CD onboarding for consumer repos" sections.
- `crates/paws-core` — shared contract types (defaults, pipeline config shapes).
- `crates/paws-dagger` — wraps the `dagger` CLI. Deliberately **not** built on the
  `dagger-sdk` Rust crate yet — Dagger's own README marks that SDK experimental and
  "not for anything mission-critical." Pipeline logic goes through this crate so the
  day the SDK is trustworthy, only this crate needs to change. As of 2026-08-19, **no
  subcommand calls into `gh-reusable`'s Dagger module at all anymore** — `docker` and
  `audit` were the last two (see below and `crates/paws-audit`'s own notes), both dropped
  the same day. Every subcommand — `ci` (`node`/`python`/`rust`/`tauri`/`tauri-android`/
  `flatpak`), `docker`, `release`, `semver`, `helm`, `audit` — builds native
  `paws-dagger::core` pipelines now, zero runtime dependency on `gh-reusable` being
  reachable at all. `docker` dropped it first: `dockerRelease` (a `gh-reusable` Dagger
  Function) used to build+tag+push docker.io/ghcr.io; `paws-docker`'s own
  `Container.withRegistryAuth`/`Container.publish` calls do that natively now, the same
  primitives already used for arbitrary registries (Artifactory, private registries — see
  below). `paws ci` streams a running pipeline's output live by
  default (`core_streaming`, `dagger core --progress=plain`) instead of buffering everything and
  dumping it all at the end — verified directly that `dagger core`'s default renderer writes
  nothing at all to a redirected/piped stdout until the pipeline finishes (it redraws in place via
  cursor-repositioning escapes, which only makes sense on a real TTY — exactly the situation a
  GitHub Actions log is in). `--silent` (`paws ci --toolchain ... --silent`) falls back to the old
  captured-then-printed-once behavior for callers that want quiet logs.
- `crates/paws-semver` — native Rust port of `actions/semver` (no `dagger` CLI needed).
  The pilot crate for eventually evaluating `dagger-sdk`. `paws semver` auto-detects PR labels
  (2026-08-19) when `--labels` isn't given: `fetch_pr_labels_for_commit` calls GitHub's "list
  pull requests associated with a commit" endpoint (`GET
/repos/{owner}/{repo}/commits/{sha}/pulls`) to find the merged PR for the current commit and
  reads its labels — closes the same gap `gh-reusable`'s original `tagger.yaml` had, where
  `--pr-labels-csv` was always empty because `github.event.pull_request` doesn't exist on the
  `push` event a merge-to-main actually fires. Best-effort: any lookup failure (no associated
  PR, network error) falls through to branch-name/patch inference rather than failing the
  command. Verified for real against `mbround18/steamcmd-bases`'s live commit history (`GET
.../commits/928835d/pulls` correctly resolved PR #17).
- `crates/paws-environment` (new, 2026-08-19) — normalizes CI-provider context (owner/repo,
  commit sha, ref, token) behind one `CiContext` type instead of subcommands hand-reading
  `GITHUB_*` env vars at each call site. GitHub Actions is the only implemented provider
  (`CiContext::detect`); it's shaped so a GitLab CI provider can be added later as another
  branch without touching callers. Also hosts `push_tag` — creates an annotated git tag (via
  GitHub's `git/tags` + `git/refs` APIs, no local git identity/worktree needed), pushes it
  (attributed to a `paws-bot` identity by default), then creates the matching GitHub Release
  with auto-generated notes (`git/releases`, `Release {tag}` title convention). This is the
  full replacement for `gh-reusable`'s `tagger.yaml`, which did both steps
  (`git tag && git push` then `gh release create --generate-notes`) — a bare tag push alone
  would have been an incomplete port. First consumer: `paws semver --push`. Verified for real
  against the `git/tags`/`git/refs`/`releases` REST endpoints on a throwaway repo — same
  request/response shape the Rust code sends/expects, tag and release created and cleaned up.
- `crates/paws-audit` — native Rust port of the audit/compliance aggregation logic
  (language detection, scanner selection, finding normalization/aggregation). Running the
  actual `semgrep`/`gitleaks` containers is native too now (2026-08-19,
  `scanner_json_pipeline_args`/`scanner_exit_code_pipeline_args`, through `paws-dagger`
  directly) — `paws audit` was the last subcommand depending on `gh-reusable`'s Dagger
  module at all, so `paws` has zero runtime dependency on it left. Ported byte-for-byte
  from `runSemgrepScanner`/`runGitleaksScanner` (same images, same commands, same
  empty-output fallback) — real catch along the way: `dagger core`'s `--args` value is
  comma/CSV-parsed, and the scan scripts' embedded `"` (needed for the JSON fallback
  content) broke that parser, so the script is written to a file (`with-new-file`) and run
  as `sh <path>` instead of inlined into `--args`. Verified for real, end to end, through
  the actual `paws audit` CLI against a real fixture with genuine findings in both
  scanners (a Stripe key, an `eval()` call) — not just the clean/no-findings case. A
  broader scanner catalog (the 95+ scanners `audit-mcp`
  <https://github.com/mbround18/audit-mcp> already knows how to run, across every
  language) is a deliberate, separate future expansion, not this pass's scope —
  `audit-mcp`'s own execution engine (a direct Docker API client, not Dagger) isn't reused
  as-is either way, since routing all container execution through Dagger is a hard
  invariant here (`docs/adr/0001`); what's reused is its scanner-catalog shape.
- `crates/paws-docker` — native Rust port of `docker-facts`/`docker-release`'s resolution
  logic (compose discovery, tag generation, push gating); has a real e2e test suite that
  builds `examples/`' fixtures against an actual Docker daemon, including a BuildKit-only
  fixture. Building and publishing also go natively through `paws-dagger` now (2026-08-19)
  — `docker-build` + `Container.withRegistryAuth` + `Container.publish`, one `dagger core`
  call per tag (`native_publish_pipeline_args`/`build_only_pipeline_args`) — not a
  `gh-reusable` Dagger Function call. This is what makes arbitrary registries (Artifactory,
  a private registry — anything beyond docker.io/ghcr.io, which `dockerRelease` had no way
  to authenticate to at all) work: `paws docker --registries myco.jfrog.io
--registry-username myco.jfrog.io=you` reads the token from a derived env var
  (`registry_token_env_var` — e.g. `$MYCO_JFROG_IO_TOKEN`), same shape as the existing
  `DOCKER_TOKEN`/`GHCR_TOKEN` convention, and publishes it the same way docker.io/ghcr.io
  do. docker.io/ghcr.io still gracefully skip (not error) on missing credentials, matching
  `dockerRelease`'s old behavior; an explicit `--registries` entry with no matching
  `--registry-username` fails loudly instead — a registry silently getting dropped from a
  real publish is exactly the failure mode a real, reproduced bug this same session
  surfaced for `--registries` (it used to replace `dockerRelease`'s default `docker.io`
  registry outright instead of adding to it), so this errs toward loud instead of quiet.
  Verified for real against a live local registry (`registry:2` + htpasswd auth): build and
  registry auth both succeeded through the actual `paws docker` CLI end to end, not just the
  underlying `dagger` calls in isolation.
- `crates/paws-provision` — concurrent toolchain provisioning (`tokio::JoinSet`-based),
  aggregating per-ecosystem install results without one failure hiding another's. Real
  installers shell to `rustup`/`corepack`/`uv`; `paws ci` uses this internally (FR-015), rather
  than a sequential setup loop. `paws ci` provisions only the ecosystem behind its
  `--toolchain`, never every ecosystem whose marker files happen to sit in the repo — a
  `Cargo.toml` next to a `pyproject.toml` must not drag `uv` into a Rust build. And because
  `ci`'s real work happens inside Dagger containers, an installer binary that isn't on PATH
  (`paws_provision::MissingInstaller`) is reported and skipped there, while `paws provision`,
  which was asked to install, still fails on it.
- `crates/paws-docs` — thin wrapper around `cargo doc --workspace --no-deps`; doesn't need the
  `dagger` CLI at all.
- `crates/paws-release` — cross-target build + smoke-test + package (`zip`) + GitHub Release
  publish. Build and smoke-test both route through `paws-dagger::core` (moduleless `dagger core`
  pipelines against `./builders/*` Dockerfiles) — never a direct `docker`/`cross` spawn, so
  `paws release` needs nothing beyond the `dagger` CLI. Only the GitHub REST API calls (plain
  HTTPS, no process spawn) and packaging (`zip`, a host utility, not a second build backend)
  fall outside that seam. The `signing` module (`paws release sign`/`verify`) is the other
  exception: it runs on a developer's machine, and rebuilds with the project's own
  `[release.signing]` command, `git` and `ssh-keygen`. The signature format and its check belong
  to the shared `mbr-release-signing` crate; paws never reads the private key.
- `crates/paws-node` — native multi-package-manager Node support: detects npm/yarn/pnpm/bun
  (lockfile-first, falling back to `package.json`'s `packageManager` field) and Vite/Next.js
  frameworks, and builds the `dagger core` pipeline `paws ci --toolchain node` runs. No `dagger`
  CLI dependency itself — it only produces the argument list `paws-dagger::core` executes. Also
  detects Playwright e2e projects (`@playwright/test` in `package.json`'s dependencies, or a
  `playwright.config.{ts,js,mjs,cjs}` file present — a fresh `create-playwright` scaffold has
  empty `scripts`, so config/dependency presence is the only reliable signal) and appends
  `npx playwright install --with-deps` then `npx playwright test` onto the same pipeline
  `dagger_pipeline_args` builds — additive to, not a replacement for, whatever `build`/`test`/
  `lint` scripts the project also has, since a real app commonly has its own unit tests *and* a
  Playwright e2e suite in the same `package.json`. No `xvfb` involved and none needed — verified
  directly, end to end, against a real `create-playwright` scaffold
  (`examples/playwright-fixture`): `--with-deps` handles every system dependency (fonts, X11/GTK
  libs) itself via its own internal `apt-get` calls. `xvfb` only matters for `headed`/non-default
  display configurations, which this pipeline doesn't attempt to support.
- `crates/paws-tauri` — Tauri desktop-app support, layered on `paws-node` (a Tauri project is a
  Node project with `src-tauri/tauri.conf.json`). Doesn't reimplement the frontend-then-Rust build
  ordering itself — Tauri's own CLI already sequences that via `tauri.conf.json`'s
  `beforeBuildCommand`. Builds against `builders/tauri-linux/Dockerfile` (Rust + Node + the
  GTK/WebKit libs Tauri's Linux backend needs), embedded into the binary via `include_str!` and
  written into the build context at runtime through `paws_core::ContainerOptions` — a plain
  repo-relative path would resolve against the _target_ repo `paws ci` is running in, not
  `paws`'s own source tree, since `paws` (unlike `paws-release`, which only ever builds itself)
  is meant to run from anywhere. The context is the host directory filtered by `.gitignore`
  (never a raw mount, so a checkout's `target/` and `node_modules/` stay home), and
  `paws_tauri::layout` sends the parent Cargo workspace root when the app is a member of one
  (`ui/` under a root `Cargo.toml`), running `tauri build` from the app's subdirectory. The
  same `--apt`/`--setup`/`--env`/`--cache`/`--exclude`/`--export` flags `paws run` takes apply
  here, and to `--toolchain rust`. The pipeline runs `lint` and `test` before `tauri build`, so
  a cheap failure costs a minute instead of the release build. Note that cache volumes only
  persist while the engine's disk stays above Dagger's 20% free-space GC floor;
  `paws_dagger::engine_disk_pressure_warning` reports when it does not (measured on a Fathom
  build: an 85%-full disk emptied the `target/` volume after every run, 641 crates rebuilt).
  Desktop (`--toolchain tauri`) is Linux-only for now. Mobile (`--toolchain
tauri-android`) builds against `builders/tauri-android/Dockerfile` (JDK 17 + Android SDK/NDK +
  Rust's Android cross targets), assuming the target repo already ran `tauri android init`
  (`src-tauri/gen/android` committed) — `paws` doesn't scaffold mobile projects itself. iOS has no
  builder image and isn't planned as one: `cargo tauri ios build` needs real Xcode/`xcodebuild`,
  which only runs under Apple's license on genuine macOS — see `docs/ROADMAP.md`.
- `crates/paws-python` — native port of `gh-reusable`'s real `pythonBuildAndTest` Dagger function
  (`packages/dagger-module/src/index.ts`): `uv sync --all-groups [--frozen] && uv build && uv run
pytest` against `astral/uv:python<version>-trixie-slim`, a plain `container from` pipeline (no
  dedicated `builders/*` Dockerfile needed, unlike Tauri). `uv`-based projects only
  (`pyproject.toml`) — that's what `gh-reusable` actually supports, no poetry/pipenv/pip path
  exists there to port. `--frozen` is only passed when `uv.lock` is committed, the same
  lockfile-optional-install fix `paws-node` needed for `npm ci`. The `pytest` step is
  conditional (`PythonProject::test_plan`) — `gh-reusable` ran it unconditionally, which fails
  any project that doesn't use pytest with ``Failed to spawn: `pytest` `` after a full sync and
  build. A project that declares pytest runs it; one with neither pytest nor tests builds and
  skips the step (`examples/python-no-tests-fixture`); one with tests but no declared pytest is
  an error raised before the container is built, since that combination is a mistake, not a
  project without tests.
- `crates/paws-ansible` — the Ansible toolchain behind `paws ci --toolchain ansible`. Runs on the
  same `astral/uv:python<version>-trixie-slim` image as `paws-python`, because an Ansible control
  repo pins `ansible-core`/`ansible-lint`/`molecule` through ordinary Python packaging: `uv sync
--all-groups [--frozen]`, `ansible-galaxy install -r requirements.yml` when the repo has one,
  `ansible-lint`, then one `ansible-playbook --syntax-check` per playbook (one invocation each, so
  a failure names the playbook that broke). A repo with no `pyproject.toml` at all — the shape
  Galaxy publishes roles and collections in — takes a second path that installs `ansible-core` and
  `ansible-lint` into the image and runs them directly, with no `uv run` prefix. Two things it
  deliberately does not do: it does not run Molecule (every scenario drives a real container per
  role and a Dagger build has no Docker daemon to give it — scenarios are detected and named in
  the log so CI can run them as a separate job on a Docker-enabled runner, rather than being
  silently skipped and looking green), and it refuses up front, before the container is built, on
  a `uv` project that pins no `ansible-lint`, the same call `paws-python` makes about a missing
  `pytest`. Detection is structural — `ansible.cfg`, a `playbooks/` directory, or a role with real
  task files — and the toolchain carries no markers, since `pyproject.toml` would otherwise report
  both `python` and `ansible` for one repo. Verified against `examples/ansible-fixture`.
- `crates/paws-ruby`, `crates/paws-php`, `crates/paws-dotnet`, `crates/paws-elixir` — the
  Ruby/PHP/.NET/Elixir toolchains behind `paws ci --toolchain ruby`/`php`/`dotnet`/`elixir`. Each
  is a detect-then-build-an-argument-list crate in the same shape as `paws-python`/`paws-go` (no
  `dagger` CLI dependency of its own; `paws-dagger::core` executes what they return) and each
  pulls a single public image rather than needing a `builders/*` one: `ruby:trixie`,
  `composer:2` (Composer's own image — the official `php:*-cli` ships no Composer at all),
  `mcr.microsoft.com/dotnet/sdk:10.0`, `elixir:otp-28`. All four are new native implementations,
  not ports — `gh-reusable` had only a `setupRuby` container-setup step and nothing at all for the
  other three. Detection is structural throughout: Rake-vs-RSpec from a `Rakefile`/`spec/`, a
  PHPUnit suite from `phpunit.xml`/`.dist`, a .NET test project from a real
  `Microsoft.NET.Test.Sdk` reference rather than a `*.Tests` name. See `docs/ROADMAP.md`'s
  "Ruby / PHP / .NET / Elixir" for the per-toolchain step sequences and why each is scoped the way
  it is.
- `crates/paws-rust` — native port of `gh-reusable`'s real `rustBuildAndTest` Dagger function
  (read directly for parity, not reimplemented from memory): `cargo fmt -- --check`, `cargo
clippy`, `cargo build --verbose`, `cargo test --verbose`, in that order, fail-fast. Runs
  against the plain `rust:1-bookworm` image (the same one every other `paws`-authored Dockerfile
  in this repo already uses) rather than `gh-reusable`'s toolchain-pin dance — verified directly
  that image doesn't ship `rustfmt`/`clippy` by default, so a `rustup component add` step comes
  first. This is what `paws` dogfoods itself with (`paws ci --toolchain rust` against `paws`'s
  own repo) — no `gh-reusable` dependency for `--toolchain rust` at all anymore.
- `crates/paws-flatpak` — Flatpak app support. Detects a manifest (a `.yml`/`.yaml`/`.json` file
  with a top-level `app-id:`/`id:` scalar, under `packaging/flatpak/`, `flatpak/`, or the repo
  root) and runs `flatpak-builder --build-only --force-clean` against it, via
  `builders/flatpak/Dockerfile` (`ubuntu:26.04` + `xvfb`; embedded + materialized at runtime, same
  fix as `paws-tauri`, same reason — `paws ci` runs from inside whatever target repo it's
  checking, not `paws`'s own source tree). The `with-exec` running `flatpak-builder` needs
  `--insecure-root-capabilities` (verified directly — `flatpak-builder`'s sandboxed build is a
  FUSE-backed rofiles overlay via bubblewrap, and neither `fuse3` nor a bare `--device /dev/fuse`
  are enough on their own, the mount fails with "Operation not permitted" without it; still
  entirely through Dagger, ADR-0001). `--build-only`, not a full bundle export: the base image
  switch (from Debian, whose `flatpak-builder 1.2.3` shells out to a now-removed standalone
  `appstream-compose` binary) fixed that specific missing-binary failure, but a full bundle still
  hits a separate, unresolved `appstreamcli compose` runtime difference under this pipeline's
  root context that a real GitHub-hosted runner (same versions, non-root) doesn't hit — not yet
  root-caused, so `--build-only` (already reliable) stays the supported scope rather than forcing
  an unresolved capability in. Verified for real, end to end, against a genuine app
  (`mbround18/oled-wallpaper`'s actual manifest, a heavy wgpu/winit GUI app) — not a synthetic
  fixture.
- `crates/paws-helm` — Helm chart lint/package support, wired as its own top-level `paws helm`
  command (not a `paws ci --toolchain`, matching `paws docker`/`paws release`'s convention of a
  separate command for a stack Dagger containerizes end to end rather than provisions a local
  toolchain for). Detects `charts/*/Chart.yaml` (a monorepo of charts, `mbround18/helm-charts`'s
  own layout) or a root `Chart.yaml` (a single-chart repo), and runs `helm lint` — plus `helm
package` with `--package` — against every chart it finds, via `builders/helm/Dockerfile`
  (Alpine + Helm's own official install script; embedded + materialized at runtime, same pattern
  as `paws-tauri`/`paws-flatpak`, for the same reason). Charts with local `file://` dependencies
  get `helm dependency build --skip-refresh` first, in a topologically-sorted order — plain
  alphabetical/discovery order gets a 2-level local dependency chain wrong (verified against a
  real one, `mbround18/helm-charts`'s own `bubbles-ttrpg` -> `mongo` -> `gitops-tools`), which is
  exactly the class of bug the source repo's own `tools/chart_tasks.py` worked around with an ad
  hoc recursive pre-build; `paws-helm` does it with a proper topological sort over the
  local-dependency graph instead. `--package`'s output directory is exported host-side the same
  way `paws-release::build_binary` exports a built binary. Verified for real, end to end, against
  actual charts pulled from `mbround18/helm-charts` (not just unit tests) — both a standalone
  chart (`gitops-tools`) and the `mongo` -> `gitops-tools` dependency-ordering + `--package` path.
  Deliberately narrow for this first cut: no `chart-releaser`/`gh-pages` publishing (a
  GitHub-App-token based mechanism, unrelated to registry auth — see `docs/ROADMAP.md`), and that
  repo's Python jobs are untouched (they don't fit `paws-python`'s fixed pipeline shape either).

## CI

The main jobs in `.github/workflows/ci.yaml`:

- **`test`** — `cargo build`/`cargo test --workspace`/`cargo clippy`/the SC-004 container-
  engine-call-site lint (`scripts/check-dagger-callsites.sh`, which also enforces
  [ADR-0001](adr/0001-route-container-execution-through-dagger.md)'s `docker`/`cross` rule).
  `cargo test --workspace` also runs `paws-docker`'s real-Docker-daemon e2e suite and
  `paws-provision`'s concurrency-timing test (SC-005) — no separate CI steps needed for either.
- **`build-paws`** — builds the debug `paws` binary once and uploads it; every job below that
  runs `paws` downloads that instead of compiling its own.
- **`ci-e2e`** — installs the real `dagger` CLI and runs `paws ci --toolchain rust`,
  `--toolchain node`, and `--toolchain python` end-to-end against `examples/rust-fixture`/
  `examples/node-fixture`/`examples/python-fixture` (FR-008), kept as its own job since it depends
  on external infrastructure (a Dagger engine, `gh-reusable` being reachable on GitHub) the fast
  unit-test job doesn't need.
- **`ci-e2e-languages`** — the same FR-008 rule for `--toolchain java`/`kotlin`/`ruby`/`php`/
  `dotnet`/`elixir`/`ansible`, one matrix leg per (toolchain, fixture) pair — ten of them, since
  `java` has two build systems plus the JDK-25 toolchain fixture to cover and `kotlin` has the
  mixed Java/Kotlin one. Matrixed rather than appended to `ci-e2e`'s step list because each leg is
  independent and individually slow (a cold Gradle or .NET run is minutes of image pull plus
  dependency resolution), so the job's wall clock is the slowest leg instead of their sum.
  `fail-fast: false` — one language's regression shouldn't hide another's. Gated to
  `pull_request` only (`if: github.event_name == 'pull_request'`), unlike `ci-e2e` above, which
  runs on every trigger including the release gate: these nine legs pull real dependencies from
  rubygems/packagist/nuget.org/hex.pm/PyPI at run time, and a release shouldn't be blocked by an
  outage at a registry it doesn't otherwise depend on. Not a latency decision — measured, the
  nine legs run in parallel at 0-1m each inside a 2-minute CI gate whose critical path is
  `paws ci end-to-end (dagger)` regardless. Inside a reusable workflow `github.event_name` is the
  *caller's* event, so that one condition covers pushes to main, `v*` tag pushes, and
  release.yaml's dispatch alike; every change reaches main via a PR where these already ran on
  the identical SHA (merges are fast-forwards), so nothing lands unverified.

Rust build caches are saved only by pushes to `main`; pull requests read them. `rust-cache` keys on
the root `Cargo.lock` itself, so `shared-key` stays a plain name.

`.github/workflows/builders.yaml` builds a real project with each image `ci.yaml` never touches
(`esp32`, `tauri-linux`, `tauri-android`, `flatpak`), every Monday and on pull requests that change
one of them. Run a leg locally with `scripts/check-builders.sh <name>`.

`main` is protected by a ruleset requiring the `build, test, lint` check before merge (no force
push, no deletion). The repo owner can always bypass it (break-glass); Renovate's GitHub App can
bypass it specifically when merging its own PRs, so its automerge (see `renovate.json`) is never
blocked by the ruleset itself — it's still gated on that same status check passing first, since
Renovate waits for required checks regardless of branch protection.

## Releases

`.github/workflows/release.yaml` triggers on any `v*` tag push (or manual dispatch). It first
looks for a passing `ci.yaml` run on `main` for the exact commit being released
(`scripts/main-ci-passed.sh`, which also looks past the `[skip ci]` commit that only refreshes
`llms.txt`). If there is none, it calls `ci.yaml` as a reusable workflow, so every release is gated
by the same checks as every other push. It then runs two jobs in parallel: `bootstrap` (builds a native `paws` binary once, uploaded as a build artifact) and
`build-builders`, a **matrix over each builder name** (one runner per builder, not all 7 on a
single runner — building them concurrently on one machine exhausted its disk) that builds
`builders/<name>/Dockerfile` and pushes it to both GHCR (`GHCR_TOKEN`) and Docker Hub
(`DOCKER_TOKEN`) via `docker buildx bake -f compose.yml --push`, both refs listed under
`build.tags` in `compose.yml` (see its header comment for two real, reproduced bugs this exact
shape works around — Compose's compose→bake translation silently drops a top-level `image:` field
whenever `build.tags` is also set, and `docker compose build --push` itself silently loaded images
locally instead of pushing on the runner's Compose version). It then re-verifies both pushes
actually landed (`docker buildx imagetools inspect`) as a belt-and-suspenders check given how
quietly both of those failed — instead of surfacing later as a confusing "image not found" in
`paws release`. Only once both jobs succeed
(`needs: [bootstrap, build-builders]`) does the per-target matrix start: each leg downloads
the bootstrapped binary and runs `paws release`, which _pulls_ the matching prebuilt image
(`prebuilt_image_candidate`/`remote_image_exists` in `crates/paws-release`/`crates/paws-dagger`)
rather than building any Dockerfile itself — deliberately pull-only, no local-build fallback, so a
`build-builders` failure fails loudly instead of silently getting papered over by every leg
quietly rebuilding its own copy. Each leg smoke-tests the binary, packages a `.zip`, and uploads
it to the tag's GitHub Release (`generate_release_notes: true`,
picking up merged PRs since the previous tag automatically), marked prerelease iff the tag
contains a `-` (semver convention).

That pull-only path only works for `paws`'s own repo, though — it needs a `build-builders` job
(and a `builders/` directory) to have already pushed the image being pulled. A target repo with
neither (e.g. `ark-manager-web`, which just wants `paws release` to replace its own
cargo-make + `auto shipit` release job) can instead pass `--local-build`: this materializes an
embedded generic Rust-Linux builder Dockerfile
(`write_generic_builder_dockerfile`/`GENERIC_LINUX_GNU_DOCKERFILE` in `crates/paws-release`,
literally the same file as `builders/linux-gnu/Dockerfile` — see that constant's doc comment) to a
temp dir and runs a local `dagger` `docker-build` against it, the same
embed-then-materialize-then-`docker-build` shape `paws-tauri` already uses for its own builder.
Scoped to `paws_release::local_build_targets()` (`x86_64-unknown-linux-gnu` and
`aarch64-unknown-linux-gnu` only) — no macOS/Windows generic builder exists yet, since nothing has
needed one. `--package`/`--binary-name` also both take a comma-separated list now (paired 1:1,
e.g. `--package agent,server --binary-name agent,server`), so a repo that ships more than one
binary per release (like `ark-manager-web`'s `agent` + `server`) gets them all packaged into one
archive instead of needing a separate `paws release` invocation per binary.

Every build and smoke test goes through `dagger core` (see `crates/paws-release` and
`builders/`) — `dagger`'s own multi-platform container execution (backed by the runner's QEMU
`binfmt_misc` registration) handles the aarch64 legs, and a Wine-enabled base image handles the
Windows one, so the CI job needs nothing beyond Rust + the `dagger` CLI (no `cross`, no
`docker/setup-qemu-action`, no separate Wine setup). A binary that builds but doesn't run never
reaches a GitHub Release: the smoke test runs before packaging/upload.

Current target matrix (`paws_release::known_targets()`): `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`,
`x86_64-pc-windows-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin` — see `builders/README.md`
for each one's Dockerfile. The first 5 were verified end-to-end in development (real build + real
execution, not just "it compiled"). The 2 macOS targets build real, verified Mach-O binaries
(`builders/macos/`, via osxcross, SDK fetched automatically and checksum-verified from
`joseluisq/macosx-sdks`) but aren't smoke-tested — no Mach-O execution environment is available to
`dagger`/Wine — so `paws release` builds and packages them while honestly reporting the smoke test
as skipped; see `builders/macos/README.md`.

## Reusable GitHub Actions

`./actions/*` holds composite GitHub Actions for consuming `paws` from other workflows —
`actions/paws-up` downloads a release binary for the runner, puts it on `PATH`, and runs `paws
init` to install the `dagger` CLI (`uses: mbround18/paws/actions/paws-up@main`). Composite rather
than Docker-based, for the same reason as `paws release`'s own build path (docs/adr/0001): a
Docker-based action runs inside a container, which would put `paws`'s own Dagger/Docker calls
behind an extra Docker-in-Docker layer. See `actions/paws-up/README.md` for inputs/outputs.

`paws init` (`crates/paws-dagger::install_cli`) downloads the `dagger` release archive for the
host from dagger's GitHub release and checks it against that release's `checksums.txt` before
extracting it; a mismatch or a missing entry fails closed and leaves any existing `dagger` alone.
The version is `[tools] dagger` from `paws.toml`, or `paws_dagger::DEFAULT_DAGGER_VERSION`, which
Renovate bumps through a regex customManager (security review S-11 replaced the unpinned `curl
https://dl.dagger.io/dagger/install.sh | sh`). The binary goes to `$HOME/.local/bin`, which is
appended to `$GITHUB_PATH` inside a GitHub Actions job; `ci.yaml` and `release.yaml` install
dagger the same way, by running `paws init` once `paws` is built. Extraction shells to `tar`, not
`dagger`/`docker`/`cross`, so it sits outside ADR-0001's scope — it installs the tool that ADR is
about, it doesn't execute a pipeline.

Note: `release.yaml`'s own bootstrap step still builds `paws` from source (`cargo build --release
-p paws-cli`) rather than using `paws-up`, deliberately — the very first release has nothing
to download yet, and building from source has no bootstrap-order dependency on a prior release
existing. `paws-up` is for other consumers of `paws`, not `paws`'s own release pipeline.

## Dependency updates

[Renovate](https://docs.renovatebot.com/) is configured via `renovate.json`: minor/patch updates
automerge once CI passes; major updates open a PR for manual review. 0.x packages (where a
"minor" bump isn't guaranteed backwards compatible under semver) are excluded from automerge.

## Examples / fixtures

`examples/` holds small, real fixture projects `paws`'s own tests and CI exercise
subcommands against — see [`examples/README.md`](../examples/README.md).

## Architecture decisions

Significant, trade-off-laden architectural decisions are recorded in
[`docs/adr/`](adr/README.md) as ADRs — e.g.
[0001](adr/0001-route-container-execution-through-dagger.md), why `paws release` routes
every build/smoke-test through `dagger core` instead of shelling to `docker`/`cross` directly.

## Principles

See [`.specify/memory/constitution.md`](../.specify/memory/constitution.md) for the project's
formal governing principles (one crate per domain, subprocess-first Dagger access, incremental
SDK adoption, parity testing, reliability/testability-first) and development workflow rules.

## Building from source

```sh
cargo build --workspace
cargo test --workspace
```

See [`specs/001-paws-core-cli/quickstart.md`](../specs/001-paws-core-cli/quickstart.md) for a
subcommand-by-subcommand usage walkthrough, including ones still routed through the interim
`paws-dagger` path.
