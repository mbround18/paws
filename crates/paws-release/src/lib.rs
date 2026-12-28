//! Cross-target binary release: build, smoke-test, package, and publish to a
//! GitHub Release. Dogfoods `paws` on itself — the same binary that runs
//! `paws ci` also runs `paws release` in this repo's own release workflow.
//!
//! Building and smoke-testing both go through `paws-dagger::core` (moduleless
//! `dagger core <chain>` pipelines against `./builders/*` Dockerfiles) —
//! never a direct `docker`/`cross` spawn. That keeps `paws-dagger` the single
//! seam that talks to a container engine, gives every build Dagger's own
//! `BuildKit` layer caching for free, and means a user running `paws release`
//! only ever needs the `dagger` CLI, not Docker/`cross`/QEMU/Wine set up
//! independently — Dagger's own `--platform` support covers cross-arch
//! execution (backed by the host's QEMU `binfmt_misc` registration), and a
//! Wine-enabled base image covers the Windows target the same way.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tokio::process::Command;

pub mod signing;

/// A build target: which `./builders/<dir>` Dockerfile builds it, and how to
/// smoke-test the resulting binary. `smoke: None` means "build/link-verified
/// only" — no execution environment for this target's binaries is available
/// (e.g. macOS/Mach-O: Dagger can't run Mach-O containers, and Wine only
/// handles Windows PE, not Mach-O).
#[derive(Debug, Clone)]
pub struct TargetConfig {
    pub triple: &'static str,
    pub builder_dir: &'static str,
    pub smoke: Option<SmokeTestSpec>,
}

/// How to actually execute a built binary to prove it runs, not just that it
/// compiled. `platform` drives Dagger's own cross-arch container execution;
/// `wine` runs the binary under Wine inside the container instead of
/// executing it directly (for the Windows target, which Dagger can't run as
/// a native container).
#[derive(Debug, Clone)]
pub struct SmokeTestSpec {
    pub platform: Option<&'static str>,
    pub image: &'static str,
    pub wine: bool,
}

/// The known target matrix. `README.md`/`builders/README.md` document the
/// same set; keep them in sync when adding a target.
pub fn known_targets() -> Vec<TargetConfig> {
    vec![
        TargetConfig {
            triple: "x86_64-unknown-linux-gnu",
            builder_dir: "builders/linux-gnu",
            smoke: Some(SmokeTestSpec {
                platform: Some("linux/amd64"),
                image: "ubuntu:24.04",
                wine: false,
            }),
        },
        TargetConfig {
            triple: "aarch64-unknown-linux-gnu",
            builder_dir: "builders/linux-gnu",
            smoke: Some(SmokeTestSpec {
                platform: Some("linux/arm64"),
                image: "ubuntu:24.04",
                wine: false,
            }),
        },
        TargetConfig {
            triple: "x86_64-unknown-linux-musl",
            builder_dir: "builders/linux-musl-x86_64",
            smoke: Some(SmokeTestSpec {
                platform: Some("linux/amd64"),
                image: "alpine:3.20",
                wine: false,
            }),
        },
        TargetConfig {
            triple: "aarch64-unknown-linux-musl",
            builder_dir: "builders/linux-musl-aarch64",
            smoke: Some(SmokeTestSpec {
                platform: Some("linux/arm64"),
                image: "alpine:3.20",
                wine: false,
            }),
        },
        TargetConfig {
            triple: "x86_64-pc-windows-gnu",
            builder_dir: "builders/windows-gnu",
            smoke: Some(SmokeTestSpec {
                platform: None,
                image: "scottyhardy/docker-wine",
                wine: true,
            }),
        },
        // Mach-O binaries: Dagger can't run a macOS container, and Wine only
        // emulates Windows PE, not Mach-O, so there's no execution
        // environment available to smoke-test these — build+link-verified
        // only (see builders/macos/README.md).
        TargetConfig {
            triple: "x86_64-apple-darwin",
            builder_dir: "builders/macos",
            smoke: None,
        },
        TargetConfig {
            triple: "aarch64-apple-darwin",
            builder_dir: "builders/macos",
            smoke: None,
        },
    ]
}

pub fn target_config(triple: &str) -> Option<TargetConfig> {
    known_targets().into_iter().find(|t| t.triple == triple)
}

/// The generic Rust Linux builder Dockerfile, embedded at compile time from
/// `builders/linux-gnu/Dockerfile` — the same Dockerfile `known_targets()`
/// uses for paws's own `x86_64-unknown-linux-gnu`/`aarch64-unknown-linux-gnu`
/// legs, but reused here via [`write_generic_builder_dockerfile`] +
/// [`build_binary_local`] so a target repo with no `builders/` directory of
/// its own (e.g. `ark-manager-web`) can still run `paws release
/// --local-build`. Mirrors `paws-tauri`'s embed-and-materialize pattern —
/// see that crate's `TAURI_LINUX_DOCKERFILE` for why embedding beats a
/// repo-relative path: `paws release` runs from inside whatever repo it's
/// releasing, not from inside `paws`'s own source tree.
pub const GENERIC_LINUX_GNU_DOCKERFILE: &str =
    include_str!("../../../builders/linux-gnu/Dockerfile");

/// Targets [`build_binary_local`] can build, i.e. ones the embedded
/// [`GENERIC_LINUX_GNU_DOCKERFILE`] actually has a toolchain for. Deliberately
/// narrow (linux-gnu only, no macOS/Windows) — a generic cross matrix is
/// speculative until a second target repo actually needs it.
pub const fn local_build_targets() -> &'static [&'static str] {
    &["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
}

/// Writes the embedded generic Linux builder Dockerfile to a temp directory
/// and returns that directory's path, suitable for [`build_binary_local`].
pub fn write_generic_builder_dockerfile() -> Result<PathBuf> {
    let dir = std::env::temp_dir()
        .join("paws-builders")
        .join("generic-linux-gnu");
    std::fs::create_dir_all(&dir)
        .context("failed to create temp dir for the generic linux-gnu builder Dockerfile")?;
    std::fs::write(dir.join("Dockerfile"), GENERIC_LINUX_GNU_DOCKERFILE)
        .context("failed to write the generic linux-gnu builder Dockerfile")?;
    Ok(dir)
}

/// Windows targets produce `<name>.exe`; every other target produces `<name>`.
pub fn binary_file_name(binary_name: &str, target: &str) -> String {
    if target.contains("windows") {
        format!("{binary_name}.exe")
    } else {
        binary_name.to_string()
    }
}

/// Conventional release-asset archive name: `<name>-<version>-<target>.zip`.
pub fn archive_name(binary_name: &str, version: &str, target: &str) -> String {
    format!("{binary_name}-{version}-{target}.zip")
}

/// Inputs for [`build_binary`].
#[derive(Debug, Clone, Copy)]
pub struct BuildRequest<'a> {
    pub builder_dir: &'a str,
    /// Host path to the source tree to build (mounted read-write at `/src`).
    pub source_dir: &'a str,
    pub triple: &'a str,
    pub package: &'a str,
    pub binary_name: &'a str,
    /// Version tag the prebuilt builder image was pushed under (see
    /// [`prebuilt_image_candidate`]) — normally the release tag itself.
    pub builder_version: &'a str,
}

/// The prebuilt registry image `compose.yml`/`release.yaml`'s
/// `build-builders` job would have pushed for `builder_dir`/`version`, e.g.
/// `builders/linux-gnu` + `v0.0.1-prerelease.1` ->
/// `ghcr.io/mbround18/paws-builders:linux-gnu-v0.0.1-prerelease.1`. Flat
/// repo + `<builder>-<version>` tag, not one repo per builder — Docker
/// Hub doesn't support nested repository paths, so `compose.yml` uses the
/// same flat scheme on both registries this candidate needs to match. Pure
/// string construction, checked against the registry separately (see
/// [`build_binary`]) — this function can't know whether the image actually
/// exists.
pub fn prebuilt_image_candidate(builder_dir: &str, version: &str) -> String {
    let name = Path::new(builder_dir)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(builder_dir);
    format!("ghcr.io/mbround18/paws-builders:{name}-{version}")
}

/// `RUSTC_WRAPPER` for every release build: empty, which cargo reads as "no
/// wrapper" even over a `build.rustc-wrapper` in the source's own
/// `.cargo/config.toml`. Release binaries are never built from cached
/// compiler output (sccache or otherwise), whatever `SCCACHE_*` the host
/// has set; Dagger passes no host environment in anyway, and this keeps a
/// wrapper from arriving through the source tree or the image instead.
const NO_RUSTC_WRAPPER: &str = "";

/// Set to the release version (the tag without its `v`) for every release
/// build. A crate can read it with `option_env!` to report the release it was
/// built for, since `Cargo.toml`'s version need not follow the release tags.
const RELEASE_VERSION_ENV: &str = "PAWS_RELEASE_VERSION";

/// Builds the `dagger core` chain that cross-compiles one release target and
/// exports the binary — split out as a pure function so the step *order* is
/// testable without a Dagger engine.
///
/// That order is load-bearing: `rustup target add` must run before `cargo
/// build`. The builder images add their targets at image-build time, bound to
/// that image's toolchain, so a source tree containing a `rust-toolchain.toml`
/// makes rustup switch to the toolchain that file names — one with no targets
/// installed — and the build fails with an `error[E0463]` naming a missing
/// `core` crate, which reads like a broken image rather than a missing target.
/// Installing it here fixes it for any consumer repo that pins its toolchain,
/// which is a case `paws` explicitly supports.
fn cross_build_pipeline_args(
    prebuilt: &str,
    request: &BuildRequest<'_>,
    container_bin_path: &str,
    host_out_path: &str,
) -> Vec<String> {
    paws_core::Pipeline::from_image(prebuilt)
        .mount("/src", request.source_dir)
        .workdir("/src")
        .env("RUSTC_WRAPPER", NO_RUSTC_WRAPPER)
        .exec(["rustup", "target", "add", request.triple])
        .env(
            RELEASE_VERSION_ENV,
            request.builder_version.trim_start_matches('v'),
        )
        .exec([
            "cargo",
            "build",
            "--release",
            "--target",
            request.triple,
            "-p",
            request.package,
        ])
        .raw(vec![
            "file".into(),
            format!("--path={container_bin_path}"),
            "export".into(),
            format!("--path={host_out_path}"),
        ])
        .into_args()
}

/// Pulls the prebuilt builder image ([`prebuilt_image_candidate`]) —
/// `release.yaml`'s `build-builders` job pushes it before the target
/// matrix starts (`needs: [ci, build-builders]`), so it's always there by
/// the time this runs in CI — mounts `source_dir` into it, runs `cargo
/// build --release --target <triple> -p <package>` inside it, and exports
/// the resulting binary to `target/dagger-release/<triple>/<binary_name>`.
///
/// Deliberately pull-only, no local `docker-build` fallback: building
/// `./<builder_dir>/Dockerfile` from scratch here would mean every target
/// leg re-pays for a build `build-builders` already did once, the exact
/// duplicated cost prebuilt images exist to remove, and it would silently
/// mask a `build-builders` failure instead of surfacing it. Anything that
/// isn't paws's own release pipeline (a Dockerfile-less `builder_dir`, or
/// this exact version never pushed) fails loudly here instead.
pub async fn build_binary(request: &BuildRequest<'_>) -> Result<PathBuf> {
    let file_name = binary_file_name(request.binary_name, request.triple);
    let container_bin_path = format!("target/{}/release/{}", request.triple, file_name);

    let out_dir = Path::new("target")
        .join("dagger-release")
        .join(request.triple);
    tokio::fs::create_dir_all(&out_dir)
        .await
        .context("failed to create release output directory")?;
    let out_path = out_dir.join(&file_name);

    let prebuilt = prebuilt_image_candidate(request.builder_dir, request.builder_version);
    if !paws_dagger::remote_image_exists_with_retry(&prebuilt).await {
        anyhow::bail!(
            "prebuilt builder image {prebuilt} not found - push it first (docker compose build \
             && docker compose push against ./compose.yml, or let release.yaml's build-builders \
             job do it) before running `paws release --target {}`",
            request.triple
        );
    }

    let args = cross_build_pipeline_args(
        &prebuilt,
        request,
        &container_bin_path,
        &out_path.to_string_lossy(),
    );

    paws_dagger::core(&args)
        .await
        .with_context(|| format!("dagger build failed for target {}", request.triple))?;
    Ok(out_path)
}

