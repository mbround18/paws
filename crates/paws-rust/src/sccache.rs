//! Optional sccache for `paws ci --toolchain rust`, backed by S3-compatible
//! storage.
//!
//! Runtime-driven and off by default: it turns on only when the host has
//! `SCCACHE_BUCKET` set *and* an `AWS_ACCESS_KEY_ID` to reach it with, and
//! `--no-sccache` turns it off again. A fork's pull request sees repository
//! variables but no secrets, so requiring the key too is what keeps such a
//! build an ordinary uncached one instead of a failed one.
//!
//! Inside the container, `sccache` is installed from the official
//! `mozilla/sccache` release at [`SCCACHE_VERSION`], checked against the
//! SHA-256 that release publishes (pinned here, so a replaced asset fails
//! the build rather than being run). The bucket settings travel as plain
//! environment variables; the AWS credentials only ever as Dagger secrets
//! (`with-secret-variable --secret=env:NAME`), so they reach neither the
//! build log nor an image layer.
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
//! - it refuses `CARGO_INCREMENTAL=1` outright, hence `CARGO_INCREMENTAL=0`.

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

/// Credentials, passed only as Dagger secrets.
const REQUIRED_SECRETS: &[&str] = &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"];
const OPTIONAL_SECRETS: &[&str] = &["AWS_SESSION_TOKEN"];

/// What the container needs for sccache: plain variables and the names of
/// host variables to pass as secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sccache {
    pub env: Vec<(String, String)>,
    pub secrets: Vec<String>,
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
        if REQUIRED_SECRETS.iter().any(|name| get(name).is_none()) {
            return Err(Disabled::NoCredentials);
        }

        let mut env = vec![
            ("RUSTC_WRAPPER".to_string(), "sccache".to_string()),
            ("CARGO_INCREMENTAL".to_string(), "0".to_string()),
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
            .chain(OPTIONAL_SECRETS.iter().filter(|name| get(name).is_some()))
            .map(ToString::to_string)
            .collect();
        Ok(Self { env, secrets })
    }

    /// One `RUN` line that installs the pinned sccache into
    /// `/usr/local/bin`, picking the asset by `uname -m` and refusing it
    /// unless its SHA-256 matches. Baked into the image before the source is
    /// copied, so a source change doesn't download it again.
    pub fn install_script() -> String {
        let cases = SCCACHE_ASSETS
            .iter()
            .fold(String::new(), |mut cases, (arch, target, sha)| {
                let _ = write!(cases, "{arch}) t={target}; s={sha};; ");
                cases
            });
        format!(
            "set -eu; case \"$(uname -m)\" in {cases}*) echo \"sccache: no {SCCACHE_VERSION} build for $(uname -m)\" >&2; exit 1;; esac; \
             f=sccache-{SCCACHE_VERSION}-$t; \
             curl -fsSL --retry 3 -o /tmp/$f.tar.gz https://github.com/mozilla/sccache/releases/download/{SCCACHE_VERSION}/$f.tar.gz; \
             echo \"$s  /tmp/$f.tar.gz\" | sha256sum -c -; \
             tar -xzf /tmp/$f.tar.gz -C /tmp; \
             install -m 0755 /tmp/$f/sccache /usr/local/bin/sccache; \
             rm -rf /tmp/$f /tmp/$f.tar.gz"
        )
    }
}

impl std::fmt::Display for Disabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OptedOut => "off (--no-sccache)",
            Self::NoBucket => "off (SCCACHE_BUCKET not set)",
            Self::NoCredentials => {
                "off (SCCACHE_BUCKET set but no AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY)"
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
        ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
        ("AWS_SECRET_ACCESS_KEY", "s3cr3t-value"),
    ];

    #[test]
    fn off_without_a_bucket() {
        assert_eq!(
            Sccache::resolve(false, lookup(&[("AWS_ACCESS_KEY_ID", "x")])),
            Err(Disabled::NoBucket)
        );
    }

    #[test]
    fn off_with_a_bucket_but_no_credentials_like_a_fork_pr() {
        assert_eq!(
            Sccache::resolve(
                false,
                lookup(&[
                    ("SCCACHE_BUCKET", "sccache"),
                    ("AWS_ACCESS_KEY_ID", ""),
                    ("AWS_SECRET_ACCESS_KEY", "")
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
    fn on_sets_the_wrapper_and_passes_settings_but_never_credential_values() {
        let sccache = Sccache::resolve(false, lookup(FULL)).unwrap();
        let env: HashMap<_, _> = sccache.env.iter().cloned().collect();
        assert_eq!(env["RUSTC_WRAPPER"], "sccache");
        assert_eq!(env["CARGO_INCREMENTAL"], "0");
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
            ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]
        );
    }

    #[test]
    fn a_session_token_and_explicit_region_and_rw_mode_pass_through() {
        let mut vars = FULL.to_vec();
        vars.extend([
            ("AWS_SESSION_TOKEN", "tok"),
            ("SCCACHE_REGION", "auto"),
            ("SCCACHE_S3_RW_MODE", "READ_ONLY"),
        ]);
        let sccache = Sccache::resolve(false, lookup(&vars)).unwrap();
        let env: HashMap<_, _> = sccache.env.iter().cloned().collect();
        assert_eq!(env["SCCACHE_REGION"], "auto");
        assert_eq!(env["SCCACHE_S3_RW_MODE"], "READ_ONLY");
        assert!(sccache.secrets.contains(&"AWS_SESSION_TOKEN".to_string()));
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
