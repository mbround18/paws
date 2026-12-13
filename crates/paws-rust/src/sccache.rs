//! Optional sccache for `paws ci --toolchain rust`, backed by S3-compatible
//! storage.
//!
//! Runtime-driven and off by default: it turns on only when the host has
//! `SCCACHE_BUCKET` set *and* both `SCCACHE_AWS_ACCESS_KEY_ID` and
//! `SCCACHE_AWS_SECRET_ACCESS_KEY`, and `--no-sccache` turns it off again. A
//! fork's pull request sees repository variables but no secrets, so
//! requiring the keys too is what keeps such a build an ordinary uncached
//! one instead of a failed one.
//!
//! The keys are read from sccache-specific host variables on purpose: the
//! container runs the project's `build.rs` scripts and tests, so a
//! deployment credential that happens to sit in the host's generic
//! `AWS_ACCESS_KEY_ID` must never be what lights this up or what gets
//! forwarded. The generic `AWS_*` host variables are never read here. Inside
//! the container the keys appear as `AWS_ACCESS_KEY_ID`/... because that is
//! what sccache reads, and only ever as Dagger secrets
//! (`with-secret-variable --name=AWS_... --secret=env:SCCACHE_AWS_...`), so
//! they reach neither the build log nor an image layer. The bucket settings
//! travel as plain environment variables.
//!
//! Inside the container, `sccache` is installed from the official
//! `mozilla/sccache` release at [`SCCACHE_VERSION`], checked against the
//! SHA-256 that release publishes (pinned here). The install never fails the
//! build: an unknown architecture, a failed download or a checksum mismatch
//! prints one note and leaves no `sccache` binary behind, so a replaced
//! asset is never run. Each compiling step then sets `RUSTC_WRAPPER` only if
//! the binary is there (see [`Sccache::wrap_step`]), which makes a failed
//! install an ordinary uncached build.
//!
//! sccache's own behavior this relies on (docs/S3.md, docs/Configuration.md
//! and `src/server.rs`/`src/commands.rs` in `mozilla/sccache`):
//! - path-style addressing is the default for a custom endpoint
//!   (`SCCACHE_S3_ENABLE_VIRTUAL_HOST_STYLE` is opt-in), which suits a
//!   self-hosted S3 such as `MinIO`;
//! - `SCCACHE_S3_RW_MODE=READ_ONLY` skips writes altogether, and a key
//!   without `s3:PutObject` makes it fall back to read-only on its own
//!   (`storage write check failed`); a failed write during a build is only
//!   counted (`Cache write errors`), never a failed compile;
//! - `SCCACHE_IGNORE_SERVER_IO_ERROR=1` compiles locally when the server
//!   can't be started or reached, so a misconfigured bucket costs the cache,
//!   not the build;
//! - it refuses `CARGO_INCREMENTAL=1` outright, hence `CARGO_INCREMENTAL=0`
//!   alongside the wrapper. Both are set together and only when sccache is
//!   actually there, so a build whose install failed keeps cargo's own
//!   incremental defaults, exactly as with sccache off (and as
//!   `scripts/sccache-env.sh` does on the runner).

use std::fmt::Write as _;

/// The `mozilla/sccache` release installed in the container. The CI script
/// (`scripts/sccache-env.sh`) pins the same one; a test keeps them in step.
pub const SCCACHE_VERSION: &str = "v0.21.0";

/// `(uname -m, release target, SHA-256)` for each architecture a Dagger
/// engine runs on, copied from the release's published `.sha256` files.
/// The static musl build runs on glibc images too.
pub const SCCACHE_ASSETS: &[(&str, &str, &str)] = &[
    (
        "x86_64",
        "x86_64-unknown-linux-musl",
        "178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80",
    ),
    (
        "aarch64",
        "aarch64-unknown-linux-musl",
        "3665b29aa28a6bf40eb13cbc559a0597822d3cf6c868015de1dacd8372266918",
    ),
];

/// Used when `SCCACHE_REGION` is unset; S3-compatible servers that have no
/// regions accept any value, and sccache needs one for a custom endpoint.
pub const DEFAULT_REGION: &str = "us-east-1";