/// Same contract as [`build_binary`], but for repos outside `paws`'s own —
/// ones with no `builders/` directory and no prebuilt `paws-builders` image
/// to pull. Builds `builder_dir` (normally
/// [`write_generic_builder_dockerfile`]'s output) locally via Dagger's
/// `docker-build` (mirrors `paws-tauri::dagger_pipeline_args`'s
/// `host directory --path=<dir> docker-build` chain) instead of pulling a
/// prebuilt image — the one-time Dockerfile build cost that model exists to
/// avoid inside `paws`'s own release pipeline doesn't apply here, since
/// there's no `build-builders` job in a target repo to have paid it already.
/// `request.builder_dir` is ignored in favor of `local_builder_dir` — kept
/// as a separate parameter (rather than repurposing the field) so callers
/// can't accidentally pass a paws-relative `builder_dir` here by habit.
pub async fn build_binary_local(
    request: &BuildRequest<'_>,
    local_builder_dir: &Path,
) -> Result<PathBuf> {
    anyhow::ensure!(
        local_build_targets().contains(&request.triple),
        "--local-build only supports {}; got {}",
        local_build_targets().join(", "),
        request.triple
    );

    let file_name = binary_file_name(request.binary_name, request.triple);
    let container_bin_path = format!("target/{}/release/{}", request.triple, file_name);

    let out_dir = Path::new("target")
        .join("dagger-release")
        .join(request.triple);
    tokio::fs::create_dir_all(&out_dir)
        .await
        .context("failed to create release output directory")?;
    let out_path = out_dir.join(&file_name);

    // Same `rustup target add` ordering as `cross_build_pipeline_args` — see
    // its doc comment. This path builds the Dockerfile locally rather than
    // pulling a prebuilt image, but the toolchain-override problem is
    // identical.
    let args = paws_core::Pipeline::from_host_dockerfile(&local_builder_dir.to_string_lossy())
        .mount("/src", request.source_dir)
        .workdir("/src")
        .env("RUSTC_WRAPPER", NO_RUSTC_WRAPPER)
        .exec(["rustup", "target", "add", request.triple])
        .env(
            RELEASE_VERSION_ENV,
            request.builder_version.trim_start_matches('v'),
        )
        .exec([
            "cargo",
            "build",
            "--release",
            "--target",
            request.triple,
            "-p",
            request.package,
        ])
        .raw(vec![
            "file".into(),
            format!("--path={container_bin_path}"),
            "export".into(),
            format!("--path={}", out_path.display()),
        ])
        .into_args();

    paws_dagger::core(&args)
        .await
        .with_context(|| format!("dagger local build failed for target {}", request.triple))?;
    Ok(out_path)
}

/// Runs `binary_path --version` (or `wine <path> --version` for
/// [`SmokeTestSpec::wine`]) inside a Dagger container — `spec.platform`
/// drives cross-arch execution via Dagger's own QEMU-backed platform
/// support, never a manual `docker run --platform`/`cross`/`qemu-user`
/// setup. Returns the captured stdout so callers can assert on it.
pub async fn smoke_test(binary_path: &Path, spec: &SmokeTestSpec) -> Result<String> {
    let mut args: Vec<String> = vec!["container".into()];
    if let Some(platform) = spec.platform {
        args.push(format!("--platform={platform}"));
    }
    args.push("from".into());
    args.push(format!("--address={}", spec.image));

    let container_path = if spec.wine { "/work/paws.exe" } else { "/paws" };
    args.extend([
        "with-mounted-file".into(),
        format!("--path={container_path}"),
        format!("--source={}", binary_path.display()),
    ]);

    if spec.wine {
        args.extend([
            "with-exec".into(),
            format!("--args=wine,{container_path},--version"),
        ]);
    } else {
        args.extend([
            "with-exec".into(),
            format!("--args=chmod,+x,{container_path}"),
        ]);
        args.extend([
            "with-exec".into(),
            format!("--args={container_path},--version"),
        ]);
    }
    args.push("stdout".into());

    paws_dagger::core(&args).await.context("smoke test failed")
}

/// Zips `files` (paths relative to `working_dir`) into `archive_path`, junking
/// their directory structure (flat archive: just the binary at the top
/// level). Shells to the system `zip` — a plain host utility, not a second
/// build/execution backend, so it stays outside the Dagger-routing concern
/// `build_binary`/`smoke_test` exist to satisfy.
pub async fn package_zip(working_dir: &Path, archive_path: &Path, files: &[String]) -> Result<()> {
    if let Some(parent) = archive_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .context("failed to create archive output directory")?;
    }

    let output = Command::new("zip")
        .current_dir(working_dir)
        .arg("-j") // junk paths: flatten into the archive root
        .arg(archive_path)
        .args(files)
        .output()
        .await
        .context("failed to spawn `zip` — is it installed and on PATH?")?;

    if !output.status.success() {
        anyhow::bail!("`zip` failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(())
}

/// One release in a `GET /releases` listing, reduced to what the
/// duplicate-detection and draft rules decide on. Parsed by a pure function
/// so those rules are testable without standing up a fixture server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReleaseRef {
    id: u64,
    draft: bool,
    /// How many assets the listing shows on it. Only used to tell an empty
    /// duplicate draft (safe to delete) from one that holds uploads.
    assets: usize,
}

/// Every release in a `GET /releases` payload whose `tag_name` is `tag`,
/// drafts included.
///
/// The listing is the only way to find a draft by tag: `GET
/// /releases/tags/{tag}` returns only published releases, so a draft is a
/// 404 there even though it exists. Listing drafts needs push access.
fn release_refs_matching_tag(body: &serde_json::Value, tag: &str) -> Vec<ReleaseRef> {
    body.as_array()
        .into_iter()
        .flatten()
        .filter(|release| release.get("tag_name").and_then(serde_json::Value::as_str) == Some(tag))
        .filter_map(|release| {
            let id = release.get("id").and_then(serde_json::Value::as_u64)?;
            let draft = release
                .get("draft")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let assets = release
                .get("assets")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            Some(ReleaseRef { id, draft, assets })
        })
        .collect()
}

/// What `paws release publish` should do for a tag, given every release
/// that points at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishTarget {
    /// Flip this draft to published.
    Draft(u64),
    /// Already published; nothing to do.
    AlreadyPublished(u64),
}

/// Picks the release `paws release publish` acts on. A lone draft is
/// published; a lone published release is a no-op, so re-running the
/// publish step is safe. Anything else is an error rather than a guess:
/// no release means the upload legs never ran, and more than one means a
/// create-race split the assets, which the verify gate should have stopped.
fn select_release_to_publish(releases: &[ReleaseRef], tag: &str) -> Result<PublishTarget> {
    match releases {
        [] => anyhow::bail!(
            "no release (draft or published) found for tag {tag}; run `paws release --draft \
             --tag {tag}` for each target first"
        ),
        [only] if only.draft => Ok(PublishTarget::Draft(only.id)),
        [only] => Ok(PublishTarget::AlreadyPublished(only.id)),
        many => {
            let ids: Vec<u64> = many.iter().map(|r| r.id).collect();
            anyhow::bail!(
                "{} releases point at tag {tag} ({ids:?}); refusing to publish one of them. \
                 Remove the duplicates so exactly one release holds every asset, then re-run.",
                many.len()
            )
        }
    }
}

/// What to do when the draft-mode lookup finds releases for a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DuplicateCleanup {
    /// The release to use: the lowest id, the same rule
    /// [`GitHubReleaseClient::converge_on_one_release`] uses.
    keep: u64,
    /// Duplicate drafts with no assets, safe to delete.
    delete: Vec<u64>,
}

/// Decides how the draft-mode lookup resolves the releases pointing at
/// `tag`. `None` means there is none yet.
///
/// One release is used as-is. With duplicates, the lowest id is kept and
/// every other release must be an empty draft, which is deleted: those are
/// leftovers of a create-race and losing them loses nothing. A duplicate
/// that holds assets, or is already published, is not deleted and is an
/// error instead, because picking one would drop someone's uploads.
///
/// The kept release must itself still be a draft. Uploading clobbers
/// same-named assets, so reusing a published release would replace live
/// downloads before `verify` ever ran; a published release is immutable, and
/// the fix is a new tag, not a re-upload.
fn plan_duplicate_cleanup(releases: &[ReleaseRef], tag: &str) -> Result<Option<DuplicateCleanup>> {
    let Some(kept) = releases.iter().min_by_key(|release| release.id) else {
        return Ok(None);
    };
    let keep = kept.id;
    if !kept.draft {
        anyhow::bail!(
            "release {keep} for tag {tag} is already published; a release is immutable once \
             published, so nothing is uploaded into it. Cut a new tag instead."
        );
    }
    let (delete, blocking): (Vec<&ReleaseRef>, Vec<&ReleaseRef>) = releases
        .iter()
        .filter(|release| release.id != keep)
        .partition(|release| release.draft && release.assets == 0);
    if !blocking.is_empty() {
        let describe: Vec<String> = blocking
            .iter()
            .map(|release| {
                format!(
                    "{} ({}, {} asset(s))",
                    release.id,
                    if release.draft { "draft" } else { "published" },
                    release.assets
                )
            })
            .collect();
        anyhow::bail!(
            "{} releases point at tag {tag}; keeping {keep}, but these duplicates hold assets or \
             are published and will not be deleted automatically: {}. Delete the wrong ones \
             by hand, then re-run.",
            releases.len(),
            describe.join(", ")
        );
    }
    Ok(Some(DuplicateCleanup {
        keep,
        delete: delete.iter().map(|release| release.id).collect(),
    }))
}

/// The state of a release `verify` checked and `publish` must still find:
/// its id and every asset's `sha256:` digest, by asset name. Printed by
/// `paws release manifest` and passed back to `paws release publish` so the
/// release that goes public is the one that was verified.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReleaseManifest {
    pub release_id: u64,
    pub assets: std::collections::BTreeMap<String, String>,
}

/// Builds a [`ReleaseManifest`] from a release's asset listing. Every asset
/// must carry GitHub's `digest` (`"sha256:<hex>"`); one without it is an
/// error rather than an entry that would compare equal to anything.
fn manifest_from_assets(release_id: u64, assets: &[serde_json::Value]) -> Result<ReleaseManifest> {
    let mut map = std::collections::BTreeMap::new();
    for asset in assets {
        let name = asset
            .get("name")
            .and_then(serde_json::Value::as_str)
            .context("release asset without a name")?;
        let digest = asset
            .get("digest")
            .and_then(serde_json::Value::as_str)
            .filter(|digest| digest.starts_with("sha256:"))
            .with_context(|| {
                format!("release asset {name} on release {release_id} has no sha256 digest")
            })?;
        map.insert(name.to_string(), digest.to_string());
    }
    Ok(ReleaseManifest {
        release_id,
        assets: map,
    })
}

/// Compares the release about to be published with the one `verify`
/// checked. Any difference — another release, an asset added, removed or
/// replaced — is an error listing what changed.
fn check_manifest(expected: &ReleaseManifest, actual: &ReleaseManifest) -> Result<()> {
    let problems = manifest_differences(expected, actual);
    if problems.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "the release changed since it was verified, refusing to publish it: {}",
        problems.join("; ")
    )
}

/// Every way `actual` differs from `expected`, one line each.
fn manifest_differences(expected: &ReleaseManifest, actual: &ReleaseManifest) -> Vec<String> {
    let mut problems = Vec::new();
    if expected.release_id != actual.release_id {
        problems.push(format!(
            "release id is {}, expected {}",
            actual.release_id, expected.release_id
        ));
    }
    for (name, digest) in &expected.assets {
        match actual.assets.get(name) {
            None => problems.push(format!("{name} is gone")),
            Some(now) if now != digest => {
                problems.push(format!("{name} changed from {digest} to {now}"));
            }
            Some(_) => {}
        }
    }
    for name in actual.assets.keys() {
        if !expected.assets.contains_key(name) {
            problems.push(format!("{name} was added"));
        }
    }
    problems
}

/// Checks the release re-read after the publish `PATCH`: it must be the
/// release that was published (`id`), no longer a draft, and — when
/// `expected` is given — carry exactly the verified asset digests. Any
/// difference is an error, so a publish that went wrong is a red job.
fn check_published_release(
    id: u64,
    release: &serde_json::Value,
    expected: Option<(&ReleaseManifest, &ReleaseManifest)>,
) -> Result<()> {
    let mut problems = Vec::new();
    match release.get("id").and_then(serde_json::Value::as_u64) {
        Some(now) if now == id => {}
        now => problems.push(format!("release id is {now:?}, expected {id}")),
    }
    if release.get("draft").and_then(serde_json::Value::as_bool) != Some(false) {
        problems.push("it is still a draft".to_string());
    }
    if let Some((expected, actual)) = expected {
        problems.extend(manifest_differences(expected, actual));
    }
    if problems.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "release {id} was published, but re-reading it does not match: {}",
        problems.join("; ")
    )
}

/// Releases and assets are listed 100 per page, the most GitHub allows.
const PER_PAGE: usize = 100;
/// Upper bound on pages followed, so a misbehaving API can't loop forever.
const MAX_PAGES: usize = 100;

/// `url` with the paging query for `page` (1-based) appended.
fn page_url(url: &str, page: usize) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}per_page={PER_PAGE}&page={page}")
}

/// A page shorter than [`PER_PAGE`] is the last one.
const fn is_last_page(page_len: usize) -> bool {
    page_len < PER_PAGE
}

/// Outcome of [`GitHubReleaseClient::publish_draft_release`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    /// The draft with this id was published.
    Published(u64),
    /// The release with this id was already published; nothing changed.
    AlreadyPublished(u64),
}

/// Whether a `POST /releases`' `422 Unprocessable Entity` body is GitHub's
/// specific "a release for this tag already exists" error, as opposed to
/// some other validation failure — checked as a plain substring rather than
/// parsing the full `{"errors": [{"code": ..., "field": ...}]}` shape,
/// since `code":"already_exists"` combined with `field":"tag_name"` is
/// specific enough not to false-positive on an unrelated 422, and doesn't
/// require pinning to GitHub's exact error-array field ordering.
fn is_tag_already_exists_error(response_body: &str) -> bool {
    response_body.contains("\"code\":\"already_exists\"") && response_body.contains("\"tag_name\"")
}

/// Minimal GitHub REST API client for release publishing: get-or-create a
/// release for a tag, then upload (or replace) an asset on it. Plain HTTPS
/// calls, not a process spawn, so this isn't part of the Dagger-routing
/// concern either.
pub struct GitHubReleaseClient {
    pub owner: String,
    pub repo: String,
    pub token: String,
    client: reqwest::Client,
    /// Points requests at a local fixture server instead of the real
    /// GitHub API — always `None` outside of test/fixture use, see
    /// [`with_base_url_for_tests`](Self::with_base_url_for_tests).
    base_override: Option<String>,
}

