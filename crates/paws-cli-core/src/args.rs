//! The `clap` command-line surface: `Cli`, `Commands`, and one `*Args`
//! struct per subcommand.
//!
//! Split out of `lib.rs`, which held the whole CLI definition and every
//! `run_*` implementation in one 3,700-line file. These types are pure
//! declarations — they name flags, defaults and help text and contain no
//! behavior — so keeping them apart from the code that acts on them makes
//! both easier to read. They are re-exported from the crate root, so nothing
//! outside this crate changes.
//!
//! Every struct derives `Deserialize`/`JsonSchema` as well as `clap::Args`:
//! `paws-mcp` exposes each subcommand as an MCP tool by deserializing the
//! same type the CLI parses, so one definition drives both surfaces.

use clap::{Parser, Subcommand};
use paws_core::Toolchain;
use paws_semver::Increment;

/// Default values for `*Args` fields that carry a clap `default_value`
/// other than the field type's own `Default::default()`. `clap::Args`
/// applies these when a CLI flag is omitted; `serde::Deserialize` has no
/// equivalent unless each field also names one of these via
/// `#[serde(default = "...")]` — otherwise an MCP tool call that omits the
/// field (exactly as a CLI invocation omitting the flag would) fails
/// deserialization with "missing field", even though the CLI treats it as
/// optional. Every field below this fixes was found failing exactly that
/// way in `paws-mcp`'s own tests.
pub mod field_defaults {
    pub fn llms_txt() -> String {
        "llms.txt".to_string()
    }
    pub fn main_branch() -> String {
        "main".to_string()
    }
    pub fn canary() -> String {
        "canary".to_string()
    }
    pub fn major() -> String {
        "major".to_string()
    }
    pub fn minor() -> String {
        "minor".to_string()
    }
    pub fn patch() -> String {
        "patch".to_string()
    }
    pub fn paws_bot_name() -> String {
        "paws-bot".to_string()
    }
    pub fn paws_bot_email() -> String {
        "paws-bot@users.noreply.github.com".to_string()
    }
    pub fn dot() -> String {
        ".".to_string()
    }
    pub fn tmp() -> String {
        "tmp".to_string()
    }
    pub fn gh_pages() -> String {
        "gh-pages".to_string()
    }
    pub fn index_yaml() -> String {
        "index.yaml".to_string()
    }
    pub fn paws_cli_package() -> Vec<String> {
        vec!["paws-cli".to_string()]
    }
    pub fn paws_binary_name() -> Vec<String> {
        vec!["paws".to_string()]
    }
    pub fn github() -> String {
        "github".to_string()
    }
    pub fn paws_workflow_path() -> String {
        ".github/workflows/paws.yml".to_string()
    }
    pub fn changelog_path() -> String {
        paws_core::DEFAULT_CHANGELOG_PATH.to_string()
    }
}