/// S3 settings passed through from the host as plain environment variables
/// when they are set. None of them is a credential.
const PASSTHROUGH: &[&str] = &[
    "SCCACHE_ENDPOINT",
    "SCCACHE_S3_KEY_PREFIX",
    "SCCACHE_S3_USE_SSL",
    "SCCACHE_S3_RW_MODE",
    "SCCACHE_S3_ENABLE_VIRTUAL_HOST_STYLE",
];

/// Credentials as `(container name, host name)`, passed only as Dagger
/// secrets. The host names are sccache-specific so that generic `AWS_*`
/// credentials on the host are never read or forwarded by this feature.
const REQUIRED_SECRETS: &[(&str, &str)] = &[
    ("AWS_ACCESS_KEY_ID", "SCCACHE_AWS_ACCESS_KEY_ID"),
    ("AWS_SECRET_ACCESS_KEY", "SCCACHE_AWS_SECRET_ACCESS_KEY"),
];
const OPTIONAL_SECRETS: &[(&str, &str)] = &[("AWS_SESSION_TOKEN", "SCCACHE_AWS_SESSION_TOKEN")];

/// Turns the wrapper on for one step, only if the install left a binary.
const ENABLE_IF_INSTALLED: &str = "if command -v sccache >/dev/null 2>&1; then export RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0; fi";

/// What the container needs for sccache: plain variables, and secrets as
/// `(container variable, host variable)` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sccache {
    pub env: Vec<(String, String)>,
    pub secrets: Vec<(String, String)>,
}

/// Why sccache is off, for the one line `paws ci` prints about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disabled {
    /// `--no-sccache`.
    OptedOut,
    /// No `SCCACHE_BUCKET`: nobody asked for it.
    NoBucket,
    /// A bucket but no credentials, as in a fork's pull request.
    NoCredentials,
}

impl Sccache {
    /// Reads the host environment. See [`Sccache::resolve`].
    pub fn from_env(opted_out: bool) -> Result<Self, Disabled> {
        Self::resolve(opted_out, |name| std::env::var(name).ok())
    }