/// Hand-written, not derived: `token` is a live GitHub credential and this
/// client is a natural thing to `{:?}` into an error context when a release
/// call fails.
impl std::fmt::Debug for GitHubReleaseClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubReleaseClient")
            .field("owner", &self.owner)
            .field("repo", &self.repo)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// The name GitHub actually stores an uploaded asset under. It rewrites
/// anything outside `A-Za-z0-9._-` to `.`, so `odin+huginn-3.8.2-….zip` is
/// published as `odin.huginn-3.8.2-….zip`. Matching an asset by the local
/// file name alone therefore misses it: the upload succeeds and the
/// verification that follows reports the asset as missing from the release
/// it was just added to (seen on mbround18/valheim-docker's v3.8.2).
fn github_asset_name(file_name: &str) -> String {
    file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '.'
            }
        })
        .collect()
}

/// A local file to attach to a release, from [`check_release_assets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub path: PathBuf,
    /// The name GitHub will list it under (see [`github_asset_name`]).
    pub name: String,
}

/// Checks every `--asset` path before anything is tagged or uploaded, and
/// reports every problem at once: a missing path, a directory, an empty file
/// (GitHub rejects those), a leading dot (GitHub renames those), or two
/// files that would replace each other under the same asset name.
pub fn check_release_assets(paths: &[String]) -> Result<Vec<ReleaseAsset>> {
    let mut assets: Vec<ReleaseAsset> = Vec::new();
    let mut problems = Vec::new();
    for path in paths {
        let size = match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => {
                problems.push(format!("{path} is not a file"));
                continue;
            }
            Err(error) => {
                problems.push(format!("{path}: {error}"));
                continue;
            }
        };
        let path = PathBuf::from(path);
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            problems.push(format!("{} has no usable file name", path.display()));
            continue;
        };
        let name = github_asset_name(file_name);
        if size == 0 {
            problems.push(format!("{} is empty", path.display()));
        }
        if name.starts_with('.') {
            problems.push(format!("{} would start with a dot", path.display()));
        }
        if let Some(other) = assets.iter().find(|asset| asset.name == name) {
            problems.push(format!(
                "{} and {} would both be uploaded as {name}",
                other.path.display(),
                path.display()
            ));
        }
        assets.push(ReleaseAsset { path, name });
    }
    if problems.is_empty() {
        return Ok(assets);
    }
    anyhow::bail!("can't attach these assets: {}", problems.join("; "))
}

/// The upload `Content-Type` for a file, by extension.
fn asset_content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("json") => "application/json",
        Some("zip") => "application/zip",
        Some("gz" | "tgz") => "application/gzip",
        Some("xpi") => "application/x-xpinstall",
        Some("txt" | "sha256") => "text/plain",
        _ => "application/octet-stream",
    }
}

impl GitHubReleaseClient {
    pub fn new(owner: String, repo: String, token: String) -> Self {
        Self {
            owner,
            repo,
            token,
            client: reqwest::Client::new(),
            base_override: None,
        }
    }

    /// Points every request this client makes at `base_url` instead of
    /// `https://api.github.com` — lets unit tests (in this crate or any
    /// downstream crate exercising this client, e.g. `paws-docs`'s
    /// `github-pages` provider tests) run the real request-building logic
    /// against a local fixture HTTP server. Never call this outside a test.
    #[doc(hidden)]
    pub fn with_base_url_for_tests(mut self, base_url: String) -> Self {
        self.base_override = Some(base_url);
        self
    }

    fn api_base(&self) -> String {
        if let Some(base) = &self.base_override {
            return format!("{base}/repos/{}/{}", self.owner, self.repo);
        }
        format!("https://api.github.com/repos/{}/{}", self.owner, self.repo)
    }

    /// Asset uploads go to their own host.
    fn upload_base(&self) -> String {
        if self.base_override.is_some() {
            return self.api_base();
        }
        format!(
            "https://uploads.github.com/repos/{}/{}",
            self.owner, self.repo
        )
    }

    fn auth_headers(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        builder
            .bearer_auth(&self.token)
            .header("User-Agent", "paws-release")
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    /// Looks up the release for `tag`, returning `None` on a 404 (no release
    /// yet) rather than erroring — callers decide what a miss means.
    async fn fetch_release_by_tag(&self, tag: &str) -> Result<Option<u64>> {
        let get_url = format!("{}/releases/tags/{tag}", self.api_base());
        let response = self
            .auth_headers(self.client.get(&get_url))
            .send()
            .await
            .context("failed to query release by tag")?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            anyhow::bail!("unexpected status querying release: {}", response.status());
        }
        let body: serde_json::Value = response
            .json()
            .await
            .context("failed to parse release response")?;
        body.get("id")
            .and_then(serde_json::Value::as_u64)
            .context("release response missing id")
            .map(Some)
    }

    /// Finds the release for `tag`, creating it (as a prerelease if
    /// `prerelease` is true) if it doesn't exist yet. Returns the release id.
    ///
    /// Handles the race a parallel per-target release matrix (`release.yaml`)
    /// creates for real: two legs can both see "no release yet" and both
    /// attempt to create one — GitHub accepts the first and rejects the
    /// second with `422 Unprocessable Entity` /
    /// `{"code":"already_exists","field":"tag_name"}` (verified for real
    /// against a genuine `v0.0.1-prerelease.16` run: the `linux-gnu` and
    /// `linux-musl-x86_64` legs raced, `linux-musl-x86_64` lost and failed
    /// the whole job instead of just fetching the release the other leg had
    /// just created). Rather than treat that 422 as fatal, re-fetch by tag —
    /// the losing leg still gets a valid release id to upload its asset to.
    pub async fn get_or_create_release(&self, tag: &str, prerelease: bool) -> Result<u64> {
        self.get_or_create_release_as(tag, tag, prerelease, false)
            .await
    }

    /// Same as [`get_or_create_release`](Self::get_or_create_release), but a
    /// release it creates is a **draft**, so assets can be added to it before
    /// it is published — the only order GitHub's immutable releases allow.
    /// Publish it afterwards with
    /// [`publish_draft_release`](Self::publish_draft_release).
    ///
    /// The lookup lists releases instead of using `GET /releases/tags/{tag}`,
    /// which never returns drafts: the second matrix leg would otherwise miss
    /// the first leg's draft and create another. An existing draft for the
    /// tag is reused, lowest id first — the same rule
    /// `converge_on_one_release` uses. A tag whose release is already
    /// published is an error rather than a reuse (see
    /// [`plan_duplicate_cleanup`]): uploading would replace live assets.
    pub async fn get_or_create_draft_release(&self, tag: &str, prerelease: bool) -> Result<u64> {
        self.get_or_create_release_as(tag, tag, prerelease, true)
            .await
    }

    /// The existing release a create should reuse: by tag for published
    /// releases, by listing when drafts have to be visible too.
    ///
    /// In draft mode, duplicates left by an earlier create-race are resolved
    /// by [`plan_duplicate_cleanup`]: the lowest id is kept and empty
    /// duplicate drafts are deleted, so a re-run can recover instead of
    /// failing on the same duplicates every time.
    async fn find_existing_release(&self, tag: &str, include_drafts: bool) -> Result<Option<u64>> {
        if !include_drafts {
            return self.fetch_release_by_tag(tag).await;
        }
        let releases = self.release_refs_for_tag(tag).await?;
        let Some(plan) = plan_duplicate_cleanup(&releases, tag)? else {
            return Ok(None);
        };
        for duplicate in plan.delete {
            // The listing said it was empty; check again right before
            // deleting, so an upload that landed in between is never lost.
            let assets = self.list_assets(duplicate).await?;
            if !assets.is_empty() {
                anyhow::bail!(
                    "duplicate draft release {duplicate} for tag {tag} now holds {} asset(s); \
                     not deleting it. Keep one of {} and {duplicate}, then re-run.",
                    assets.len(),
                    plan.keep
                );
            }
            self.delete_release(duplicate).await.with_context(|| {
                format!("failed to remove empty duplicate draft {duplicate} for tag {tag}")
            })?;
            println!(
                "release: removed empty duplicate draft release {duplicate} for {tag}; using {}",
                plan.keep
            );
        }
        Ok(Some(plan.keep))
    }