/// What `paws --version` reports: the release this binary was built for (set
/// by `paws release` in the build container), or the crate version for a
/// build from source.
const VERSION: &str = match option_env!("PAWS_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// paws: run-anywhere CI/CD pipelines, backed by Dagger.
#[derive(Debug, Parser)]
#[command(name = "paws", version = VERSION, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Build and test a language target (node, rust, python, go, java, kotlin, ruby,
    /// php, dotnet, elixir, ansible, tauri, tauri-android, flatpak,
    /// esp32).
    Ci(CiArgs),
    /// Run your own commands in a container, the same way locally and in
    /// CI: an image (or a `--toolchain`'s), optional Debian packages, and
    /// the repo filtered by `.gitignore`. For the steps a fixed `paws ci`
    /// recipe doesn't cover.
    Run(RunArgs),
    /// Build and gate a container image the same way `docker-facts` + `docker-release` do.
    Docker(DockerArgs),
    /// Compute the next semantic version from PR labels or an explicit increment,
    /// matching `actions/semver`'s current behavior.
    Semver(SemverArgs),
    /// Install the `dagger` CLI (most other subcommands need it on PATH).
    Init(InitArgs),
    /// Run the audit/compliance scanner suite.
    Audit(AuditArgs),
    /// Build rustdoc; optionally publish it with --provider (github-pages
    /// implemented; cloudflare-pages/s3 recognized but not implemented yet).
    Docs(DocsArgs),
    /// Provision toolchains concurrently (rust, node, python, ...).
    Provision(ProvisionArgs),
    /// Lint (and optionally package) Helm chart(s) — `charts/*/Chart.yaml`
    /// or a root `Chart.yaml`.
    Helm(HelmArgs),
    /// Cross-target build, package, and publish a release binary to GitHub Releases.
    Release(ReleaseArgs),
    /// Model Context Protocol integration: expose every `paws` subcommand as
    /// an MCP tool, calling the same Rust code the CLI calls — not a CLI
    /// subprocess proxy.
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Generate `llms.txt`, a machine-readable summary of `paws`'s own
    /// tooling surface (see <https://llmstxt.org>).
    #[command(subcommand)]
    Llms(LlmsCommand),
    /// Generate a starter CI workflow for a *consumer* repo: detects its
    /// ecosystem(s) and emits a workflow wiring in `paws-up` plus the
    /// matching `paws` subcommands.
    #[command(subcommand)]
    Workflow(WorkflowCommand),
    /// Credential helpers — mint tokens `paws` (or other tools) can use.
    #[command(subcommand)]
    Auth(AuthCommand),
    /// Publish a package to its registry (`--target rust-crate` for
    /// crates.io today).
    Publish(PublishArgs),
    /// Generate a `CHANGELOG.md` entry from commit/PR history between two
    /// refs — a `paws`-native replacement for `mbround18/auto` (and
    /// similar changelog actions), standalone so it can be run on its own
    /// (e.g. to preview an entry) or chained after `paws semver --push`.
    Changelog(ChangelogArgs),
    /// Reports which Dagger build-cache backend (`dagger-cloud`,
    /// `github-actions`, or none) `paws ci`/`paws docker` would select
    /// right now, and why — the same detection they use internally, not a
    /// separate guess. `--json` for scripting (e.g. a CI step asserting
    /// the expected backend actually activated, without grepping build log
    /// text for it).
    Cache(CacheArgs),
    /// Assign an issue or pull request to its owners from `CODEOWNERS`: a
    /// PR goes to the owners of the files it changes, an issue to the
    /// owners of the catch-all `*` rule. GitHub has no default-assignee
    /// setting, and `CODEOWNERS` alone only requests reviews.
    Assign(AssignArgs),
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Mint a GitHub App installation access token and print it to stdout
    /// (nothing else goes to stdout, so `TOKEN=$(paws auth github-app)`
    /// works as a shell capture) — the same mechanism
    /// `actions/create-github-app-token` provides as a separate Action,
    /// done natively so no extra CI step is needed. Every other `paws`
    /// subcommand that needs a GitHub token (`semver --push`, `helm
    /// --publish`, `release`, `llms generate --publish`) already picks up
    /// App auth automatically via the same `$GH_APP_CLIENT_ID`/
    /// `$GH_APP_PRIVATE_KEY` env vars — this subcommand exists for cases
    /// that want the raw token directly (e.g. handing it to another tool).
    GithubApp(GithubAppLoginArgs),
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct GithubAppLoginArgs {
    /// The GitHub App's Client ID (the `Iv23...`-style string). Falls back
    /// to $`GH_APP_CLIENT_ID`.
    #[arg(long)]
    #[serde(default)]
    pub client_id: Option<String>,
    /// The GitHub App's private key, PEM-encoded, given directly. Falls
    /// back to $`GH_APP_PRIVATE_KEY`. Mutually exclusive with
    /// --private-key-file in practice — if both are given, the file wins.
    #[arg(long)]
    #[serde(default)]
    pub private_key: Option<String>,
    /// Path to a file containing the GitHub App's private key. Falls back
    /// to $`GH_APP_PRIVATE_KEY_FILE`.
    #[arg(long)]
    #[serde(default)]
    pub private_key_file: Option<String>,
    /// "owner/repo" the App is installed on. Falls back to
    /// $`GITHUB_REPOSITORY`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
    /// Narrow the token to these permissions, as NAME=LEVEL (e.g.
    /// `--permission contents=write --permission packages=write`).
    /// Repeatable. Without it the token carries the App's own permissions.
    /// Either way the token only covers --repository.
    #[arg(long = "permission", value_name = "NAME=LEVEL")]
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Write/merge an MCP client config so `paws mcp serve` is discoverable.
    Setup(McpSetupArgs),
    /// Run the MCP server (stdio transport). Exposes every `paws` subcommand
    /// as an MCP tool by calling this crate's `run_*` functions directly.
    Serve(McpServeArgs),
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct McpSetupArgs {
    /// Which MCP client config to write/merge into: "claude-code" (default,
    /// project-local `.mcp.json`) or "claude-desktop" (global,
    /// platform-specific `claude_desktop_config.json`).
    #[arg(long)]
    #[serde(default)]
    pub client: Option<String>,
    /// Write `--no-publish` into the generated server entry, so the server
    /// never publishes, pushes or mutates anything (see `paws mcp serve
    /// --no-publish`). Off by default, which leaves today's behaviour.
    #[arg(long)]
    #[serde(default)]
    pub no_publish: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct McpServeArgs {
    /// Let publishing tools (release, docker, semver, assign, helm, docs,
    /// ci --publish-artifacts) publish, but only to this checkout's own
    /// repository: $`GITHUB_REPOSITORY`, else the cwd's `origin` remote. A
    /// call naming any other `repository` is refused. Also set by
    /// $`PAWS_MCP_PUBLISH=allow`.
    #[arg(long, conflicts_with = "no_publish")]
    #[serde(default)]
    pub allow_publish: bool,
    /// Never publish, push or mutate anything: release builds without
    /// uploading, docker never pushes, assign and semver only report, and
    /// helm --publish, docs --provider and ci --publish-artifacts are
    /// refused. Also set by $`PAWS_MCP_PUBLISH=deny`. With neither flag the
    /// server publishes as before and warns that a future major release will
    /// default to --no-publish.
    #[arg(long)]
    #[serde(default)]
    pub no_publish: bool,
}

#[derive(Debug, Subcommand)]
pub enum LlmsCommand {
    /// Generate `llms.txt` from this CLI's own `--help` metadata.
    Generate(GenerateArgs),
}

#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// Detect this repo's ecosystem(s) and generate a starter CI workflow.
    Generate(WorkflowGenerateArgs),
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct WorkflowGenerateArgs {
    /// Which CI origin to generate for. Only "github" is implemented today
    /// — more origins (e.g. "gitlab") are planned; this keys off the same
    /// idea as `paws_environment::Provider` (currently GitHub-only too)
    /// rather than a separate abstraction.
    #[arg(long, default_value = "github")]
    #[serde(default = "field_defaults::github")]
    pub provider: String,
    /// Path to write the generated workflow file to.
    #[arg(long, default_value = ".github/workflows/paws.yml")]
    #[serde(default = "field_defaults::paws_workflow_path")]
    pub output: String,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct GenerateArgs {
    /// Path to write the generated file to.
    #[arg(long, default_value = "llms.txt")]
    #[serde(default = "field_defaults::llms_txt")]
    pub output: String,
    /// After generating, commit the file to GitHub via the Contents API
    /// (reuses `paws_release::GitHubReleaseClient`, the same mechanism
    /// `paws helm --publish` uses for `index.yaml` — no local git identity
    /// needed). Skips the commit if the generated content is unchanged.
    #[arg(long)]
    #[serde(default)]
    pub publish: bool,
    /// Branch to publish to. Only used with `--publish`.
    #[arg(long, default_value = "main")]
    #[serde(default = "field_defaults::main_branch")]
    pub branch: String,
    /// "owner/repo" to publish to. Falls back to $`GITHUB_REPOSITORY`. Only
    /// used with `--publish`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct CiArgs {
    /// Directory to build, relative to the current one. Defaults to the
    /// current directory.
    ///
    /// Lets a monorepo build a package in a subdirectory without the caller
    /// having to `cd` first — `paws ci --toolchain node --source web`.
    #[arg(long)]
    #[serde(default)]
    pub source: Option<String>,
    /// Which toolchain to build. Clap lists the accepted values from
    /// `paws_core::TOOLCHAINS`, so `--help` can't fall behind what `paws ci`
    /// actually dispatches.
    ///
    /// For `node`, the package manager
    /// (npm/yarn/pnpm/bun) and framework (Vite, Next.js, or plain) are
    /// auto-detected from lockfiles/package.json — no separate flag needed
    /// — and a Playwright e2e project (`@playwright/test` dependency or a
    /// playwright.config.*) is detected automatically too, running
    /// `npx playwright install --with-deps && npx playwright test`
    /// instead of the plain build+test pipeline. For `esp32`, builds an
    /// ESP-IDF/`esp-idf-sys` Rust firmware project (fmt/clippy/build, plus
    /// `cargo test` against any host-testable sibling crate — the embedded
    /// target itself has no test story) against a dedicated `builders/esp32`
    /// image (`espup`-installed ESP Rust toolchain, `libclang`, `espflash`).
    /// `ruby` (Bundler), `php` (Composer), `dotnet` (the .NET SDK), and
    /// `elixir` (Mix) each detect their own project layout too: the Ruby
    /// test runner (`rake` vs `rspec`), and whether a `PHPUnit` suite or a
    /// `Microsoft.NET.Test.Sdk` test project exists at all before running
    /// one. `ansible` installs the repo's collections, lints, and
    /// syntax-checks every playbook; molecule scenarios are named but not
    /// run, since they need a docker daemon this build has none of.
    #[arg(long)]
    #[serde(default)]
    pub toolchain: Option<Toolchain>,
    /// Build against a specific version of `--toolchain`, e.g.
    /// `--toolchain rust --toolchain-version 1.90.0`.
    ///
    /// Omitted, `paws` reads the ecosystem's own version file
    /// (`rust-toolchain.toml`, `.nvmrc`, `.python-version`, `.ruby-version`,
    /// `go.mod`, `.tool-versions`, ...), then a `[toolchains]` entry in
    /// `paws.toml`, then its built-in default — and prints which one it used.
    /// Reading those files is what keeps `paws ci` on the same toolchain a
    /// local build uses.
    #[arg(long)]
    #[serde(default)]
    pub toolchain_version: Option<String>,
    /// Print per-ecosystem provisioning start/elapsed timing to stderr.
    #[arg(long)]
    #[serde(default)]
    pub verbose: bool,
    /// Suppress dagger's live build progress; only print output once
    /// the pipeline finishes (or on failure). Default is streamed live.
    #[arg(long)]
    #[serde(default)]
    pub silent: bool,
    /// Cross-compile to these GOOS/GOARCH pairs instead of the native
    /// build, e.g. "linux/amd64,darwin/arm64,windows/amd64" — only valid
    /// with `--toolchain go`. Binaries land in `dist/` under the project
    /// root; `go test` is skipped for every target (none of them can run
    /// in this build container, native or not).
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub targets: Vec<String>,
    /// Also run `cargo llvm-cov` after the normal test step and print a
    /// coverage summary — only valid with `--toolchain rust`. Builds
    /// against a dedicated `builders/rust` image (pre-installed
    /// `cargo-llvm-cov`) instead of pulling `rust:1-bookworm` directly;
    /// the default (flag omitted) pipeline is unaffected. A no-op on a
    /// wasm project (`cargo test` is already skipped there for the same
    /// reason coverage can't be measured).
    #[arg(long)]
    #[serde(default)]
    pub coverage: bool,
    /// After a successful build, upload the built bootloader
    /// (`bootloader.bin`) and firmware ELF as assets on the GitHub Release
    /// matching the current tag ($`GITHUB_REF_NAME`) — only valid with
    /// `--toolchain esp32` (mirrors `--coverage`'s existing `--toolchain
    /// rust`-only gating). Needs $`GITHUB_TOKEN/$GH_TOKEN` and
    /// $`GITHUB_REPOSITORY` set — no new env var name, reusing the same
    /// convention every other GitHub-Release-touching `paws` subcommand
    /// already reads (`paws semver --push`, `paws helm --publish`). A
    /// missing token/tag fails with a clear, actionable error rather than a
    /// bare API 401. Default (flag omitted): no GitHub API interaction at
    /// all, same "additive flag changes nothing by default" shape as
    /// `--coverage`.
    #[arg(long)]
    #[serde(default)]
    pub publish_artifacts: bool,
    /// Build and test the whole Cargo workspace (`--workspace` on clippy,
    /// build and test, `--all` on fmt) instead of the root package — only
    /// valid with `--toolchain rust`.
    #[arg(long)]
    #[serde(default)]
    pub workspace: bool,
    /// Leave this workspace member out of every cargo step (`--exclude`),
    /// repeatable; implies --workspace. For the crate that needs a desktop
    /// toolchain the rest of the workspace doesn't — only valid with
    /// `--toolchain rust`.
    #[arg(long)]
    #[serde(default)]
    pub cargo_exclude: Vec<String>,
    /// An extra flag for cargo clippy, build and test, repeatable
    /// (`--cargo-arg --all-targets`) — only valid with `--toolchain rust`.
    #[arg(long)]
    #[serde(default)]
    pub cargo_arg: Vec<String>,
    /// Debian/Ubuntu packages installed into the build image first,
    /// comma-separated or repeated — the system libraries a crate links
    /// against. Only valid with `--toolchain rust` or `tauri`, whose builds
    /// run from a filtered copy of the source like `paws run` does.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub apt: Vec<String>,
    /// A shell command baked into the build image after --apt, repeatable,
    /// each its own `RUN` layer. Only valid with `--toolchain rust` or
    /// `tauri`.
    #[arg(long)]
    #[serde(default)]
    pub setup: Vec<String>,
    /// Environment variable for every step, repeatable: `NAME=value`, or a
    /// bare `NAME` to pass the host's value through (skipped when unset).
    /// Only valid with `--toolchain rust` or `tauri`.
    #[arg(long)]
    #[serde(default)]
    pub env: Vec<String>,
    /// Persistent cache volume, repeatable: `PATH` or `NAME=PATH`, a relative
    /// PATH being relative to the directory the steps run in. Only valid with
    /// `--toolchain rust` or `tauri`.
    #[arg(long)]
    #[serde(default)]
    pub cache: Vec<String>,
    /// Extra patterns to leave out of the source, comma-separated or
    /// repeated, on top of `.gitignore` and `.git`. Only valid with
    /// `--toolchain rust` or `tauri`.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Copy a directory out of the container when the build succeeds:
    /// `CONTAINER_PATH=HOST_PATH`, e.g. `--export
    /// ../target/release/bundle=dist/bundles` for a Tauri app's deb/rpm/
    /// `AppImage`. A relative container path is relative to the directory the
    /// steps run in; a relative host path to the current one. Only valid
    /// with `--toolchain rust` or `tauri`.
    #[arg(long)]
    #[serde(default)]
    pub export: Option<String>,
    /// Build without sccache even when `SCCACHE_BUCKET` and the
    /// `SCCACHE_AWS_*` keys are set — only valid with `--toolchain rust`. With both set (and no
    /// flag), cargo runs through sccache against that S3-compatible bucket;
    /// see the README's Rust section.
    #[arg(long)]
    #[serde(default)]
    pub no_sccache: bool,
}

/// `paws run`: see `paws_run` for why it exists.
///
/// ```sh
/// paws run --toolchain rust --apt libwebkit2gtk-4.1-dev \
///   --env CARGO_BUILD_JOBS --cache target \
///   --step "cargo clippy --workspace --all-targets -- -D warnings" \
///   -- cargo test --workspace
/// ```
#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct RunArgs {
    /// Directory sent to the container (mounted at /src), relative to the
    /// current one. Defaults to the current directory. Filtered on the host
    /// before upload: `.gitignore` rules apply, `.git` is always left out,
    /// and `--exclude` adds more.
    #[arg(long)]
    #[serde(default)]
    pub source: Option<String>,
    /// Run the commands from this subdirectory of `--source`, e.g. `ui` —
    /// for a project whose build needs files above it (a Tauri crate that
    /// depends on `../..`) while its commands belong to one package.
    #[arg(long)]
    #[serde(default)]
    pub workdir: Option<String>,
    /// Use this toolchain's `paws ci` image, at the version `paws ci` would
    /// resolve (`rust-toolchain.toml`, `paws.toml`, ...). Only toolchains
    /// that build from a pulled image support this; otherwise use --image.
    #[arg(long)]
    #[serde(default)]
    pub toolchain: Option<Toolchain>,
    /// Override the version `--toolchain` resolves.
    #[arg(long)]
    #[serde(default)]
    pub toolchain_version: Option<String>,
    /// Container image to run in. Takes precedence over --toolchain.
    #[arg(long)]
    #[serde(default)]
    pub image: Option<String>,
    /// Debian/Ubuntu packages to install first, comma-separated or
    /// repeated. Installed in their own image layer, before the source is
    /// copied in, so they are only installed again when this list changes.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub apt: Vec<String>,
    /// A shell command baked into the image after --apt, repeatable, each
    /// its own `RUN` layer (e.g. `rustup component add clippy`). Like --apt
    /// it runs before the source is copied, so it is cached until it changes.
    #[arg(long)]
    #[serde(default)]
    pub setup: Vec<String>,
    /// Environment variable for the commands, repeatable: `NAME=value`, or a
    /// bare `NAME` to pass the host's value through (skipped when unset) —
    /// how resource caps such as `CARGO_BUILD_JOBS` reach the container.
    #[arg(long)]
    #[serde(default)]
    pub env: Vec<String>,
    /// Persistent cache volume, repeatable: `PATH` or `NAME=PATH`. A relative
    /// PATH is relative to --workdir, so `--cache target` keeps a Rust
    /// build directory between runs. Unnamed volumes are scoped by the
    /// source directory's name.
    #[arg(long)]
    #[serde(default)]
    pub cache: Vec<String>,
    /// Extra patterns to leave out of the source, comma-separated or
    /// repeated, on top of `.gitignore` and `.git`.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub exclude: Vec<String>,
    /// A shell script to run with `sh -c`, repeatable. Steps run in order and
    /// stop at the first failure; a command after `--` runs last.
    #[arg(long)]
    #[serde(default)]
    pub step: Vec<String>,
    /// Copy a directory out of the container after the last command:
    /// `CONTAINER_PATH=HOST_PATH`. A relative container path is relative to
    /// --workdir; a relative host path to the current directory. The
    /// destination is created or replaced.
    #[arg(long)]
    #[serde(default)]
    pub export: Option<String>,
    /// Suppress dagger's live progress; print output once the run finishes.
    #[arg(long)]
    #[serde(default)]
    pub silent: bool,
    /// Run without sccache even when `SCCACHE_BUCKET` and the
    /// `SCCACHE_AWS_*` keys are set — only valid with `--toolchain rust`.
    /// With both set (and no flag), every step runs cargo through sccache
    /// against that S3-compatible bucket, as `paws ci` does.
    #[arg(long)]
    #[serde(default)]
    pub no_sccache: bool,
    /// A command to run after every --step, given after `--`.
    #[arg(last = true)]
    #[serde(default)]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct DockerArgs {
    /// Image name, e.g. "ghcr.io/example/app". Falls back to $`GITHUB_REPOSITORY`.
    /// A registry host here selects the registry to publish to — "ghcr.io/..."
    /// publishes to ghcr.io without also needing --registries. An unqualified
    /// name ("owner/app") is a Docker Hub reference, as docker itself reads it.
    ///
    /// Comma-separated (or repeated) to build several images in one run: one
    /// name per --target, in the same order.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub image: Vec<String>,
    /// Version to tag with. Falls back to $`GITHUB_SHA` (short).
    #[arg(long)]
    #[serde(default)]
    pub version: Option<String>,
    /// Additional registries to mirror tags into, comma-separated.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub registries: Vec<String>,
    /// Path to the Dockerfile to build, relative to the repo root. Falls
    /// back to auto-detection (`Dockerfile` at the repo root, or a
    /// `compose.yml` service's own `dockerfile`/`context`).
    #[arg(long)]
    #[serde(default)]
    pub dockerfile: Option<String>,
    /// Build context directory, relative to the repo root. Falls back to
    /// auto-detection alongside `--dockerfile`.
    #[arg(long)]
    #[serde(default)]
    pub context: Option<String>,
    /// PR label that, when present, pushes the image for that PR build too
    /// (normally only a push to --default-branch or a tag push pushes).
    #[arg(long, default_value = "canary")]
    #[serde(default = "field_defaults::canary")]
    pub canary_label: String,
    /// Force push regardless of branch/tag/label gating.
    #[arg(long)]
    #[serde(default)]
    pub push: bool,
    /// Also tag and push `:latest` alongside `--version`, but only when
    /// the build is actually pushing and the ref is a real (non-prerelease)
    /// version tag — a plain branch/PR build never gets `:latest`
    /// regardless of this flag.
    #[arg(long)]
    #[serde(default)]
    pub with_latest: bool,
    /// Build a specific stage of a multi-stage Dockerfile instead of the
    /// final stage.
    ///
    /// Comma-separated (or repeated) to build several stages in one run,
    /// against one engine: whatever they share — a `builder` stage, a compile,
    /// a package install — is built once for all of them, not once per
    /// invocation. Give one --image per stage, or a single --image with
    /// --prepend-target so their tags don't collide.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub target: Vec<String>,
    /// Prefix the image tag with `--target`'s name, e.g. `<target>-<version>`
    /// instead of just `<version>`. Only used with `--target`, and required
    /// when several targets share one --image.
    #[arg(long)]
    #[serde(default)]
    pub prepend_target: bool,
    /// PR labels to check against --canary-label, comma-separated.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub labels: Vec<String>,
    /// The repo's default branch. A push directly to this branch, or any
    /// tag push, always pushes the image — --canary-label/--push only
    /// matter for everything else (feature branches, PRs).
    #[arg(long, default_value = "main")]
    #[serde(default = "field_defaults::main_branch")]
    pub default_branch: String,
    /// Docker Hub username to authenticate publishing with. Falls back to
    /// $`DOCKERHUB_USERNAME`. Required (here or via env) to actually push
    /// to docker.io — without it, `dockerRelease` builds but can't
    /// authenticate, so `push=true` still publishes nothing.
    #[arg(long)]
    #[serde(default)]
    pub dockerhub_username: Option<String>,
    /// GHCR username to authenticate publishing with. Falls back to
    /// $`GHCR_USERNAME`. Required (here or via env) to actually push to
    /// ghcr.io. The password is read from $`GHCR_TOKEN`, falling back to
    /// $`GITHUB_TOKEN` — which is what a GitHub Actions workflow already has.
    #[arg(long)]
    #[serde(default)]
    pub ghcr_username: Option<String>,
    /// Username(s) for registries in --registries other than
    /// docker.io/ghcr.io (Artifactory, a private registry, etc.), as
    /// "&lt;registry&gt;=&lt;username&gt;" pairs, comma-separated — e.g.
    /// "myco.jfrog.io=deploy-bot". These are built and published
    /// natively through Dagger (`Container.withRegistryAuth`), not via
    /// the docker.io/ghcr.io-only `dockerRelease` call. The matching
    /// token/password is read from an env var derived from the
    /// registry: uppercased, every non-alphanumeric character replaced
    /// with `_`, suffixed `_TOKEN` — e.g. "myco.jfrog.io" reads
    /// $`MYCO_JFROG_IO_TOKEN`.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub registry_username: Vec<String>,
    /// Image label as "KEY=VALUE", repeatable. Applied to the built image
    /// before it is published, which is where the OCI
    /// `org.opencontainers.image.*` set belongs — registries read
    /// `image.source` to link a package back to its repository, and an image
    /// published without it loses that link and its provenance.
    #[arg(long = "label")]
    #[serde(default)]
    pub labels_kv: Vec<String>,
    /// Docker build argument as "KEY=VALUE", repeatable. Merged over any
    /// build args a `compose.yml` service already declares, so a workflow can
    /// pass `GITHUB_SHA` and friends without a compose file.
    ///
    /// Build args are not secret: they land in the image history and in
    /// Dagger's argv and cache keys. Pass credentials with `--build-secret`.
    #[arg(long = "build-arg")]
    #[serde(default)]
    pub build_args: Vec<String>,
    /// Dockerfile build secret as "ID=env:NAME", repeatable. Mounted for
    /// `RUN --mount=type=secret,id=ID` at `/run/secrets/ID`, from the host
    /// variable `$NAME`, which must be set. The value never reaches the image
    /// history, an argv or a cache key; only the name travels.
    #[arg(long = "build-secret")]
    #[serde(default)]
    pub build_secrets: Vec<String>,
    /// Suppress dagger's live build/publish progress; only print output
    /// once each pipeline finishes (or on failure). Default is streamed
    /// live.
    #[arg(long)]
    #[serde(default)]
    pub silent: bool,
    /// Also publish `major` and `major.minor` rollup tags (e.g. `:3` and
    /// `:3.2` alongside `:v3.2.1`) for release-quality version tags — the
    /// pattern consumers pinning to a major version for stability need.
    /// Gated identically to `--with-latest`: only on a real (non-prerelease)
    /// version tag build. Off by default; omitting this flag produces
    /// byte-identical output to before this flag existed. This is a
    /// `paws`-native tag scheme, not a byte-for-byte port of
    /// `crazy-max/ghaction-docker-meta`'s semver tag output.
    #[arg(long)]
    #[serde(default)]
    pub tag_rollup: bool,
    /// Prefix for the version tag and its `--tag-rollup` cascade, applied to
    /// all of them after any leading `v` is stripped from `--version`:
    /// `--version-prefix ""` publishes `:3.2.1`, `:3.2` and `:3`, and
    /// `--version-prefix v` publishes `:v3.2.1`, `:v3.2` and `:v3`. Omitted
    /// (the default), the original scheme is kept: `:v3.2.1` with unprefixed
    /// `:3.2` / `:3`. Git-sha versions keep their `sha-` tag either way.
    #[arg(long)]
    #[serde(default)]
    pub version_prefix: Option<String>,
    /// Shorthand for `--version-prefix ""`: publish the version tag and its
    /// `--tag-rollup` cascade with no prefix at all (`:3.2.1`, `:3.2`, `:3`).
    /// Can't be combined with `--version-prefix`.
    #[arg(long, conflicts_with = "version_prefix")]
    #[serde(default)]
    pub no_prefix: bool,
    /// Also include a `sha-<sha>` tag unconditionally, alongside whatever
    /// other tags this build already produces — not only as the fallback
    /// primary tag when no version/ref-based tag applies (that fallback
    /// behavior is unaffected by this flag). Only produces a tag when
    /// `--version` is itself sha-shaped.
    #[arg(long)]
    #[serde(default)]
    pub tag_sha: bool,
    /// On a branch-push build (not a tag, not a PR, not a scheduled run),
    /// also tag with the branch name (`/` and other non-tag-safe
    /// characters replaced with `-`).
    #[arg(long)]
    #[serde(default)]
    pub tag_branch: bool,
    /// On a `pull_request`-triggered build, also tag with `pr-<number>`,
    /// where the number is parsed from `$GITHUB_REF`
    /// (`refs/pull/<number>/merge`) — no separate PR-number input needed.
    #[arg(long)]
    #[serde(default)]
    pub tag_pr: bool,
    /// On a `schedule`-triggered build, also tag with the literal tag
    /// `schedule` (a stable, overwritable pointer, like `:latest` —  not a
    /// timestamped/nightly-dated tag).
    #[arg(long)]
    #[serde(default)]
    pub tag_schedule: bool,
    /// Never push, whatever `--push`, the branch, the event or a canary
    /// label would decide. Not a CLI flag and not in the MCP schema: `paws
    /// mcp serve --no-publish` sets it.
    #[arg(skip)]
    #[serde(skip)]
    #[schemars(skip)]
    pub never_push: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct PublishArgs {
    /// Publish target — only "rust-crate" today (crates.io or another
    /// Cargo registry).
    #[arg(long)]
    #[serde(default)]
    pub target: Option<String>,
    /// Path to the package to publish. Defaults to the current directory.
    #[arg(long)]
    #[serde(default)]
    pub source: Option<String>,
    /// Registry to publish to. Defaults to crates.io.
    #[arg(long)]
    #[serde(default)]
    pub registry: Option<String>,
    /// Build/test/package only — skip the actual publish step. Useful for
    /// verifying a package is publish-ready without a registry token.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
    /// Suppress dagger's live build progress; only print output once
    /// the pipeline finishes (or on failure). Default is streamed live.
    #[arg(long)]
    #[serde(default)]
    pub silent: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ChangelogArgs {
    /// The version this changelog entry is for, e.g. "v1.3.0".
    #[arg(long)]
    pub version: String,
    /// Overrides the auto-resolved previous ref/tag that starts the commit
    /// range. Falls back to the same prefix-aware last-tag resolution
    /// `paws semver` already implements (see --prefix).
    #[arg(long)]
    #[serde(default)]
    pub previous_ref: Option<String>,
    /// Prefix used to filter/resolve the previous tag, e.g. "chart-name-"
    /// — same meaning as `paws semver --prefix`, only used when
    /// --previous-ref is omitted.
    #[arg(long)]
    #[serde(default)]
    pub prefix: Option<String>,
    /// Path to the target CHANGELOG.md, relative to the current directory.
    #[arg(long, default_value = "CHANGELOG.md")]
    #[serde(default = "field_defaults::changelog_path")]
    pub output: String,
    /// Also commit the updated CHANGELOG.md back to --branch via the
    /// GitHub Contents API, with a commit message carrying a `[skip ci]`
    /// loop-avoidance marker. Off by default — without this flag, only the
    /// local file is written (and the rendered entry printed to stdout).
    #[arg(long)]
    #[serde(default)]
    pub commit: bool,
    /// "owner/repo" to operate against. Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
    /// Branch to commit to. Only used with --commit.
    #[arg(long, default_value = "main")]
    #[serde(default = "field_defaults::main_branch")]
    pub branch: String,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct SemverArgs {
    /// Base version to start from instead of the last matching tag.
    #[arg(long)]
    #[serde(default)]
    pub base: Option<String>,
    /// Prefix used to filter/build tag versions, e.g. "chart-name-".
    #[arg(long)]
    #[serde(default)]
    pub prefix: Option<String>,
    /// Explicit increment (major, minor, patch); skips label/branch inference.
    #[arg(long)]
    #[serde(default)]
    pub increment: Option<Increment>,
    /// PR/commit label name that triggers a major bump.
    #[arg(long, default_value = "major")]
    #[serde(default = "field_defaults::major")]
    pub major_label: String,
    /// PR/commit label name that triggers a minor bump.
    #[arg(long, default_value = "minor")]
    #[serde(default = "field_defaults::minor")]
    pub minor_label: String,
    /// PR/commit label name that triggers a patch bump.
    #[arg(long, default_value = "patch")]
    #[serde(default = "field_defaults::patch")]
    pub patch_label: String,
    /// PR/commit labels to check against major/minor/patch-label, comma-separated.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub labels: Vec<String>,
    /// Branch name used for fallback inference when no configured label matches.
    #[arg(long, default_value = "main")]
    #[serde(default = "field_defaults::main_branch")]
    pub branch: String,
    /// Whether this is a PR build (produces a `-pr.<sha>` prerelease).
    #[arg(long)]
    #[serde(default)]
    pub pr: bool,
    /// Create and push the computed version as an annotated git tag,
    /// then create a matching GitHub Release with auto-generated notes
    /// (GitHub's git/tags + git/refs + releases APIs — no local git
    /// identity or worktree needed). Replaces a hand-rolled
    /// `git tag`/`git push`/`gh release create` step in the calling
    /// workflow.
    #[arg(long)]
    #[serde(default)]
    pub push: bool,
    /// Attach this file to the release `--push` creates (repeatable). Every
    /// file is checked before the tag is created, and the release stays a
    /// draft until all of them are uploaded, so it is never public without
    /// them. If an upload fails, the tag and draft remain: finish with
    /// `paws release upload-assets --tag <version>`.
    ///
    /// CLI-only: skipped by serde/schemars, so an MCP client can't publish
    /// arbitrary files from the host.
    #[arg(long, value_name = "PATH", requires = "push")]
    #[serde(skip)]
    #[schemars(skip)]
    pub asset: Vec<String>,
    /// Leave the release `--push` creates as a draft with its --asset files,
    /// instead of publishing it. For releases that are signed first: run
    /// `paws release sign`, then `paws release publish`.
    #[arg(long, requires = "asset")]
    #[serde(skip)]
    #[schemars(skip)]
    pub draft: bool,
    /// Tagger identity attributed to the pushed tag.
    #[arg(long, default_value = "paws-bot")]
    #[serde(default = "field_defaults::paws_bot_name")]
    pub tagger_name: String,
    /// Email attributed to the pushed tag, alongside --tagger-name.
    #[arg(long, default_value = "paws-bot@users.noreply.github.com")]
    #[serde(default = "field_defaults::paws_bot_email")]
    pub tagger_email: String,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct InitArgs {}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct AuditArgs {}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct AssignArgs {
    /// Issue or pull request number. Falls back to the one the triggering
    /// GitHub Actions event is about (read from $`GITHUB_EVENT_PATH`).
    #[arg(long)]
    #[serde(default)]
    pub number: Option<u64>,
    /// Logins to assign, comma-separated, instead of reading `CODEOWNERS`.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub assignees: Vec<String>,
    /// Add owners even when the issue or PR already has assignees. Off by
    /// default so a manual assignment is never piled onto.
    #[arg(long)]
    #[serde(default)]
    pub force: bool,
    /// Leave issues and PRs opened by bots (Renovate, Dependabot)
    /// unassigned.
    #[arg(long)]
    #[serde(default)]
    pub skip_bots: bool,
    /// Print who would be assigned without assigning anyone.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
    /// "owner/repo" to operate against. Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct CacheArgs {
    /// Print machine-readable JSON instead of the human-readable summary —
    /// `{"backend": "...", "api_version": "...", "base_url": "..."}`
    /// (`api_version`/`base_url` omitted for `dagger-cloud`/`none`).
    #[arg(long)]
    #[serde(default)]
    pub json: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct DocsArgs {
    /// Comma-delimited publish destination(s): "github-pages",
    /// "cloudflare-pages", "s3". Omitted (the default): builds
    /// target/doc locally only, nothing published — same as before this
    /// flag existed. "cloudflare-pages"/"s3" are recognized but not
    /// implemented yet (see docs/ROADMAP.md); "github-pages" publishes for
    /// real, auto-selecting the Git Trees or Pages-deployment mechanism
    /// from the repository's live Pages configuration.
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub provider: Vec<String>,
    /// "owner/repo" to publish to. Falls back to $`GITHUB_REPOSITORY`. Only
    /// used when --provider is given.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
    /// Branch to publish to (the "github-pages" provider only). Only used
    /// when --provider includes "github-pages". Defaults to "main" — the
    /// default becomes "gh-pages" in a future major release, so omitting it
    /// prints a warning; pass it explicitly to silence that.
    #[arg(long)]
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ProvisionArgs {
    /// Comma-separated ecosystems to install, e.g. "rust,node,python,go".
    #[arg(long, value_delimiter = ',')]
    #[serde(default)]
    pub toolchains: Vec<String>,
    /// Print per-ecosystem provisioning start/elapsed timing to stderr.
    #[arg(long)]
    #[serde(default)]
    pub verbose: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct HelmArgs {
    /// Host path to the source tree to scan for chart(s).
    #[arg(long, default_value = ".")]
    #[serde(default = "field_defaults::dot")]
    pub source: String,
    /// Also `helm package` every chart after linting, exported to `--output`.
    #[arg(long)]
    #[serde(default)]
    pub package: bool,
    /// Host directory packaged `.tgz`s are exported to (only with `--package`).
    #[arg(long, default_value = "tmp")]
    #[serde(default = "field_defaults::tmp")]
    pub output: String,
    /// Publish: a per-chart GitHub Release (tag `<chart>-<version>`,
    /// asset uploaded only if missing) plus a real Helm `index.yaml`
    /// pushed to `--pages-branch`, so `helm repo add` against this
    /// repo's GitHub Pages URL works. Does its own packaging
    /// internally (per-chart, not the flat `--output` directory);
    /// mutually exclusive with `--package`.
    #[arg(long)]
    #[serde(default)]
    pub publish: bool,
    /// "owner/repo" to publish releases/index.yaml to. Falls back to
    /// $`GITHUB_REPOSITORY`. Only used with `--publish`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
    /// Branch `index.yaml` is published to. Only used with `--publish`.
    #[arg(long, default_value = "gh-pages")]
    #[serde(default = "field_defaults::gh_pages")]
    pub pages_branch: String,
    /// Path to `index.yaml` on `--pages-branch`. Only used with `--publish`.
    #[arg(long, default_value = "index.yaml")]
    #[serde(default = "field_defaults::index_yaml")]
    pub index_path: String,
    /// Suppress dagger's live build progress; only print output once
    /// the pipeline finishes (or on failure). Default is streamed live.
    #[arg(long)]
    #[serde(default)]
    pub silent: bool,
}

#[derive(Debug, Clone, clap::Args, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ReleaseArgs {
    /// Follow-up actions on an existing release (`paws release publish`).
    /// Without one, `paws release` builds and (with `--upload`) uploads.
    ///
    /// CLI-only: skipped by serde/schemars, so the MCP `release` tool's
    /// schema is unchanged.
    #[command(subcommand)]
    #[serde(skip)]
    #[schemars(skip)]
    pub command: Option<ReleaseCommand>,
    /// Rust target triple to build, e.g. "x86_64-unknown-linux-gnu".
    /// Must be one of `paws_release::known_targets()` — each maps to a
    /// `./builders/<dir>` Dockerfile the build runs through Dagger.
    ///
    /// Optional only so `--list-targets` can be asked without naming one;
    /// a real build still requires it and fails clearly if it is missing.
    #[arg(long)]
    #[serde(default)]
    pub target: Option<String>,
    /// Print every target triple `paws release` knows how to build, one per
    /// line, and exit.
    ///
    /// Exists so the release workflow and `scripts/verify-release.sh` can ask
    /// the binary what the full target set is instead of keeping their own
    /// copies of the list — the same drift that let `paws workflow generate`
    /// fall six toolchains behind `paws ci`.
    #[arg(long)]
    #[serde(default)]
    pub list_targets: bool,
    /// Host path to the source tree to build.
    #[arg(long, default_value = ".")]
    #[serde(default = "field_defaults::dot")]
    pub source: String,
    /// Cargo package(s) to build, comma-separated (one \[\[bin\]\] each) —
    /// e.g. "agent,server". Paired 1:1 with --binary-name.
    #[arg(long, default_value = "paws-cli", value_delimiter = ',')]
    #[serde(default = "field_defaults::paws_cli_package")]
    pub package: Vec<String>,
    /// Binary name(s) as declared in each package's \[\[bin\]\] section,
    /// comma-separated, paired 1:1 with --package. All built binaries
    /// are packaged into one archive.
    #[arg(long, default_value = "paws", value_delimiter = ',')]
    #[serde(default = "field_defaults::paws_binary_name")]
    pub binary_name: Vec<String>,
    /// Build locally via Dagger's `docker-build` against paws's embedded
    /// generic Rust-Linux builder instead of pulling paws's own prebuilt
    /// builder image. Use this outside paws's own repo (e.g. a target
    /// repo with no `builders/` directory) — only
    /// `paws_release::local_build_targets()` are supported.
    #[arg(long)]
    #[serde(default)]
    pub local_build: bool,
    /// Release tag, e.g. "v0.0.1-prerelease.1". Falls back to
    /// $`GITHUB_REF_NAME` only when $`GITHUB_REF` is a tag (`refs/tags/...`).
    #[arg(long)]
    #[serde(default)]
    pub tag: Option<String>,
    /// Mark the GitHub Release as a prerelease.
    #[arg(long)]
    #[serde(default)]
    pub prerelease: bool,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    #[serde(default)]
    pub repository: Option<String>,
    /// Create (or reuse) the GitHub Release as a draft and upload into it,
    /// instead of uploading into a published release. Needed for repos with
    /// immutable releases, which reject assets added after publishing:
    /// upload every target with --draft, then run `paws release publish`.
    /// A tag whose release is already published is an error: it is
    /// immutable, so cut a new tag rather than re-uploading.
    #[arg(long)]
    #[serde(default)]
    pub draft: bool,
    /// Upload the packaged archive to the GitHub Release. Uploading without
    /// it still works but is deprecated (it prints a warning); a future
    /// major release will require it.
    #[arg(long, conflicts_with = "no_upload")]
    #[serde(default)]
    pub upload: bool,
    /// Build and package only; skip the GitHub upload. Wins if both this
    /// and --upload arrive (over MCP, which skips clap's conflict check).
    #[arg(long)]
    #[serde(default)]
    pub no_upload: bool,
    /// Skip the post-build smoke test (not recommended — it's what
    /// catches a binary that builds but doesn't actually run).
    #[arg(long)]
    #[serde(default)]
    pub skip_smoke_test: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ReleaseCommand {
    /// Publish the draft GitHub Release for a tag (staged by `paws release
    /// --draft`). A no-op if it is already published.
    Publish(ReleasePublishArgs),
    /// Print the tag's release id and every asset's sha256 digest as JSON
    /// (`{"release_id": .., "assets": {name: "sha256:.."}}`), to pass back to
    /// `paws release publish --expect-release-id/--expect-assets`.
    Manifest(ReleaseManifestArgs),
    /// Attach files to an existing tag's release and publish it. Creates the
    /// release as a draft (or reuses the draft a failed `paws semver --push
    /// --asset` left), uploads every file, then publishes. Same-named files
    /// already on the draft are replaced, so pass the full list when
    /// retrying. A release that is already published is an error.
    UploadAssets(ReleaseUploadAssetsArgs),
    /// Sign a draft release with your own SSH key. Run it on your machine,
    /// inside the project: it fetches the tag, rebuilds the files from it,
    /// shows which ones are the same byte for byte, and signs those once you
    /// answer y. Needs `[release.signing]` in the tagged commit's paws.toml.
    Sign(ReleaseSignArgs),
    /// Check that every file of a release, draft or published, is signed by
    /// a key you trust. Fails if anything is unsigned, changed or missing.
    Verify(ReleaseVerifyArgs),
}

#[derive(Debug, Clone, clap::Args)]
pub struct ReleaseSignArgs {
    /// Tag of the draft release, e.g. "v1.2.3".
    #[arg(long)]
    pub tag: String,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`, then to the `origin`
    /// remote, which it has to match.
    #[arg(long)]
    pub repository: Option<String>,
    /// SSH private key to sign with; only `ssh-keygen` reads it. Falls back
    /// to $`RELEASE_KEY`.
    #[arg(long, value_name = "PATH")]
    pub key: Option<std::path::PathBuf>,
    /// Rebuild and compare, but sign and upload nothing.
    #[arg(long, conflicts_with = "publish")]
    pub dry_run: bool,
    /// Also publish the release once its signature is on it. Without this it
    /// stays a draft for `paws release publish`.
    #[arg(long)]
    pub publish: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct ReleaseVerifyArgs {
    /// Release tag, e.g. "v1.2.3". Falls back to
    /// $`GITHUB_REF_NAME` only when $`GITHUB_REF` is a tag (`refs/tags/...`).
    #[arg(long)]
    pub tag: Option<String>,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`, then to the `origin`
    /// remote.
    #[arg(long)]
    pub repository: Option<String>,
    /// Public key file (`.pub`) to trust (repeatable). Without it, the
    /// `[release.signing]` keys of the paws.toml in this folder are used.
    #[arg(long, value_name = "PATH")]
    pub key: Vec<std::path::PathBuf>,
    /// Release file that is expected to be unsigned (repeatable). It is named
    /// in the output instead of failing the check. Without `--key`, the
    /// `[release.signing]` `unsigned` files are added to these.
    #[arg(long, value_name = "NAME")]
    pub unsigned: Vec<String>,
}

#[derive(Debug, Clone, clap::Args)]
pub struct ReleaseUploadAssetsArgs {
    /// Existing release tag, e.g. "v1.2.3". Falls back to
    /// $`GITHUB_REF_NAME` only when $`GITHUB_REF` is a tag (`refs/tags/...`).
    #[arg(long)]
    pub tag: Option<String>,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    pub repository: Option<String>,
    /// File to attach (repeatable).
    #[arg(long, value_name = "PATH", required = true)]
    pub asset: Vec<String>,
    /// Stop at the draft instead of publishing it, so it can be signed first
    /// (`paws release sign`, then `paws release publish`).
    #[arg(long)]
    pub draft: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct ReleasePublishArgs {
    /// Release tag, e.g. "v0.0.1-prerelease.1". Falls back to
    /// $`GITHUB_REF_NAME` only when $`GITHUB_REF` is a tag (`refs/tags/...`).
    #[arg(long)]
    pub tag: Option<String>,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    pub repository: Option<String>,
    /// Refuse to publish unless the tag's release has this id (from
    /// `paws release manifest`). Requires --expect-assets.
    #[arg(long, requires = "expect_assets")]
    pub expect_release_id: Option<u64>,
    /// Refuse to publish unless the release's assets are exactly these: a
    /// JSON object of asset name to "sha256:..." digest (the `assets` of
    /// `paws release manifest`), inline or as `@path` to a file. Requires
    /// --expect-release-id.
    #[arg(long, requires = "expect_release_id")]
    pub expect_assets: Option<String>,
}

#[derive(Debug, Clone, clap::Args)]
pub struct ReleaseManifestArgs {
    /// Release tag, e.g. "v0.0.1-prerelease.1". Falls back to
    /// $`GITHUB_REF_NAME` only when $`GITHUB_REF` is a tag (`refs/tags/...`).
    #[arg(long)]
    pub tag: Option<String>,
    /// "owner/repo". Falls back to $`GITHUB_REPOSITORY`.
    #[arg(long)]
    pub repository: Option<String>,
}

impl DockerArgs {
    /// The version-tag prefix `paws docker` applies, with `--no-prefix`
    /// folded in as `--version-prefix ""`. `None` keeps the original tag
    /// scheme. Over MCP, where clap's conflict check doesn't run,
    /// `no_prefix` wins if both are given.
    pub fn effective_version_prefix(&self) -> Option<String> {
        if self.no_prefix {
            Some(String::new())
        } else {
            self.version_prefix.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DockerArgs, ReleaseCommand, SemverArgs};
    use clap::Parser;

    #[derive(Parser)]
    struct SemverCli {
        #[command(flatten)]
        semver: SemverArgs,
    }

    #[derive(Parser)]
    struct ReleaseCli {
        #[command(subcommand)]
        command: ReleaseCommand,
    }

    #[test]
    fn a_draft_needs_files_to_hold() {
        let parse = |args: &[&str]| SemverCli::try_parse_from(args);
        assert!(
            parse(&["paws", "--push", "--asset", "a", "--draft"])
                .unwrap()
                .semver
                .draft
        );
        assert!(
            !parse(&["paws", "--push", "--asset", "a"])
                .unwrap()
                .semver
                .draft
        );
        // Without files paws makes no release at all, draft or otherwise.
        assert!(parse(&["paws", "--push", "--draft"]).is_err());
    }

    #[test]
    fn signing_publishes_only_when_asked_and_never_on_a_dry_run() {
        let parse = |extra: &[&str]| {
            ReleaseCli::try_parse_from([&["paws", "sign", "--tag", "v1"], extra].concat())
        };
        assert!(matches!(
            parse(&[]).unwrap().command,
            ReleaseCommand::Sign(sign) if !sign.publish && !sign.dry_run
        ));
        assert!(parse(&["--dry-run", "--publish"]).is_err());
    }

    #[derive(Parser)]
    struct DockerCli {
        #[command(flatten)]
        docker: DockerArgs,
    }

    // `--version-prefix ""` must reach paws-docker as an empty prefix, not be
    // rejected or read as "unset", or there'd be no way to publish `:3.2.1`.
    #[test]
    fn version_prefix_accepts_an_empty_value() {
        let parsed = DockerCli::try_parse_from(["paws", "--version-prefix", ""]).unwrap();
        assert_eq!(parsed.docker.version_prefix.as_deref(), Some(""));

        let parsed = DockerCli::try_parse_from(["paws", "--version-prefix", "v"]).unwrap();
        assert_eq!(parsed.docker.version_prefix.as_deref(), Some("v"));

        let parsed = DockerCli::try_parse_from(["paws"]).unwrap();
        assert_eq!(parsed.docker.version_prefix, None);
    }

    #[test]
    fn no_prefix_is_shorthand_for_an_empty_version_prefix() {
        let parsed = DockerCli::try_parse_from(["paws", "--no-prefix"]).unwrap();
        assert_eq!(
            parsed.docker.effective_version_prefix().as_deref(),
            Some("")
        );

        let parsed = DockerCli::try_parse_from(["paws", "--version-prefix", "v"]).unwrap();
        assert_eq!(
            parsed.docker.effective_version_prefix().as_deref(),
            Some("v")
        );

        let parsed = DockerCli::try_parse_from(["paws"]).unwrap();
        assert_eq!(parsed.docker.effective_version_prefix(), None);
    }

    #[test]
    fn no_prefix_conflicts_with_version_prefix() {
        let err = DockerCli::try_parse_from(["paws", "--no-prefix", "--version-prefix", "v"])
            .err()
            .expect("--no-prefix and --version-prefix together should be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}