    /// Decides from `lookup` (a host environment) whether sccache is on and,
    /// if so, what to pass. An empty variable counts as unset, which is how
    /// GitHub Actions renders a secret the run has no access to.
    pub fn resolve(
        opted_out: bool,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, Disabled> {
        let get = |name: &str| lookup(name).filter(|value| !value.is_empty());
        if opted_out {
            return Err(Disabled::OptedOut);
        }
        let bucket = get("SCCACHE_BUCKET").ok_or(Disabled::NoBucket)?;
        if REQUIRED_SECRETS.iter().any(|(_, host)| get(host).is_none()) {
            return Err(Disabled::NoCredentials);
        }

        let mut env = vec![
            (
                "SCCACHE_IGNORE_SERVER_IO_ERROR".to_string(),
                "1".to_string(),
            ),
            ("SCCACHE_BUCKET".to_string(), bucket),
            (
                "SCCACHE_REGION".to_string(),
                get("SCCACHE_REGION").unwrap_or_else(|| DEFAULT_REGION.to_string()),
            ),
        ];
        env.extend(
            PASSTHROUGH
                .iter()
                .filter_map(|name| get(name).map(|value| ((*name).to_string(), value))),
        );
        let secrets = REQUIRED_SECRETS
            .iter()
            .chain(
                OPTIONAL_SECRETS
                    .iter()
                    .filter(|(_, host)| get(host).is_some()),
            )
            .map(|(name, host)| ((*name).to_string(), (*host).to_string()))
            .collect();
        Ok(Self { env, secrets })
    }

    /// `command` run through `sh` so that `RUSTC_WRAPPER=sccache` and
    /// `CARGO_INCREMENTAL=0` are set only when the install left a `sccache`
    /// binary, keeping cargo's exit status. With `stats`, `sccache
    /// --show-stats` follows cargo in the same step (each step is its own
    /// process tree, so the server and its counters end with it); the stats
    /// never fail the step.
    pub fn wrap_step(command: Vec<String>, stats: bool) -> Vec<String> {
        let script = if stats {
            format!(
                r#"{ENABLE_IF_INSTALLED}; "$@"; status=$?; if [ -n "${{RUSTC_WRAPPER:-}}" ]; then sccache --show-stats || true; fi; exit $status"#
            )
        } else {
            format!(r#"{ENABLE_IF_INSTALLED}; exec "$@""#)
        };
        let mut wrapped = vec!["sh".to_string(), "-c".to_string(), script, "sh".to_string()];
        wrapped.extend(command);
        wrapped
    }

    /// One `RUN` line that installs the pinned sccache into
    /// `/usr/local/bin`, picking the asset by `uname -m` and refusing it
    /// unless its SHA-256 matches. Baked into the image before the source is
    /// copied, so a source change doesn't download it again.
    ///
    /// Never fails the image build: any failure (no asset for the
    /// architecture, no `curl`, a failed download, a checksum mismatch)
    /// prints one note and leaves no `sccache` binary, and the build runs
    /// uncached. The steps are chained with `&&` rather than relying on
    /// `set -e`, which a subshell ignores when its status is tested by `||`.
    pub fn install_script() -> String {
        let cases = SCCACHE_ASSETS
            .iter()
            .fold(String::new(), |mut cases, (arch, target, sha)| {
                let _ = write!(cases, "{arch}) t={target}; s={sha};; ");
                cases
            });
        format!(
            "(case \"$(uname -m)\" in {cases}*) exit 1;; esac \
             && f=sccache-{SCCACHE_VERSION}-$t \
             && curl -fsSL --retry 3 -o /tmp/$f.tar.gz https://github.com/mozilla/sccache/releases/download/{SCCACHE_VERSION}/$f.tar.gz \
             && echo \"$s  /tmp/$f.tar.gz\" | sha256sum -c - >/dev/null \
             && tar -xzf /tmp/$f.tar.gz -C /tmp \
             && install -m 0755 /tmp/$f/sccache /usr/local/bin/sccache) \
             || {{ rm -f /usr/local/bin/sccache; echo \"sccache: {SCCACHE_VERSION} install failed on $(uname -m); building without it\" >&2; }}; \
             rm -rf /tmp/sccache-{SCCACHE_VERSION}-*"
        )
    }
}

impl std::fmt::Display for Disabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OptedOut => "off (--no-sccache)",
            Self::NoBucket => "off (SCCACHE_BUCKET not set)",
            Self::NoCredentials => {
"off (SCCACHE_BUCKET set but no SCCACHE_AWS_ACCESS_KEY_ID/SCCACHE_AWS_SECRET_ACCESS_KEY)"
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    const FULL: &[(&str, &str)] = &[
        ("SCCACHE_BUCKET", "sccache"),
        ("SCCACHE_ENDPOINT", "https://s3.example.test"),
        ("SCCACHE_S3_KEY_PREFIX", "github/paws/"),
        ("SCCACHE_AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        ("SCCACHE_AWS_SECRET_ACCESS_KEY", "s3cr3t-value"),
    ];

    fn secrets(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }

    #[test]
    fn off_without_a_bucket() {
        assert_eq!(
            Sccache::resolve(false, lookup(&[("SCCACHE_AWS_ACCESS_KEY_ID", "x")])),
            Err(Disabled::NoBucket)
        );
    }

    /// A host's generic AWS credentials (deploy keys, say) never enable
    /// sccache, so they never reach a container that runs `build.rs`.
    #[test]
    fn generic_aws_credentials_alone_do_not_enable_it() {
        assert_eq!(
            Sccache::resolve(
                false,
                lookup(&[
                    ("SCCACHE_BUCKET", "sccache"),
                    ("AWS_ACCESS_KEY_ID", "AKIDDEPLOY"),
                    ("AWS_SECRET_ACCESS_KEY", "deploy-secret"),
                    ("AWS_SESSION_TOKEN", "deploy-token"),
                ])
            ),
            Err(Disabled::NoCredentials)
        );
    }

    #[test]
    fn generic_aws_credentials_next_to_sccache_ones_are_not_forwarded() {
        let mut vars = FULL.to_vec();
        vars.extend([
            ("AWS_ACCESS_KEY_ID", "AKIDDEPLOY"),
            ("AWS_SECRET_ACCESS_KEY", "deploy-secret"),
            ("AWS_SESSION_TOKEN", "deploy-token"),
        ]);
        let sccache = Sccache::resolve(false, lookup(&vars)).unwrap();
        assert_eq!(
            sccache.secrets,
            secrets(&[
                ("AWS_ACCESS_KEY_ID", "SCCACHE_AWS_ACCESS_KEY_ID"),
                ("AWS_SECRET_ACCESS_KEY", "SCCACHE_AWS_SECRET_ACCESS_KEY"),
            ]),
            "only SCCACHE_AWS_* host variables are sources"
        );
        assert!(!sccache.env.iter().any(|(_, v)| v.contains("deploy")));
    }

    #[test]
    fn one_sccache_key_without_the_other_is_off() {
        assert_eq!(
            Sccache::resolve(
                false,
                lookup(&[
                    ("SCCACHE_BUCKET", "sccache"),
                    ("SCCACHE_AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
                ])
            ),
            Err(Disabled::NoCredentials)
        );
    }

    #[test]
    fn off_with_a_bucket_but_no_credentials_like_a_fork_pr() {
        assert_eq!(
            Sccache::resolve(
                false,
                lookup(&[
                    ("SCCACHE_BUCKET", "sccache"),
                    ("SCCACHE_AWS_ACCESS_KEY_ID", ""),
                    ("SCCACHE_AWS_SECRET_ACCESS_KEY", "")
                ])
            ),
            Err(Disabled::NoCredentials)
        );
    }

    #[test]
    fn opting_out_wins_over_a_full_configuration() {
        assert_eq!(
            Sccache::resolve(true, lookup(FULL)),
            Err(Disabled::OptedOut)
        );
    }

    #[test]
    fn on_passes_settings_but_never_credential_values() {
        let sccache = Sccache::resolve(false, lookup(FULL)).unwrap();
        let env: HashMap<_, _> = sccache.env.iter().cloned().collect();
        // Set per step, only once the binary is known to be there.
        assert!(!env.contains_key("RUSTC_WRAPPER"));
        assert!(!env.contains_key("CARGO_INCREMENTAL"));
        assert_eq!(env["SCCACHE_IGNORE_SERVER_IO_ERROR"], "1");
        assert_eq!(env["SCCACHE_BUCKET"], "sccache");
        assert_eq!(env["SCCACHE_REGION"], DEFAULT_REGION);
        assert_eq!(env["SCCACHE_ENDPOINT"], "https://s3.example.test");
        assert_eq!(env["SCCACHE_S3_KEY_PREFIX"], "github/paws/");
        assert!(!env.contains_key("SCCACHE_S3_USE_SSL"), "unset stays unset");
        assert!(
            !sccache
                .env
                .iter()
                .any(|(k, v)| k.starts_with("AWS_") || v.contains("s3cr3t") || v == "AKIDEXAMPLE")
        );
        assert_eq!(
            sccache.secrets,
            secrets(&[
                ("AWS_ACCESS_KEY_ID", "SCCACHE_AWS_ACCESS_KEY_ID"),
                ("AWS_SECRET_ACCESS_KEY", "SCCACHE_AWS_SECRET_ACCESS_KEY"),
            ])
        );
    }

    #[test]
    fn a_session_token_and_explicit_region_and_rw_mode_pass_through() {
        let mut vars = FULL.to_vec();
        vars.extend([
            ("SCCACHE_AWS_SESSION_TOKEN", "tok"),
            ("SCCACHE_REGION", "auto"),
            ("SCCACHE_S3_RW_MODE", "READ_ONLY"),
        ]);
        let sccache = Sccache::resolve(false, lookup(&vars)).unwrap();
        let env: HashMap<_, _> = sccache.env.iter().cloned().collect();
        assert_eq!(env["SCCACHE_REGION"], "auto");
        assert_eq!(env["SCCACHE_S3_RW_MODE"], "READ_ONLY");
        assert!(sccache.secrets.contains(&(
            "AWS_SESSION_TOKEN".to_string(),
            "SCCACHE_AWS_SESSION_TOKEN".to_string()
        )));
    }

    #[test]
    fn install_script_is_one_line_pinned_and_checksummed() {
        let script = Sccache::install_script();
        paws_core::container::validate_setup(&script).unwrap();
        assert!(script.contains(&format!("releases/download/{SCCACHE_VERSION}/")));
        assert!(script.contains("sha256sum -c -"));
        for (arch, target, sha) in SCCACHE_ASSETS {
            assert!(script.contains(&format!("{arch}) t={target}; s={sha};;")));
        }
    }

    /// Runs the install line with a stub `curl` that fails, and one whose
    /// download doesn't match the checksum: neither fails the `RUN`, and
    /// neither leaves a binary behind.
    #[test]
    #[cfg(unix)]
    fn install_failures_degrade_instead_of_failing_the_image_build() {
        for (case, curl) in [
            ("download fails", "exit 22"),
            (
                "checksum mismatch",
                r#"while [ "$1" != -o ]; do shift; done; echo tampered > "$2""#,
            ),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "paws-sccache-install-{}-{}",
                std::process::id(),
                case.replace(' ', "-")
            ));
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let stub = bin.join("curl");
            std::fs::write(&stub, format!("#!/bin/sh\n{curl}\n")).unwrap();
            std::process::Command::new("chmod")
                .arg("+x")
                .arg(&stub)
                .status()
                .unwrap();
            // Point the install at the temp dir instead of /usr/local/bin.
            let target = dir.join("sccache");
            let script = Sccache::install_script()
                .replace("/usr/local/bin/sccache", &target.to_string_lossy());
            let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
            let out = std::process::Command::new("sh")
                .args(["-c", &script])
                .env("PATH", path)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{case}: {stderr}");
            assert!(stderr.contains("building without it"), "{case}: {stderr}");
            assert!(!target.exists(), "{case}: a binary was left behind");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn steps_turn_the_wrapper_on_only_when_the_binary_exists() {
        let cmd = || vec!["cargo".to_string(), "test".to_string()];
        let plain = Sccache::wrap_step(cmd(), false);
        assert_eq!(&plain[..2], ["sh", "-c"]);
        assert!(plain[2].starts_with(
            "if command -v sccache >/dev/null 2>&1; then export RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0; fi;"
        ));
        assert!(plain[2].ends_with(r#"exec "$@""#));
        assert_eq!(&plain[3..], ["sh", "cargo", "test"]);

        let with_stats = Sccache::wrap_step(cmd(), true);
        assert!(with_stats[2].contains("sccache --show-stats || true; fi; exit $status"));
    }

    /// The wrapped step, run for real: without a `sccache` on `PATH` the
    /// command runs unwrapped and its exit status comes through.
    #[test]
    #[cfg(unix)]
    fn a_wrapped_step_without_sccache_runs_the_command_unwrapped() {
        for stats in [false, true] {
            let probe = vec![
                "sh".to_string(),
                "-c".to_string(),
                r#"echo "wrapper=$RUSTC_WRAPPER incr=$CARGO_INCREMENTAL"; exit 3"#.to_string(),
            ];
            let out = std::process::Command::new(&Sccache::wrap_step(probe.clone(), stats)[0])
                .args(&Sccache::wrap_step(probe, stats)[1..])
                .env("PATH", "/usr/bin:/bin")
                .env_remove("RUSTC_WRAPPER")
                .env_remove("CARGO_INCREMENTAL")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(3));
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                "wrapper= incr="
            );
        }
    }

    /// paws's own CI installs sccache through `scripts/sccache-env.sh`; it
    /// must pin the same release and checksums as the container does.
    #[test]
    fn the_ci_script_pins_the_same_release() {
        let script = include_str!("../../../scripts/sccache-env.sh");
        assert!(script.contains(&format!("SCCACHE_VERSION={SCCACHE_VERSION}")));
        for (_, target, sha) in SCCACHE_ASSETS {
            assert!(script.contains(target) && script.contains(sha), "{target}");
        }
    }
}