    async fn get_or_create_release_as(
        &self,
        tag: &str,
        title: &str,
        prerelease: bool,
        draft: bool,
    ) -> Result<u64> {
        if let Some(id) = self.find_existing_release(tag, draft).await? {
            return Ok(id);
        }

        let create_url = format!("{}/releases", self.api_base());
        let body = serde_json::json!({
            "tag_name": tag,
            "name": title,
            "draft": draft,
            "prerelease": prerelease,
            "generate_release_notes": true,
        });
        let response = self
            .auth_headers(self.client.post(&create_url))
            .json(&body)
            .send()
            .await
            .context("failed to create release")?;

        if response.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            let text = response.text().await.unwrap_or_default();
            if is_tag_already_exists_error(&text) {
                return self
                    .find_existing_release(tag, draft)
                    .await?
                    .with_context(|| {
                        format!(
                            "release for tag {tag} reported as already existing, but a \
                         follow-up fetch found nothing"
                        )
                    });
            }
            anyhow::bail!(
                "failed to create release for tag {tag}: 422 Unprocessable Entity: {text}"
            );
        }
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("failed to create release for tag {tag}: {status}: {text}");
        }
        let body: serde_json::Value = response
            .json()
            .await
            .context("failed to parse created-release response")?;
        let created = body
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .context("created-release response missing id")?;

        self.converge_on_one_release(tag, created).await
    }

    /// Collapses a create-race down to a single release for `tag`.
    ///
    /// `paws release` runs once per target, in parallel, and each leg calls
    /// [`get_or_create_release`](Self::get_or_create_release). GitHub does
    /// *not* reject a second release for a tag that already exists as a git
    /// tag — which every `paws` release does, since the tag is pushed before
    /// the build — so two legs that miss each other's `GET` both create one
    /// and both get a 201. The assets then split across two releases and each
    /// leg reports success, because from its own side nothing failed. That is
    /// exactly what happened on `v0.0.1-prerelease.40`: 6 assets on one
    /// release, 1 on the other.
    ///
    /// The rule is "lowest id wins", which every racing leg computes the same
    /// way without coordinating: whoever is not the winner deletes the empty
    /// release it just made and adopts the winner. Deleting a release does not
    /// delete the git tag.
    ///
    /// Retried briefly because a just-created release is not always visible to
    /// the list endpoint immediately — a single check can miss the very
    /// duplicate it exists to find.
    async fn converge_on_one_release(&self, tag: &str, created: u64) -> Result<u64> {
        const ATTEMPTS: usize = 3;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(750)).await;
            }
            let ids = self.release_ids_for_tag(tag).await?;
            let Some(&winner) = ids.iter().min() else {
                continue;
            };
            if ids.len() < 2 {
                continue;
            }
            if winner == created {
                // We are the winner; the other legs will drop theirs.
                return Ok(created);
            }
            // Ours is a duplicate. It has no assets yet — this runs before
            // anything is uploaded — so removing it loses nothing.
            self.delete_release(created).await.with_context(|| {
                format!("failed to remove duplicate release {created} for tag {tag}")
            })?;
            println!(
                "release: another job created release {winner} for {tag} first;                  dropped the duplicate {created} and will publish to {winner}"
            );
            return Ok(winner);
        }
        Ok(created)
    }

    /// Every release id pointing at `tag`, drafts included (given push
    /// access). More than one means a create-race.
    async fn release_ids_for_tag(&self, tag: &str) -> Result<Vec<u64>> {
        Ok(self
            .release_refs_for_tag(tag)
            .await?
            .into_iter()
            .map(|release| release.id)
            .collect())
    }

    /// Every release pointing at `tag`, across every page of the listing:
    /// a repo with more than 100 releases would otherwise hide the tag's
    /// release (or its duplicate) on a later page.
    async fn release_refs_for_tag(&self, tag: &str) -> Result<Vec<ReleaseRef>> {
        let url = format!("{}/releases", self.api_base());
        let releases = self.get_all_pages(&url, "releases").await?;
        Ok(release_refs_matching_tag(
            &serde_json::Value::Array(releases),
            tag,
        ))
    }

    /// Every asset on `release_id`, across every page.
    async fn list_assets(&self, release_id: u64) -> Result<Vec<serde_json::Value>> {
        let url = format!("{}/releases/{release_id}/assets", self.api_base());
        self.get_all_pages(&url, "release assets").await
    }

    /// GETs `url` page by page ([`PER_PAGE`] items each) and concatenates
    /// the JSON arrays, stopping at the first short page.
    async fn get_all_pages(&self, url: &str, what: &str) -> Result<Vec<serde_json::Value>> {
        let mut items = Vec::new();
        for page in 1..=MAX_PAGES {
            let response = self
                .auth_headers(self.client.get(page_url(url, page)))
                .send()
                .await
                .with_context(|| format!("failed to list {what}"))?;
            if !response.status().is_success() {
                anyhow::bail!("unexpected status listing {what}: {}", response.status());
            }
            let batch: Vec<serde_json::Value> = response
                .json()
                .await
                .with_context(|| format!("failed to parse {what} listing"))?;
            let last = is_last_page(batch.len());
            items.extend(batch);
            if last {
                return Ok(items);
            }
        }
        anyhow::bail!("listing {what} did not end within {MAX_PAGES} pages")
    }

    async fn delete_release(&self, release_id: u64) -> Result<()> {
        let url = format!("{}/releases/{release_id}", self.api_base());
        let response = self
            .auth_headers(self.client.delete(&url))
            .send()
            .await
            .context("failed to delete release")?;
        if !response.status().is_success() && response.status() != reqwest::StatusCode::NOT_FOUND {
            anyhow::bail!("unexpected status deleting release: {}", response.status());
        }
        Ok(())
    }

    /// Confirms `asset_name` is visible on the release the *tag* resolves to.
    ///
    /// An upload can succeed and still leave the release users see incomplete:
    /// if a create-race put the asset on a duplicate release, the uploading
    /// job's own view is perfectly consistent and it reports success, while
    /// `GET /releases/tags/{tag}` — the view `install.sh`, `actions/paws-up`
    /// and the Releases page all use — is missing that platform.
    ///
    /// `converge_on_one_release` is what
    /// prevents that; this is the check that the prevention worked, so the
    /// failure mode is a red job rather than a release that looks fine until
    /// someone on the missing platform tries to install it.
    pub async fn verify_asset_published(&self, tag: &str, asset_name: &str) -> Result<()> {
        let canonical = self
            .fetch_release_by_tag(tag)
            .await?
            .with_context(|| format!("no release found for tag {tag} after uploading"))?;

        if self
            .find_existing_asset_id(canonical, asset_name)
            .await?
            .is_some()
        {
            return Ok(());
        }

        let ids = self.release_ids_for_tag(tag).await.unwrap_or_default();
        anyhow::bail!(
            "{asset_name} was uploaded, but it is not on the release that tag {tag} resolves to \
             (release {canonical}). Releases currently pointing at this tag: {ids:?}. A duplicate \
             release would split the assets across two entries, leaving the published release \
             missing this platform."
        )
    }

    /// [`verify_asset_published`](Self::verify_asset_published) for the
    /// draft flow: the release is not published yet, so it cannot be found
    /// by tag. Instead, exactly one release (draft or not) must point at
    /// `tag` — a second one means a create-race split the assets — and
    /// `asset_name` must be on it.
    pub async fn verify_asset_staged(&self, tag: &str, asset_name: &str) -> Result<()> {
        let ids = self.release_ids_for_tag(tag).await?;
        let release = match ids.as_slice() {
            [] => {
                anyhow::bail!("no release (draft or published) found for tag {tag} after uploading")
            }
            [only] => *only,
            many => anyhow::bail!(
                "{asset_name} was uploaded, but {} releases point at tag {tag} ({many:?}). A \
                 duplicate release splits the assets, leaving the one that gets published \
                 missing this platform.",
                many.len()
            ),
        };
        if self
            .find_existing_asset_id(release, asset_name)
            .await?
            .is_some()
        {
            return Ok(());
        }
        anyhow::bail!("{asset_name} was uploaded, but it is not on release {release} for tag {tag}")
    }

    /// Publishes the draft release for `tag` (`PATCH /releases/{id}` with
    /// `draft: false`). Only `draft` is sent, so the `prerelease` flag the
    /// draft was created with is kept. A tag whose release is already
    /// published is a no-op success; a tag with no release, or with more
    /// than one, is an error.
    ///
    /// With `expected` (from [`release_manifest`](Self::release_manifest),
    /// taken when the draft was verified), the release's id and every
    /// asset's digest are re-read immediately before the PATCH and must
    /// match it exactly; otherwise nothing is published.
    ///
    /// After the PATCH the release is re-read and must be published, under
    /// the same id, with (given `expected`) the same asset digests; anything
    /// else is an error.
    pub async fn publish_draft_release(
        &self,
        tag: &str,
        expected: Option<&ReleaseManifest>,
    ) -> Result<PublishOutcome> {
        let releases = self.release_refs_for_tag(tag).await?;
        let target = select_release_to_publish(&releases, tag)?;
        let (PublishTarget::Draft(id) | PublishTarget::AlreadyPublished(id)) = target;
        if let Some(expected) = expected {
            let actual = manifest_from_assets(id, &self.list_assets(id).await?)?;
            check_manifest(expected, &actual)?;
        }
        if let PublishTarget::AlreadyPublished(id) = target {
            return Ok(PublishOutcome::AlreadyPublished(id));
        }
        self.publish_release_id(id, tag, expected).await?;
        Ok(PublishOutcome::Published(id))
    }

    /// Whether `tag` exists as a git tag. Publishing a release for a tag
    /// that doesn't would make GitHub create it on the default branch.
    pub async fn tag_exists(&self, tag: &str) -> Result<bool> {
        let url = format!("{}/git/ref/tags/{tag}", self.api_base());
        let response = self
            .auth_headers(self.client.get(&url))
            .send()
            .await
            .context("failed to look up the tag")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if !response.status().is_success() {
            anyhow::bail!("unexpected status looking up {tag}: {}", response.status());
        }
        Ok(true)
    }

    /// Publishes the release for an existing `tag` with `assets` on it,
    /// never showing it without them: stages it with
    /// [`stage_with_assets`](Self::stage_with_assets) and only then
    /// publishes. An error at any step leaves the draft unpublished, so
    /// calling this again resumes.
    pub async fn publish_with_assets(
        &self,
        tag: &str,
        title: &str,
        assets: &[ReleaseAsset],
    ) -> Result<u64> {
        let staged = self.stage_with_assets(tag, title, assets).await?;
        self.publish_release_id(staged.release_id, tag, Some(&staged))
            .await?;
        Ok(staged.release_id)
    }

    /// Puts `assets` on a draft release for an existing `tag` (reusing one a
    /// failed run left behind), checks they all arrived, and leaves it a
    /// draft. A tag whose release is already published is an error.
    pub async fn stage_with_assets(
        &self,
        tag: &str,
        title: &str,
        assets: &[ReleaseAsset],
    ) -> Result<ReleaseManifest> {
        let id = self
            .get_or_create_release_as(tag, title, false, true)
            .await?;
        for asset in assets {
            self.upload_asset_with(
                id,
                &asset.path,
                asset_content_type(&asset.path),
                AssetUploadMode::Clobber,
            )
            .await?;
        }
        let staged = manifest_from_assets(id, &self.list_assets(id).await?)?;
        let missing: Vec<&str> = assets
            .iter()
            .map(|asset| asset.name.as_str())
            .filter(|name| !staged.assets.contains_key(*name))
            .collect();
        if !missing.is_empty() {
            anyhow::bail!(
                "draft release {id} for tag {tag} is missing {} after uploading; not publishing it",
                missing.join(", ")
            );
        }
        Ok(staged)
    }

    /// Flips draft release `id` to published and confirms it by re-reading.
    async fn publish_release_id(
        &self,
        id: u64,
        tag: &str,
        expected: Option<&ReleaseManifest>,
    ) -> Result<()> {
        let url = format!("{}/releases/{id}", self.api_base());
        let response = self
            .auth_headers(self.client.patch(&url))
            .json(&serde_json::json!({ "draft": false }))
            .send()
            .await
            .context("failed to publish release")?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("failed to publish release {id} for tag {tag}: {status}: {text}");
        }
        self.confirm_published(id, expected).await
    }

    /// Re-reads release `id` after publishing it; see
    /// [`check_published_release`].
    async fn confirm_published(&self, id: u64, expected: Option<&ReleaseManifest>) -> Result<()> {
        let url = format!("{}/releases/{id}", self.api_base());
        let response = self
            .auth_headers(self.client.get(&url))
            .send()
            .await
            .context("failed to re-read the published release")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "unexpected status re-reading published release {id}: {}",
                response.status()
            );
        }
        let release: serde_json::Value = response
            .json()
            .await
            .context("failed to parse the published release")?;
        let actual = match expected {
            Some(_) => Some(manifest_from_assets(id, &self.list_assets(id).await?)?),
            None => None,
        };
        check_published_release(id, &release, expected.zip(actual.as_ref()))
    }

    /// The id and asset digests of the tag's only release (draft or not), for
    /// `verify` to record and `publish` to check against. No release, or
    /// more than one, is an error, the same as for publishing.
    pub async fn release_manifest(&self, tag: &str) -> Result<ReleaseManifest> {
        let releases = self.release_refs_for_tag(tag).await?;
        let (PublishTarget::Draft(id) | PublishTarget::AlreadyPublished(id)) =
            select_release_to_publish(&releases, tag)?;
        manifest_from_assets(id, &self.list_assets(id).await?)
    }

    /// Uploads `file_path` as a release asset, replacing any existing asset
    /// with the same name first (mirrors `gh release upload --clobber`).
    /// Thin wrapper over [`upload_asset_with`](Self::upload_asset_with) —
    /// kept as the stable public entry point `paws release` already calls.
    pub async fn upload_asset(&self, release_id: u64, file_path: &Path) -> Result<()> {
        self.upload_asset_with(
            release_id,
            file_path,
            "application/zip",
            AssetUploadMode::Clobber,
        )
        .await
        .map(|_uploaded| ())
    }

    /// Same as [`upload_asset`](Self::upload_asset), but lets the caller
    /// pick the upload `Content-Type` and whether a same-named existing
    /// asset gets replaced ([`AssetUploadMode::Clobber`], `paws release`'s
    /// binaries — a re-run of the same tag should replace them) or left
    /// alone ([`AssetUploadMode::SkipIfExisting`], `paws helm --publish`'s
    /// chart packages — a previously-published version must never change
    /// underneath its already-recorded `index.yaml` digest). Returns
    /// whether it actually uploaded (`false` under `SkipIfExisting` means
    /// "already there, left as-is").
    pub async fn upload_asset_with(
        &self,
        release_id: u64,
        file_path: &Path,
        content_type: &str,
        mode: AssetUploadMode,
    ) -> Result<bool> {
        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .context("archive path has no file name")?
            .to_string();

        if let Some(asset_id) = self.find_existing_asset_id(release_id, &file_name).await? {
            match mode {
                AssetUploadMode::SkipIfExisting => return Ok(false),
                AssetUploadMode::Clobber => {
                    let delete_url = format!("{}/releases/assets/{asset_id}", self.api_base());
                    self.auth_headers(self.client.delete(&delete_url))
                        .send()
                        .await
                        .context("failed to delete existing asset")?;
                }
            }
        }

        let bytes = tokio::fs::read(file_path)
            .await
            .context("failed to read archive for upload")?;
        // The sanitized name is what GitHub would store anyway, and it needs
        // no URL escaping: a raw `&` or `#` would cut the name short.
        let upload_url = format!(
            "{}/releases/{release_id}/assets?name={}",
            self.upload_base(),
            github_asset_name(&file_name)
        );

        let response = self
            .auth_headers(self.client.post(&upload_url))
            .header("Content-Type", content_type)
            .body(bytes)
            .send()
            .await
            .context("failed to upload release asset")?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("failed to upload asset {file_name}: {status}: {text}");
        }
        Ok(true)
    }

    /// Looks up an existing asset named `file_name` on `release_id`,
    /// returning its id — best-effort: a failure to even list assets is
    /// treated as "none found" rather than erroring, since the upload
    /// itself will surface a clearer error if that turns out to matter.
    async fn find_existing_asset_id(
        &self,
        release_id: u64,
        file_name: &str,
    ) -> Result<Option<u64>> {
        let published_name = github_asset_name(file_name);
        let Ok(assets) = self.list_assets(release_id).await else {
            return Ok(None);
        };
        Ok(assets
            .iter()
            .find(|a| {
                let name = a.get("name").and_then(|n| n.as_str());
                // GitHub stores the asset under a sanitized name, so a file
                // whose name it rewrites must be matched by that name too.
                name == Some(file_name) || name == Some(published_name.as_str())
            })
            .and_then(|a| a.get("id"))
            .and_then(serde_json::Value::as_u64))
    }

    /// Fetches `path` at `git_ref` via the Contents API — decoded file
    /// bytes plus the blob `sha` a follow-up [`put_content`](Self::put_content)
    /// needs to update it in place. `None` on a 404 (no such file at that
    /// ref yet — e.g. a chart repo's first-ever publish, before
    /// `index.yaml` exists on the pages branch at all).
    pub async fn get_content(&self, path: &str, git_ref: &str) -> Result<Option<ContentFile>> {
        use base64::Engine;

        let url = format!("{}/contents/{path}?ref={git_ref}", self.api_base());
        let response = self
            .auth_headers(self.client.get(&url))
            .send()
            .await
            .context("failed to fetch file content")?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            anyhow::bail!(
                "unexpected status fetching {path}@{git_ref}: {}",
                response.status()
            );
        }

        let body: serde_json::Value = response
            .json()
            .await
            .context("failed to parse file content response")?;
        let sha = body
            .get("sha")
            .and_then(|v| v.as_str())
            .context("file content response missing sha")?
            .to_string();
        // The Contents API's `content` field is base64 with embedded
        // newlines (wrapped for readability) - strip them before decoding.
        let encoded: String = body
            .get("content")
            .and_then(|v| v.as_str())
            .context("file content response missing content")?
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let content = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .context("failed to decode file content")?;
        Ok(Some(ContentFile { content, sha }))
    }

    /// Creates or updates `path` on `branch` via the Contents API. Pass the
    /// `sha` from a prior [`get_content`](Self::get_content) call to update
    /// an existing file in place; omit it (`None`) only when the file is
    /// known not to exist yet — GitHub rejects a create-with-sha or an
    /// update-without-sha with a 409/422, so getting this wrong surfaces
    /// immediately rather than silently corrupting anything.
    pub async fn put_content(
        &self,
        path: &str,
        branch: &str,
        content: &[u8],
        message: &str,
        sha: Option<&str>,
    ) -> Result<()> {
        use base64::Engine;

        let url = format!("{}/contents/{path}", self.api_base());
        let mut body = serde_json::json!({
            "message": message,
            "content": base64::engine::general_purpose::STANDARD.encode(content),
            "branch": branch,
        });
        if let Some(sha) = sha {
            body["sha"] = serde_json::Value::String(sha.to_string());
        }

        let response = self
            .auth_headers(self.client.put(&url))
            .json(&body)
            .send()
            .await
            .context("failed to publish file content")?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("failed to publish {path} to {branch}: {status}: {text}");
        }
        Ok(())
    }

    /// `GET /repos/{owner}/{repo}/pages` — `None` on a 404 (Pages not
    /// configured at all yet), distinguishing that from a genuine API
    /// failure the same way [`get_content`](Self::get_content) does for a
    /// missing file (specs/005-close-remaining-cli research.md R4).
    pub async fn get_pages_config(&self) -> Result<Option<PagesConfig>> {
        let url = format!("{}/pages", self.api_base());
        let response = self
            .auth_headers(self.client.get(&url))
            .send()
            .await
            .context("failed to query the repository's Pages configuration")?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            anyhow::bail!(
                "unexpected status querying Pages configuration: {}",
                response.status()
            );
        }
        let body: serde_json::Value = response
            .json()
            .await
            .context("failed to parse Pages configuration response")?;
        let build_type = body
            .get("build_type")
            .and_then(|v| v.as_str())
            .unwrap_or("legacy")
            .to_string();
        Ok(Some(PagesConfig { build_type }))
    }

    /// `POST /repos/{owner}/{repo}/git/blobs` — uploads one file's raw
    /// content and returns its blob `sha`, which [`publish_tree`](Self::publish_tree)
    /// then references. Deliberately not a commit on its own (creating a
    /// blob alone doesn't touch the ref/history), so blob-creating many
    /// files ahead of one `publish_tree` call never triggers N separate
    /// push/webhook events (FR-003) the way N [`put_content`](Self::put_content)
    /// calls would.
    pub async fn create_blob(&self, content: &[u8]) -> Result<String> {
        use base64::Engine;

        let url = format!("{}/git/blobs", self.api_base());
        let body = serde_json::json!({
            "content": base64::engine::general_purpose::STANDARD.encode(content),
            "encoding": "base64",
        });
        let response = self
            .auth_headers(self.client.post(&url))
            .json(&body)
            .send()
            .await
            .context("failed to create a git blob")?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("failed to create a git blob: {status}: {text}");
        }
        let parsed: serde_json::Value = response
            .json()
            .await
            .context("failed to parse blob-create response")?;
        parsed
            .get("sha")
            .and_then(|v| v.as_str())
            .map(String::from)
            .context("blob-create response missing sha")
    }

    /// Publishes `files` (each already blob-created via [`create_blob`](Self::create_blob))
    /// to `branch` in exactly one commit: `POST .../git/trees` (with
    /// `base_tree` set to the branch's current tree, so untouched files
    /// survive), `POST .../git/commits`, then `PATCH .../git/refs/heads/{branch}`
    /// to fast-forward the branch onto it. This is the whole reason
    /// [`create_blob`](Self::create_blob) exists separately from the Contents API's
    /// [`put_content`](Self::put_content) — a multi-hundred-file docs tree
    /// publishes as one commit/one ref-update, not one `put_content` call
    /// (and one push event) per file (FR-003, research.md R4).
    // 113 lines, and deliberately one function: it is a single Git Trees
    // transaction — blobs, then a tree, then a commit, then one ref update —
    // where every step consumes the previous step's SHA. Splitting it would
    // produce four private helpers that can only ever be called in this order,
    // which hides the sequence rather than clarifying it.
    #[allow(clippy::too_many_lines)]
    pub async fn publish_tree(
        &self,
        branch: &str,
        files: &[(String, String)],
        message: &str,
    ) -> Result<()> {
        let ref_url = format!("{}/git/refs/heads/{branch}", self.api_base());
        let ref_response = self
            .auth_headers(self.client.get(&ref_url))
            .send()
            .await
            .context("failed to look up the target branch's current ref")?;
        if !ref_response.status().is_success() {
            let status = ref_response.status();
            let text = ref_response.text().await.unwrap_or_default();
            anyhow::bail!("failed to look up {branch}'s current ref: {status}: {text}");
        }
        let ref_body: serde_json::Value = ref_response
            .json()
            .await
            .context("failed to parse ref-lookup response")?;
        let parent_commit_sha = ref_body
            .get("object")
            .and_then(|o| o.get("sha"))
            .and_then(|v| v.as_str())
            .context("ref-lookup response missing object.sha")?
            .to_string();

        let commit_url = format!("{}/git/commits/{parent_commit_sha}", self.api_base());
        let commit_response = self
            .auth_headers(self.client.get(&commit_url))
            .send()
            .await
            .context("failed to look up the target branch's current commit")?;
        if !commit_response.status().is_success() {
            let status = commit_response.status();
            let text = commit_response.text().await.unwrap_or_default();
            anyhow::bail!("failed to look up commit {parent_commit_sha}: {status}: {text}");
        }
        let commit_body: serde_json::Value = commit_response
            .json()
            .await
            .context("failed to parse commit-lookup response")?;
        let base_tree = commit_body
            .get("tree")
            .and_then(|t| t.get("sha"))
            .and_then(|v| v.as_str())
            .context("commit-lookup response missing tree.sha")?
            .to_string();

        let tree_url = format!("{}/git/trees", self.api_base());
        let tree_entries: Vec<serde_json::Value> = files
            .iter()
            .map(|(path, sha)| {
                serde_json::json!({
                    "path": path,
                    "mode": "100644",
                    "type": "blob",
                    "sha": sha,
                })
            })
            .collect();
        let tree_response = self
            .auth_headers(self.client.post(&tree_url))
            .json(&serde_json::json!({ "base_tree": base_tree, "tree": tree_entries }))
            .send()
            .await
            .context("failed to create the publish tree")?;
        if !tree_response.status().is_success() {
            let status = tree_response.status();
            let text = tree_response.text().await.unwrap_or_default();
            anyhow::bail!("failed to create the publish tree: {status}: {text}");
        }
        let tree_body: serde_json::Value = tree_response
            .json()
            .await
            .context("failed to parse tree-create response")?;
        let new_tree_sha = tree_body
            .get("sha")
            .and_then(|v| v.as_str())
            .context("tree-create response missing sha")?
            .to_string();

        let new_commit_url = format!("{}/git/commits", self.api_base());
        let new_commit_response = self
            .auth_headers(self.client.post(&new_commit_url))
            .json(&serde_json::json!({
                "message": message,
                "tree": new_tree_sha,
                "parents": [parent_commit_sha],
            }))
            .send()
            .await
            .context("failed to create the publish commit")?;
        if !new_commit_response.status().is_success() {
            let status = new_commit_response.status();
            let text = new_commit_response.text().await.unwrap_or_default();
            anyhow::bail!("failed to create the publish commit: {status}: {text}");
        }
        let new_commit_body: serde_json::Value = new_commit_response
            .json()
            .await
            .context("failed to parse commit-create response")?;
        let new_commit_sha = new_commit_body
            .get("sha")
            .and_then(|v| v.as_str())
            .context("commit-create response missing sha")?
            .to_string();

        let update_ref_response = self
            .auth_headers(self.client.patch(&ref_url))
            .json(&serde_json::json!({ "sha": new_commit_sha }))
            .send()
            .await
            .context("failed to fast-forward the target branch")?;
        if !update_ref_response.status().is_success() {
            let status = update_ref_response.status();
            let text = update_ref_response.text().await.unwrap_or_default();
            anyhow::bail!("failed to update {branch} to the new commit: {status}: {text}");
        }
        Ok(())
    }
}

/// [`GitHubReleaseClient::get_pages_config`]'s result on a configured repo.
#[derive(Debug, Clone)]
pub struct PagesConfig {
    pub build_type: String,
}

/// A file fetched via [`GitHubReleaseClient::get_content`].
#[derive(Debug, Clone)]
pub struct ContentFile {
    pub content: Vec<u8>,
    pub sha: String,
}

/// Whether [`GitHubReleaseClient::upload_asset_with`] replaces a same-named
/// existing asset or leaves it alone — see that method's doc comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetUploadMode {
    Clobber,
    SkipIfExisting,
}

/// The release tag: `--tag` if given, else `$GITHUB_REF_NAME`, but only when
/// `$GITHUB_REF` says the run is on a tag. On a branch push or dispatch run
/// `GITHUB_REF_NAME` is the branch name, and using it would create a release
/// and a tag called `main`. Takes the env values as arguments so it is pure.
pub fn resolve_release_tag(
    explicit: Option<String>,
    github_ref: Option<&str>,
    github_ref_name: Option<&str>,
) -> Result<String> {
    if let Some(tag) = explicit {
        return Ok(tag);
    }
    let Some(ref_name) = github_ref_name.filter(|name| !name.is_empty()) else {
        anyhow::bail!("--tag is required (or run on a tag ref, where $GITHUB_REF_NAME is the tag)");
    };
    match github_ref {
        Some(git_ref) if git_ref.starts_with("refs/tags/") => Ok(ref_name.to_string()),
        Some(git_ref) => anyhow::bail!(
            "pass --tag; $GITHUB_REF is not a tag ({git_ref}), so $GITHUB_REF_NAME \
             ({ref_name}) is a branch or PR name, not a release tag"
        ),
        None => anyhow::bail!(
            "pass --tag; $GITHUB_REF is unset, so $GITHUB_REF_NAME ({ref_name}) \
             can't be confirmed to be a tag"
        ),
    }
}

/// Whether `paws release` uploads the packaged archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadMode {
    /// `--upload`.
    Upload,
    /// `--no-upload`.
    Skip,
    /// Neither flag: uploads as before, with a deprecation warning.
    ImplicitUpload,
}

impl UploadMode {
    /// From `--upload`/`--no-upload`. clap rejects both together; over MCP,
    /// where that check doesn't run, `--no-upload` wins as the safe choice.
    pub const fn from_flags(upload: bool, no_upload: bool) -> Self {
        match (upload, no_upload) {
            (_, true) => Self::Skip,
            (true, false) => Self::Upload,
            (false, false) => Self::ImplicitUpload,
        }
    }

    pub fn uploads(self) -> bool {
        self != Self::Skip
    }
}

/// The deprecation warning for an upload neither flag asked for, as written
/// to stderr: a plain line, plus a `::warning::` annotation under Actions.
pub fn implicit_upload_warning(in_actions: bool) -> String {
    use std::fmt::Write as _;

    let message = "paws release uploads by default without --upload; this is deprecated \
                   and a future major release will require --upload (pass --upload to \
                   keep uploading, or --no-upload to build and package only)";
    let mut out = format!("warning: {message}\n");
    if in_actions {
        let _ = writeln!(out, "::warning title=paws release::{message}");
    }
    out
}

/// Serves one canned JSON response per entry in `responses`, in order,
/// on freshly-accepted connections (each response closes the
/// connection so a keep-alive-capable client like `reqwest` can't
/// accidentally reuse a socket across two different fixture replies).
/// Returns every request's raw head+body text, in the order received,
/// for the caller to assert against.
#[cfg(test)]
async fn serve_fixture_responses(
    listener: tokio::net::TcpListener,
    responses: Vec<serde_json::Value>,
) -> Vec<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut requests = Vec::new();
    for body in responses {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap();
        requests.push(String::from_utf8_lossy(&buf[..n]).into_owned());

        let payload = body.to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.ok();
    }
    requests
}

/// A client that talks to `addr` instead of GitHub.
#[cfg(test)]
fn client_for(addr: std::net::SocketAddr) -> GitHubReleaseClient {
    GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
        .with_base_url_for_tests(format!("http://{addr}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_tag_wins_whatever_the_ref() {
        let tag = resolve_release_tag(
            Some("v1.2.3".to_string()),
            Some("refs/heads/main"),
            Some("main"),
        )
        .unwrap();
        assert_eq!(tag, "v1.2.3");
    }

    #[test]
    fn ref_name_is_the_tag_on_a_tag_ref() {
        let tag = resolve_release_tag(None, Some("refs/tags/v1.2.3"), Some("v1.2.3")).unwrap();
        assert_eq!(tag, "v1.2.3");
    }

    #[test]
    fn a_branch_ref_name_is_never_a_release_tag() {
        for git_ref in ["refs/heads/main", "refs/pull/7/merge"] {
            let err = resolve_release_tag(None, Some(git_ref), Some("main")).unwrap_err();
            assert!(err.to_string().starts_with("pass --tag"), "{err}");
        }
    }

    #[test]
    fn ref_name_without_a_ref_is_refused() {
        let err = resolve_release_tag(None, None, Some("main")).unwrap_err();
        assert!(err.to_string().starts_with("pass --tag"), "{err}");
    }

    #[test]
    fn no_tag_anywhere_is_an_error() {
        assert!(resolve_release_tag(None, Some("refs/tags/v1"), None).is_err());
        assert!(resolve_release_tag(None, Some("refs/tags/v1"), Some("")).is_err());
        assert!(resolve_release_tag(None, None, None).is_err());
    }

    #[test]
    fn upload_mode_follows_the_flags_and_no_upload_wins() {
        assert_eq!(UploadMode::from_flags(true, false), UploadMode::Upload);
        assert_eq!(UploadMode::from_flags(false, true), UploadMode::Skip);
        assert_eq!(UploadMode::from_flags(true, true), UploadMode::Skip);
        assert_eq!(
            UploadMode::from_flags(false, false),
            UploadMode::ImplicitUpload
        );
        assert!(UploadMode::ImplicitUpload.uploads());
        assert!(UploadMode::Upload.uploads());
        assert!(!UploadMode::Skip.uploads());
    }

    #[test]
    fn implicit_upload_warning_annotates_only_under_actions() {
        let plain = implicit_upload_warning(false);
        assert!(plain.starts_with("warning: "));
        assert!(plain.contains("--upload"));
        assert!(!plain.contains("::warning"));
        let actions = implicit_upload_warning(true);
        assert!(actions.contains("\n::warning title=paws release::"));
    }

    #[test]
    fn github_rewrites_an_asset_name_the_way_it_stores_it() {
        // The real case: `paws release --binary-name odin,huginn` packages
        // `odin+huginn-…`, and GitHub publishes it as `odin.huginn-…`.
        assert_eq!(
            github_asset_name("odin+huginn-3.8.2-x86_64-unknown-linux-gnu.zip"),
            "odin.huginn-3.8.2-x86_64-unknown-linux-gnu.zip"
        );
    }

    #[test]
    fn an_already_safe_asset_name_is_left_alone() {
        for name in [
            "paws-0.0.1-prerelease.49-x86_64-unknown-linux-gnu.zip",
            "chart-1.2.3.tgz",
            "odin_huginn.zip",
        ] {
            assert_eq!(
                github_asset_name(name),
                name,
                "{name} should not be rewritten"
            );
        }
    }

    #[test]
    fn every_character_github_disallows_becomes_a_dot() {
        assert_eq!(github_asset_name("a b+c,d:e.zip"), "a.b.c.d.e.zip");
    }

    #[test]
    fn detects_the_real_tag_already_exists_error_body() {
        // Captured verbatim from a real race: v0.0.1-prerelease.16's
        // linux-gnu and linux-musl-x86_64 release.yaml legs both tried to
        // create the same tag's release; linux-musl-x86_64 lost with
        // exactly this body.
        let body = r#"{"message":"Validation Failed","errors":[{"resource":"Release","code":"already_exists","field":"tag_name"}],"documentation_url":"https://docs.github.com/rest/releases/releases#create-a-release","status":"422"}"#;
        assert!(is_tag_already_exists_error(body));
    }

    #[test]
    fn does_not_misclassify_an_unrelated_422() {
        let body = r#"{"message":"Validation Failed","errors":[{"resource":"Release","code":"invalid","field":"name"}]}"#;
        assert!(!is_tag_already_exists_error(body));
        assert!(!is_tag_already_exists_error(""));
    }

    #[test]
    fn windows_targets_get_exe_suffix() {
        assert_eq!(
            binary_file_name("paws", "x86_64-pc-windows-gnu"),
            "paws.exe"
        );
        assert_eq!(binary_file_name("paws", "x86_64-unknown-linux-gnu"), "paws");
        assert_eq!(
            binary_file_name("paws", "x86_64-unknown-linux-musl"),
            "paws"
        );
        assert_eq!(
            binary_file_name("paws", "aarch64-unknown-linux-gnu"),
            "paws"
        );
    }

    #[test]
    fn archive_name_follows_convention() {
        assert_eq!(
            archive_name("paws", "0.0.1-prerelease.1", "x86_64-unknown-linux-gnu"),
            "paws-0.0.1-prerelease.1-x86_64-unknown-linux-gnu.zip"
        );
    }

    #[test]
    fn prebuilt_image_candidate_uses_the_builder_dir_basename() {
        assert_eq!(
            prebuilt_image_candidate("builders/linux-gnu", "v0.0.1-prerelease.1"),
            "ghcr.io/mbround18/paws-builders:linux-gnu-v0.0.1-prerelease.1"
        );
        assert_eq!(
            prebuilt_image_candidate("builders/macos", "v1.2.3"),
            "ghcr.io/mbround18/paws-builders:macos-v1.2.3"
        );
    }

    #[test]
    fn known_targets_each_have_a_matching_builder_dockerfile() {
        for target in known_targets() {
            let dockerfile = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(target.builder_dir)
                .join("Dockerfile");
            assert!(
                dockerfile.is_file(),
                "missing {dockerfile:?} for target {}",
                target.triple
            );
        }
    }

    #[test]
    fn write_generic_builder_dockerfile_materializes_the_embedded_dockerfile() {
        let dir = write_generic_builder_dockerfile().unwrap();
        let contents = std::fs::read_to_string(dir.join("Dockerfile")).unwrap();
        assert_eq!(contents, GENERIC_LINUX_GNU_DOCKERFILE);
    }

    #[test]
    fn generic_builder_dockerfile_matches_the_linux_gnu_builder() {
        // Deliberately the same file (see GENERIC_LINUX_GNU_DOCKERFILE's doc
        // comment) — this pins that assumption rather than letting the two
        // silently drift apart.
        let dockerfile = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("builders/linux-gnu/Dockerfile");
        let contents = std::fs::read_to_string(dockerfile).unwrap();
        assert_eq!(contents, GENERIC_LINUX_GNU_DOCKERFILE);
    }

    /// Regression guard for the release that broke on
    /// `v0.0.1-prerelease.39`: adding a `rust-toolchain.toml` to the repo made
    /// every cross target fail with an `error[E0463]` for a missing `core`, because
    /// rustup switched away from the builder image's toolchain (the one with
    /// the targets installed) and nothing re-added the target.
    #[test]
    fn the_target_is_installed_before_the_cross_build_runs() {
        let request = BuildRequest {
            builder_dir: "builders/linux-gnu",
            source_dir: ".",
            triple: "aarch64-unknown-linux-gnu",
            package: "paws-cli",
            binary_name: "paws",
            builder_version: "v0.0.1-prerelease.9",
        };
        let args = cross_build_pipeline_args(
            "ghcr.io/example/builders:linux-gnu",
            &request,
            "target/aarch64-unknown-linux-gnu/release/paws",
            "/host/out/paws",
        );

        let rustup = args
            .iter()
            .position(|a| a == "--args=rustup,target,add,aarch64-unknown-linux-gnu")
            .expect("the target must be installed inside the container");
        let build = args
            .iter()
            .position(|a| a.starts_with("--args=cargo,build,--release"))
            .expect("the cross build must run");
        assert!(
            rustup < build,
            "rustup target add must precede cargo build, got {args:?}"
        );

        // Never a compiler cache in a release build (see NO_RUSTC_WRAPPER).
        let wrapper = args
            .iter()
            .position(|a| a == "--name=RUSTC_WRAPPER")
            .expect("release builds pin RUSTC_WRAPPER");
        assert_eq!(args[wrapper + 1], "--value=");
        assert!(wrapper < build);

        // The build is told which release it is for, without the "v".
        let version = args
            .iter()
            .position(|a| a == "--name=PAWS_RELEASE_VERSION")
            .expect("release builds are given the release version");
        assert_eq!(args[version + 1], "--value=0.0.1-prerelease.9");
        assert!(version < build);

        // The export chain still terminates the pipeline.
        assert_eq!(args[args.len() - 4], "file");
        assert_eq!(args[args.len() - 2], "export");
        assert_eq!(args[args.len() - 1], "--path=/host/out/paws");
    }

    /// A host with sccache configured (as a `main` push in CI would be) still
    /// gets an uncached release build: nothing about sccache reaches the
    /// pipeline, and the wrapper is pinned off.
    #[test]
    // edition 2024 made `set_var` unsafe. Only names no other test in this
    // crate reads are set, so concurrent tests are unaffected.
    #[allow(unsafe_code)]
    fn a_release_build_ignores_sccache_in_the_host_environment() {
        unsafe {
            std::env::set_var("SCCACHE_BUCKET", "sccache");
            std::env::set_var("SCCACHE_AWS_ACCESS_KEY_ID", "AKIDEXAMPLE");
            std::env::set_var("SCCACHE_AWS_SECRET_ACCESS_KEY", "s3cr3t-value");
        }
        let request = BuildRequest {
            builder_dir: "builders/linux-gnu",
            source_dir: ".",
            triple: "x86_64-unknown-linux-gnu",
            package: "paws-cli",
            binary_name: "paws",
            builder_version: "v1",
        };
        let args = cross_build_pipeline_args("img", &request, "bin", "/host/out");
        unsafe {
            std::env::remove_var("SCCACHE_BUCKET");
            std::env::remove_var("SCCACHE_AWS_ACCESS_KEY_ID");
            std::env::remove_var("SCCACHE_AWS_SECRET_ACCESS_KEY");
        }
        assert!(
            !args.iter().any(|a| a.contains("sccache")
                || a.contains("SCCACHE_")
                // paws's own `PAWS_*` names contain "AWS_" too.
                || a.replace("PAWS_", "").contains("AWS_")
                || a == "with-secret-variable"),
            "{args:?}"
        );
        let wrapper = args
            .iter()
            .position(|a| a == "--name=RUSTC_WRAPPER")
            .unwrap();
        assert_eq!(args[wrapper + 1], "--value=");
    }

    #[tokio::test]
    async fn build_binary_local_rejects_unsupported_targets() {
        let request = BuildRequest {
            builder_dir: "unused",
            source_dir: ".",
            triple: "x86_64-apple-darwin",
            package: "paws-cli",
            binary_name: "paws",
            builder_version: "v0.0.0",
        };
        let err = build_binary_local(&request, Path::new("/tmp/does-not-matter"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--local-build only supports"));
    }

    #[tokio::test]
    async fn package_zip_produces_a_flat_archive_with_the_binary() {
        // `zip`/`unzip` aren't guaranteed to be on PATH (e.g. a bare
        // `rust:1-bookworm` container, which `paws-rust`'s own native CI
        // pipeline uses) — skip rather than fail when they're genuinely
        // absent, the same convention `paws-dagger`'s tests use for the
        // `dagger` CLI.
        if Command::new("zip").arg("--version").output().await.is_err() {
            return;
        }

        let dir = std::env::temp_dir().join(format!("paws-release-test-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let nested = dir.join("nested");
        tokio::fs::create_dir_all(&nested).await.unwrap();
        tokio::fs::write(nested.join("paws"), b"fake binary contents")
            .await
            .unwrap();

        let archive_path = dir.join("out").join("paws-test.zip");
        package_zip(&dir, &archive_path, &["nested/paws".to_string()])
            .await
            .unwrap();

        assert!(archive_path.is_file());

        // Unzip and verify the binary landed at the archive root (flattened),
        // not nested under "nested/".
        let list_output = Command::new("unzip")
            .arg("-l")
            .arg(&archive_path)
            .output()
            .await
            .unwrap();
        let listing = String::from_utf8_lossy(&list_output.stdout);
        assert!(listing.contains("paws"), "listing: {listing}");
        assert!(
            !listing.contains("nested/paws"),
            "expected a flat archive, got: {listing}"
        );

        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    // --- release create-race (v0.0.1-prerelease.40) --------------------------

    fn releases_matching_tag(body: &serde_json::Value, tag: &str) -> Vec<u64> {
        release_refs_matching_tag(body, tag)
            .into_iter()
            .map(|release| release.id)
            .collect()
    }

    /// The rule every racing leg has to compute identically without talking to
    /// the others: lowest id wins.
    #[test]
    fn duplicate_releases_for_a_tag_are_all_found() {
        let body = serde_json::json!([
            {"id": 381_570_157, "tag_name": "v0.0.1-prerelease.40"},
            {"id": 381_570_156, "tag_name": "v0.0.1-prerelease.40"},
            {"id": 381_570_100, "tag_name": "v0.0.1-prerelease.39"},
            {"tag_name": "v0.0.1-prerelease.40"},
        ]);
        let mut ids = releases_matching_tag(&body, "v0.0.1-prerelease.40");
        ids.sort_unstable();
        assert_eq!(
            ids,
            vec![381_570_156, 381_570_157],
            "both releases on the tag must be seen, and the one with no id ignored"
        );
        assert_eq!(
            ids.iter().min(),
            Some(&381_570_156),
            "the lowest id is the winner every leg converges on"
        );
    }

    #[test]
    fn a_tag_with_one_release_reports_no_duplicate() {
        let body = serde_json::json!([
            {"id": 7, "tag_name": "v1.0.0"},
            {"id": 8, "tag_name": "v1.0.1"},
        ]);
        assert_eq!(releases_matching_tag(&body, "v1.0.0"), vec![7]);
        assert_eq!(releases_matching_tag(&body, "v9.9.9").len(), 0);
    }

    #[test]
    fn a_non_array_release_listing_yields_nothing_rather_than_panicking() {
        let body = serde_json::json!({"message": "Not Found"});
        assert_eq!(releases_matching_tag(&body, "v1.0.0").len(), 0);
    }

    /// The failure this makes loud: the upload succeeded, but against a
    /// duplicate release, so the release the tag resolves to is missing that
    /// platform. Previously every leg reported success and the gap only showed
    /// up when someone tried to install.
    #[tokio::test]
    async fn verify_asset_published_fails_when_the_asset_is_on_another_release() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                // GET /releases/tags/{tag} -> the canonical release
                serde_json::json!({"id": 381_570_156}),
                // GET /releases/{id}/assets -> the platform is absent
                serde_json::json!([
                    {"id": 1, "name": "paws-x86_64-apple-darwin.zip"}
                ]),
                // GET /releases -> two releases share the tag
                serde_json::json!([
                    {"id": 381_570_156, "tag_name": "v0.0.1-prerelease.40"},
                    {"id": 381_570_157, "tag_name": "v0.0.1-prerelease.40"},
                ]),
            ],
        ));

        let client =
            GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
                .with_base_url_for_tests(format!("http://{addr}"));
        let error = client
            .verify_asset_published("v0.0.1-prerelease.40", "paws-x86_64-unknown-linux-musl.zip")
            .await
            .expect_err("a split release must not be reported as a success");
        let error = error.to_string();

        assert!(
            error.contains("paws-x86_64-unknown-linux-musl.zip"),
            "the error should name the missing asset: {error}"
        );
        assert!(
            error.contains("381570157"),
            "the error should name the duplicate releases so the cause is obvious: {error}"
        );

        server.await.unwrap();
    }

    #[tokio::test]
    async fn verify_asset_published_passes_when_the_asset_is_on_the_tags_release() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!({"id": 42}),
                serde_json::json!([
                    {"id": 9, "name": "paws-x86_64-unknown-linux-musl.zip"}
                ]),
            ],
        ));

        let client =
            GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
                .with_base_url_for_tests(format!("http://{addr}"));
        client
            .verify_asset_published("v1.0.0", "paws-x86_64-unknown-linux-musl.zip")
            .await
            .expect("the asset is on the release the tag resolves to");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn get_pages_config_parses_build_type_and_returns_none_on_404() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"build_type":"workflow"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
            request
        });

        let client =
            GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
                .with_base_url_for_tests(format!("http://{addr}"));
        let config = client.get_pages_config().await.unwrap();
        assert_eq!(config.unwrap().build_type, "workflow");

        let request = server.await.unwrap();
        assert!(request.starts_with("GET /repos/octo/repo/pages"));

        // Second server for the 404 case.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let response =
                "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
        });
        let client =
            GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
                .with_base_url_for_tests(format!("http://{addr}"));
        let config = client.get_pages_config().await.unwrap();
        assert!(config.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn publish_tree_constructs_the_correct_request_sequence_preserving_base_tree() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // publish_tree's exact sequence: GET ref -> GET commit -> POST tree
        // -> POST commit -> PATCH ref.
        let responses = vec![
            serde_json::json!({ "object": { "sha": "parent-commit-sha" } }),
            serde_json::json!({ "tree": { "sha": "base-tree-sha" } }),
            serde_json::json!({ "sha": "new-tree-sha" }),
            serde_json::json!({ "sha": "new-commit-sha" }),
            serde_json::json!({ "ref": "refs/heads/gh-pages" }),
        ];
        let server = tokio::spawn(serve_fixture_responses(listener, responses));

        let client =
            GitHubReleaseClient::new("octo".to_string(), "repo".to_string(), "t".to_string())
                .with_base_url_for_tests(format!("http://{addr}"));
        client
            .publish_tree(
                "gh-pages",
                &[("index.html".to_string(), "blob-sha-1".to_string())],
                "docs: publish",
            )
            .await
            .unwrap();

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 5);
        assert!(requests[0].starts_with("GET /repos/octo/repo/git/refs/heads/gh-pages"));
        assert!(requests[1].starts_with("GET /repos/octo/repo/git/commits/parent-commit-sha"));
        assert!(requests[2].starts_with("POST /repos/octo/repo/git/trees"));
        assert!(requests[2].contains("\"base_tree\":\"base-tree-sha\""));
        assert!(requests[2].contains("\"sha\":\"blob-sha-1\""));
        assert!(requests[3].starts_with("POST /repos/octo/repo/git/commits"));
        assert!(requests[3].contains("\"tree\":\"new-tree-sha\""));
        assert!(requests[3].contains("\"parents\":[\"parent-commit-sha\"]"));
        assert!(requests[4].starts_with("PATCH /repos/octo/repo/git/refs/heads/gh-pages"));
        assert!(requests[4].contains("\"sha\":\"new-commit-sha\""));
    }

    // --- draft releases (immutable-release support) ---------------------------

    /// Drafts only show up in the listing, so the listing parse has to keep
    /// them and carry the flag; a release with no `draft` field is published.
    #[test]
    fn release_listing_keeps_drafts_and_their_flag() {
        let body = serde_json::json!([
            {"id": 12, "tag_name": "v1.0.0", "draft": true},
            {"id": 11, "tag_name": "v1.0.0", "draft": false},
            {"id": 10, "tag_name": "v1.0.0"},
            {"id": 9, "tag_name": "v0.9.0", "draft": true},
        ]);
        assert_eq!(
            release_refs_matching_tag(&body, "v1.0.0"),
            vec![
                ReleaseRef {
                    id: 12,
                    draft: true,
                    assets: 0,
                },
                ReleaseRef {
                    id: 11,
                    draft: false,
                    assets: 0,
                },
                ReleaseRef {
                    id: 10,
                    draft: false,
                    assets: 0,
                },
            ]
        );
    }

    #[test]
    fn a_lone_draft_is_selected_for_publishing() {
        let releases = [ReleaseRef {
            id: 5,
            draft: true,
            assets: 0,
        }];
        assert_eq!(
            select_release_to_publish(&releases, "v1.0.0").unwrap(),
            PublishTarget::Draft(5)
        );
    }

    #[test]
    fn an_already_published_release_is_a_no_op() {
        let releases = [ReleaseRef {
            id: 5,
            draft: false,
            assets: 0,
        }];
        assert_eq!(
            select_release_to_publish(&releases, "v1.0.0").unwrap(),
            PublishTarget::AlreadyPublished(5)
        );
    }

    #[test]
    fn publishing_a_tag_with_no_release_is_an_error_naming_the_tag() {
        let error = select_release_to_publish(&[], "v1.0.0")
            .unwrap_err()
            .to_string();
        assert!(error.contains("v1.0.0"), "{error}");
        assert!(
            error.contains("--draft"),
            "should say how to stage one: {error}"
        );
    }

    #[test]
    fn publishing_refuses_to_pick_between_duplicate_releases() {
        let releases = [
            ReleaseRef {
                id: 5,
                draft: true,
                assets: 0,
            },
            ReleaseRef {
                id: 6,
                draft: true,
                assets: 0,
            },
        ];
        let error = select_release_to_publish(&releases, "v1.0.0")
            .unwrap_err()
            .to_string();
        assert!(error.contains("[5, 6]"), "{error}");
    }

    /// The race the draft flow has to survive: leg two must find leg one's
    /// draft through the listing (the by-tag endpoint can't see it) and
    /// reuse it instead of creating another.
    #[tokio::test]
    async fn draft_create_reuses_an_existing_draft_found_by_listing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![serde_json::json!([
                {"id": 31, "tag_name": "v1.0.0", "draft": true},
                {"id": 30, "tag_name": "v0.9.0"},
            ])],
        ));

        let id = client_for(addr)
            .get_or_create_draft_release("v1.0.0", false)
            .await
            .unwrap();
        assert_eq!(id, 31);

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1, "no create once a draft exists");
        assert!(requests[0].starts_with("GET /repos/octo/repo/releases?per_page=100"));
    }

    #[tokio::test]
    async fn draft_create_posts_a_draft_when_none_exists() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                // GET /releases -> nothing for this tag yet
                serde_json::json!([]),
                // POST /releases -> created
                serde_json::json!({"id": 40}),
                // converge: GET /releases -> just ours (three attempts)
                serde_json::json!([{"id": 40, "tag_name": "v1.0.0-rc.1", "draft": true}]),
                serde_json::json!([{"id": 40, "tag_name": "v1.0.0-rc.1", "draft": true}]),
                serde_json::json!([{"id": 40, "tag_name": "v1.0.0-rc.1", "draft": true}]),
            ],
        ));

        let id = client_for(addr)
            .get_or_create_draft_release("v1.0.0-rc.1", true)
            .await
            .unwrap();
        assert_eq!(id, 40);

        let requests = server.await.unwrap();
        assert!(requests[1].starts_with("POST /repos/octo/repo/releases"));
        assert!(requests[1].contains("\"draft\":true"), "{}", requests[1]);
        assert!(
            requests[1].contains("\"prerelease\":true"),
            "{}",
            requests[1]
        );
    }

    #[tokio::test]
    async fn verify_asset_staged_finds_the_asset_on_the_draft() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": true}]),
                serde_json::json!([{"id": 9, "name": "paws-x86_64-unknown-linux-musl.zip"}]),
            ],
        ));

        client_for(addr)
            .verify_asset_staged("v1.0.0", "paws-x86_64-unknown-linux-musl.zip")
            .await
            .expect("the asset is on the tag's only (draft) release");

        let requests = server.await.unwrap();
        assert!(requests[1].starts_with("GET /repos/octo/repo/releases/31/assets"));
    }

    #[tokio::test]
    async fn verify_asset_staged_fails_on_a_split_draft() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![serde_json::json!([
                {"id": 31, "tag_name": "v1.0.0", "draft": true},
                {"id": 32, "tag_name": "v1.0.0", "draft": true},
            ])],
        ));

        let error = client_for(addr)
            .verify_asset_staged("v1.0.0", "paws-x86_64-unknown-linux-musl.zip")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("[31, 32]"), "{error}");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn publish_patches_only_the_draft_flag() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([
                    {"id": 31, "tag_name": "v1.0.0-rc.1", "draft": true, "prerelease": true}
                ]),
                serde_json::json!({"id": 31, "draft": false, "prerelease": true}),
                // re-read after the PATCH
                serde_json::json!({"id": 31, "draft": false, "prerelease": true}),
            ],
        ));

        let outcome = client_for(addr)
            .publish_draft_release("v1.0.0-rc.1", None)
            .await
            .unwrap();
        assert_eq!(outcome, PublishOutcome::Published(31));

        let requests = server.await.unwrap();
        assert!(requests[1].starts_with("PATCH /repos/octo/repo/releases/31 "));
        assert!(requests[1].contains("{\"draft\":false}"), "{}", requests[1]);
        assert!(
            !requests[1].contains("prerelease"),
            "prerelease must be left as the draft had it: {}",
            requests[1]
        );
        assert!(requests[2].starts_with("GET /repos/octo/repo/releases/31 "));
    }

    #[tokio::test]
    async fn publish_of_an_already_published_release_sends_no_patch() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": false}])],
        ));

        let outcome = client_for(addr)
            .publish_draft_release("v1.0.0", None)
            .await
            .unwrap();
        assert_eq!(outcome, PublishOutcome::AlreadyPublished(31));
        assert_eq!(server.await.unwrap().len(), 1);
    }

    // --- publishing with assets -----------------------------------------------

    fn asset_dir(name: &str) -> PathBuf {
        paws_core::test_support::scratch_dir("release", name)
    }

    fn write_asset(dir: &Path, name: &str, content: &str) -> String {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn asset_checks_report_every_problem_at_once() {
        let dir = asset_dir("asset-problems");
        let paths = [
            write_asset(&dir, "a/updates.json", "{}"),
            write_asset(&dir, "b/updates.json", "{}"),
            write_asset(&dir, "empty.xpi", ""),
            write_asset(&dir, ".hidden", "x"),
            dir.join("typo.xpi").to_string_lossy().into_owned(),
            dir.to_string_lossy().into_owned(),
        ];
        let error = check_release_assets(&paths).unwrap_err().to_string();
        for expected in [
            "both be uploaded as updates.json",
            "empty.xpi is empty",
            ".hidden would start with a dot",
            "typo.xpi: ",
            "is not a file",
        ] {
            assert!(error.contains(expected), "missing {expected:?}: {error}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn asset_content_types_fall_back_to_octet_stream() {
        for (file, expected) in [
            ("updates.json", "application/json"),
            ("a.XPI", "application/x-xpinstall"),
            ("pkg-1.0.0.tgz", "application/gzip"),
            ("a.bin", "application/octet-stream"),
            ("LICENSE", "application/octet-stream"),
        ] {
            assert_eq!(asset_content_type(Path::new(file)), expected, "for {file}");
        }
    }

    /// `--draft`: the files are up and checked, and nothing publishes them.
    #[tokio::test]
    async fn staged_assets_stay_on_a_draft() {
        let dir = asset_dir("asset-stage");
        let assets = check_release_assets(&[write_asset(&dir, "app.zip", "zip")]).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ours = serde_json::json!([{"id": 40, "tag_name": "v1.0.0", "draft": true}]);
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([]),
                serde_json::json!({"id": 40}),
                ours.clone(),
                ours.clone(),
                ours,
                serde_json::json!([]),
                serde_json::json!({}),
                serde_json::json!([{"name": "app.zip", "digest": "sha256:aa"}]),
            ],
        ));

        let staged = client_for(addr)
            .stage_with_assets("v1.0.0", "Release v1.0.0", &assets)
            .await
            .unwrap();
        assert_eq!(staged.release_id, 40);
        let requests = server.await.unwrap();
        assert!(!requests.iter().any(|request| request.starts_with("PATCH")));
        std::fs::remove_dir_all(dir).ok();
    }

    /// The point of the feature: draft, upload, check, and only then publish.
    #[tokio::test]
    async fn assets_are_uploaded_to_a_draft_before_it_is_published() {
        let dir = asset_dir("asset-publish");
        let assets = check_release_assets(&[write_asset(&dir, "my&addon.xpi", "xpi")]).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ours = serde_json::json!([{"id": 40, "tag_name": "v1.0.0", "draft": true}]);
        let uploaded = serde_json::json!([{"name": "my.addon.xpi", "digest": "sha256:aa"}]);
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([]),
                serde_json::json!({"id": 40}),
                // converge: three listings
                ours.clone(),
                ours.clone(),
                ours,
                // existing assets, then the upload
                serde_json::json!([]),
                serde_json::json!({}),
                uploaded.clone(),
                // PATCH, re-read, re-list
                serde_json::json!({}),
                serde_json::json!({"id": 40, "draft": false}),
                uploaded,
            ],
        ));

        let id = client_for(addr)
            .publish_with_assets("v1.0.0", "Release v1.0.0", &assets)
            .await
            .unwrap();
        assert_eq!(id, 40);

        let requests = server.await.unwrap();
        assert!(requests[1].starts_with("POST /repos/octo/repo/releases "));
        assert!(requests[1].contains("\"draft\":true"), "{}", requests[1]);
        assert!(requests[1].contains("\"name\":\"Release v1.0.0\""));
        assert!(
            requests[6].starts_with("POST /repos/octo/repo/releases/40/assets?name=my.addon.xpi "),
            "{}",
            requests[6]
        );
        assert!(requests[6].contains("application/x-xpinstall"));
        assert!(requests[8].starts_with("PATCH /repos/octo/repo/releases/40 "));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A retry reuses the draft a failed run left, and an asset that did not
    /// arrive keeps the release unpublished: no PATCH is sent.
    #[tokio::test]
    async fn a_missing_asset_leaves_the_draft_unpublished() {
        let dir = asset_dir("asset-missing");
        let assets = check_release_assets(&[write_asset(&dir, "updates.json", "{}")]).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": true}]),
                serde_json::json!([]),
                serde_json::json!({}),
                serde_json::json!([]),
            ],
        ));

        let error = client_for(addr)
            .publish_with_assets("v1.0.0", "Release v1.0.0", &assets)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing updates.json"), "{error}");
        assert!(error.contains("not publishing"), "{error}");

        let requests = server.await.unwrap();
        assert!(requests.iter().all(|request| !request.starts_with("PATCH")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // --- pagination -----------------------------------------------------------

    #[test]
    fn page_urls_append_the_paging_query() {
        assert_eq!(page_url("x/releases", 1), "x/releases?per_page=100&page=1");
        assert_eq!(page_url("x/a?b=c", 3), "x/a?b=c&per_page=100&page=3");
    }

    #[test]
    fn only_a_short_page_ends_the_listing() {
        assert!(is_last_page(0));
        assert!(is_last_page(PER_PAGE - 1));
        assert!(!is_last_page(PER_PAGE));
    }

    /// The tag's release sits on page two: a full first page must not end
    /// the listing, or the draft lookup would miss it and create another.
    #[tokio::test]
    async fn the_release_listing_follows_full_pages() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let full_page: Vec<serde_json::Value> = (0..PER_PAGE)
            .map(|i| serde_json::json!({"id": 1000 + i, "tag_name": format!("v0.{i}.0")}))
            .collect();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::Value::Array(full_page),
                serde_json::json!([{"id": 7, "tag_name": "v1.0.0", "draft": true}]),
            ],
        ));

        let id = client_for(addr)
            .get_or_create_draft_release("v1.0.0", false)
            .await
            .unwrap();
        assert_eq!(id, 7);

        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("GET /repos/octo/repo/releases?per_page=100&page=1 "));
        assert!(requests[1].starts_with("GET /repos/octo/repo/releases?per_page=100&page=2 "));
    }

    // --- duplicate drafts -----------------------------------------------------

    fn release(id: u64, draft: bool, assets: usize) -> ReleaseRef {
        ReleaseRef { id, draft, assets }
    }

    #[test]
    fn no_release_needs_no_cleanup() {
        assert_eq!(plan_duplicate_cleanup(&[], "v1.0.0").unwrap(), None);
    }

    #[test]
    fn a_single_release_is_kept_without_deleting_anything() {
        assert_eq!(
            plan_duplicate_cleanup(&[release(5, true, 3)], "v1.0.0").unwrap(),
            Some(DuplicateCleanup {
                keep: 5,
                delete: vec![]
            })
        );
    }

    #[test]
    fn empty_duplicate_drafts_are_deleted_and_the_lowest_id_kept() {
        let releases = [
            release(9, true, 0),
            release(5, true, 4),
            release(7, true, 0),
        ];
        assert_eq!(
            plan_duplicate_cleanup(&releases, "v1.0.0").unwrap(),
            Some(DuplicateCleanup {
                keep: 5,
                delete: vec![9, 7]
            })
        );
    }

    #[test]
    fn a_duplicate_holding_assets_is_an_error_listing_it() {
        let releases = [
            release(5, true, 0),
            release(6, true, 2),
            release(7, true, 0),
        ];
        let error = plan_duplicate_cleanup(&releases, "v1.0.0")
            .unwrap_err()
            .to_string();
        assert!(error.contains("6 (draft, 2 asset(s))"), "{error}");
        assert!(
            !error.contains("7 ("),
            "an empty draft is not a blocker: {error}"
        );
        assert!(error.contains("keeping 5"), "{error}");
    }

    /// `--draft` must never reuse a published release: uploading clobbers
    /// its live assets before `verify` runs.
    #[test]
    fn draft_mode_refuses_a_published_release_for_the_tag() {
        for releases in [
            vec![release(5, false, 3)],
            vec![release(5, false, 3), release(6, true, 0)],
        ] {
            let error = plan_duplicate_cleanup(&releases, "v1.0.0")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("release 5 for tag v1.0.0 is already published"),
                "{error}"
            );
            assert!(error.contains("immutable once published"), "{error}");
            assert!(error.contains("new tag"), "{error}");
        }
    }

    /// Fixture: the listing shows the tag already published. The draft
    /// lookup errors after that one GET — no create, no delete, so nothing
    /// can be uploaded into the live release.
    #[tokio::test]
    async fn draft_create_stops_at_a_published_release() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![serde_json::json!([
                {"id": 31, "tag_name": "v1.0.0", "draft": false, "assets": [{"id": 1}]},
            ])],
        ));

        let error = client_for(addr)
            .get_or_create_draft_release("v1.0.0", false)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("release 31 for tag v1.0.0 is already published"),
            "{error}"
        );
        assert_eq!(server.await.unwrap().len(), 1, "nothing after the listing");
    }

    #[test]
    fn a_published_duplicate_is_never_deleted() {
        let releases = [release(5, true, 0), release(6, false, 0)];
        let error = plan_duplicate_cleanup(&releases, "v1.0.0")
            .unwrap_err()
            .to_string();
        assert!(error.contains("6 (published, 0 asset(s))"), "{error}");
    }

    /// A re-run after a create-race: the empty duplicate is deleted (after
    /// re-checking it is still empty) and the lowest id is used.
    #[tokio::test]
    async fn draft_lookup_deletes_an_empty_duplicate_draft() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([
                    {"id": 32, "tag_name": "v1.0.0", "draft": true, "assets": []},
                    {"id": 31, "tag_name": "v1.0.0", "draft": true, "assets": [{"id": 1}]},
                ]),
                // GET /releases/32/assets -> still empty
                serde_json::json!([]),
                // DELETE /releases/32
                serde_json::json!({}),
            ],
        ));

        let id = client_for(addr)
            .get_or_create_draft_release("v1.0.0", false)
            .await
            .unwrap();
        assert_eq!(id, 31);

        let requests = server.await.unwrap();
        assert!(requests[1].starts_with("GET /repos/octo/repo/releases/32/assets"));
        assert!(requests[2].starts_with("DELETE /repos/octo/repo/releases/32 "));
    }

    // --- verified-manifest check ----------------------------------------------

    fn manifest(release_id: u64, assets: &[(&str, &str)]) -> ReleaseManifest {
        ReleaseManifest {
            release_id,
            assets: assets
                .iter()
                .map(|(name, digest)| ((*name).to_string(), (*digest).to_string()))
                .collect(),
        }
    }

    #[test]
    fn manifest_is_built_from_asset_digests() {
        let assets = [
            serde_json::json!({"id": 1, "name": "b.zip", "digest": "sha256:bb"}),
            serde_json::json!({"id": 2, "name": "a.zip", "digest": "sha256:aa"}),
        ];
        assert_eq!(
            manifest_from_assets(4, &assets).unwrap(),
            manifest(4, &[("a.zip", "sha256:aa"), ("b.zip", "sha256:bb")])
        );
    }

    #[test]
    fn an_asset_without_a_digest_fails_the_manifest() {
        let assets = [serde_json::json!({"id": 1, "name": "a.zip", "digest": null})];
        let error = manifest_from_assets(4, &assets).unwrap_err().to_string();
        assert!(error.contains("a.zip"), "{error}");
    }

    #[test]
    fn an_unchanged_release_passes_the_check() {
        let verified = manifest(4, &[("a.zip", "sha256:aa")]);
        check_manifest(&verified, &verified.clone()).unwrap();
    }

    #[test]
    fn every_kind_of_change_fails_the_check_and_is_named() {
        let verified = manifest(4, &[("a.zip", "sha256:aa"), ("b.zip", "sha256:bb")]);
        let now = manifest(5, &[("a.zip", "sha256:a2"), ("c.zip", "sha256:cc")]);
        let error = check_manifest(&verified, &now).unwrap_err().to_string();
        assert!(error.contains("release id is 5, expected 4"), "{error}");
        assert!(
            error.contains("a.zip changed from sha256:aa to sha256:a2"),
            "{error}"
        );
        assert!(error.contains("b.zip is gone"), "{error}");
        assert!(error.contains("c.zip was added"), "{error}");
    }

    /// The asset was swapped after `verify`: publish must stop before the PATCH.
    #[tokio::test]
    async fn publish_refuses_a_release_that_changed_since_verify() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": true}]),
                serde_json::json!([{"id": 2, "name": "a.zip", "digest": "sha256:swapped"}]),
            ],
        ));

        let verified = manifest(31, &[("a.zip", "sha256:aa")]);
        let error = client_for(addr)
            .publish_draft_release("v1.0.0", Some(&verified))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("a.zip changed"), "{error}");
        assert_eq!(server.await.unwrap().len(), 2, "no PATCH was sent");
    }

    #[tokio::test]
    async fn publish_proceeds_when_the_release_matches_the_verified_manifest() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": true}]),
                serde_json::json!([{"id": 2, "name": "a.zip", "digest": "sha256:aa"}]),
                serde_json::json!({"id": 31, "draft": false}),
                // re-read after the PATCH: published, same digests
                serde_json::json!({"id": 31, "draft": false}),
                serde_json::json!([{"id": 2, "name": "a.zip", "digest": "sha256:aa"}]),
            ],
        ));

        let verified = manifest(31, &[("a.zip", "sha256:aa")]);
        let outcome = client_for(addr)
            .publish_draft_release("v1.0.0", Some(&verified))
            .await
            .unwrap();
        assert_eq!(outcome, PublishOutcome::Published(31));
        let requests = server.await.unwrap();
        assert!(requests[2].starts_with("PATCH /repos/octo/repo/releases/31 "));
        assert!(requests[3].starts_with("GET /repos/octo/repo/releases/31 "));
        assert!(requests[4].starts_with("GET /repos/octo/repo/releases/31/assets"));
    }

    // --- post-publish re-read -------------------------------------------------

    #[test]
    fn a_published_release_with_the_verified_digests_passes_the_re_read() {
        let verified = manifest(31, &[("a.zip", "sha256:aa")]);
        check_published_release(
            31,
            &serde_json::json!({"id": 31, "draft": false}),
            Some((&verified, &verified.clone())),
        )
        .unwrap();
        check_published_release(31, &serde_json::json!({"id": 31, "draft": false}), None).unwrap();
    }

    #[test]
    fn every_post_publish_mismatch_is_named() {
        let verified = manifest(31, &[("a.zip", "sha256:aa")]);
        let now = manifest(31, &[("a.zip", "sha256:a2")]);
        let error = check_published_release(
            31,
            &serde_json::json!({"id": 32, "draft": true}),
            Some((&verified, &now)),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("release id is Some(32), expected 31"),
            "{error}"
        );
        assert!(error.contains("still a draft"), "{error}");
        assert!(
            error.contains("a.zip changed from sha256:aa to sha256:a2"),
            "{error}"
        );
    }

    #[test]
    fn a_re_read_without_a_draft_flag_is_not_taken_as_published() {
        let error = check_published_release(31, &serde_json::json!({"id": 31}), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("still a draft"), "{error}");
    }

    /// The PATCH reported success, but the re-read shows a swapped asset:
    /// the publish step must fail loudly instead of reporting success.
    #[tokio::test]
    async fn publish_fails_when_the_re_read_release_differs() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 31, "tag_name": "v1.0.0", "draft": true}]),
                serde_json::json!([{"id": 2, "name": "a.zip", "digest": "sha256:aa"}]),
                serde_json::json!({"id": 31, "draft": false}),
                serde_json::json!({"id": 31, "draft": false}),
                serde_json::json!([{"id": 3, "name": "a.zip", "digest": "sha256:swapped"}]),
            ],
        ));

        let verified = manifest(31, &[("a.zip", "sha256:aa")]);
        let error = client_for(addr)
            .publish_draft_release("v1.0.0", Some(&verified))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("release 31 was published"), "{error}");
        assert!(error.contains("a.zip changed"), "{error}");
        assert_eq!(server.await.unwrap().len(), 5);
    }
}
