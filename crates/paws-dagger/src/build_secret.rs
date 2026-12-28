//! Dockerfile build secrets (`RUN --mount=type=secret,id=ID`) for a
//! `docker-build` chain, without the value ever reaching an argv.
//!
//! `dagger core` cannot express this. `docker-build --secrets` mounts each
//! secret at `/run/secrets/<secret name>`, and only `setSecret(name,
//! plaintext)` gives a secret a name: a `--secrets=env://NAME` reference
//! resolves to a nameless secret, which Dagger rejects ("secret has no name
//! and cannot be referenced from Dockerfile secret id"). Passing
//! `set-secret --plaintext=<value>` on the command line would put the value
//! in `/proc/<pid>/cmdline`, which is what this exists to avoid.
//!
//! So a chain with build secrets runs as a dagger shell script instead
//! (`dagger -c <script>`): the same chain, one `|` stage per function, with
//! `--secrets $(set-secret 'ID' "$NAME")` on the `docker-build` stage. The
//! script holds only the variable *reference*; dagger expands it from its
//! own environment, which it inherits from paws, and `setSecret`'s
//! `plaintext` argument is marked sensitive, so traces and progress output
//! show `***`.

use anyhow::{Result, bail};

/// One `--build-secret ID=env:NAME`: the host variable `NAME`, mounted for
/// `RUN --mount=type=secret,id=ID` at `/run/secrets/ID`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSecret {
    pub id: String,
    pub env_var: String,
}

impl BuildSecret {
    /// Parses `ID=env:NAME`.
    ///
    /// `ID` is what the Dockerfile's `--mount=type=secret,id=` names:
    /// letters, digits, `_`, `.` and `-`, starting with a letter or digit.
    /// `NAME` must be a plain environment variable name, since the script
    /// expands it as `"$NAME"`.
    ///
    /// # Errors
    /// When the entry is not of that shape. The message quotes only the
    /// entry itself, which holds a name, never a value.
    pub fn parse(entry: &str) -> Result<Self> {
        let Some((id, source)) = entry.split_once('=') else {
            bail!("--build-secret {entry:?}: expected ID=env:NAME");
        };
        let valid_id = id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if !valid_id {
            bail!(
                "--build-secret {entry:?}: the id {id:?} may only hold letters, digits, \
                 '_', '.' and '-', starting with a letter or digit"
            );
        }
        let Some(env_var) = source.strip_prefix("env:") else {
            bail!(
                "--build-secret {entry:?}: only env:NAME sources are supported \
                 (export the value into an environment variable first)"
            );
        };
        if !is_env_name(env_var) {
            bail!("--build-secret {entry:?}: {env_var:?} is not an environment variable name");
        }
        Ok(Self {
            id: id.to_string(),
            env_var: env_var.to_string(),
        })
    }
}

fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Fails, naming the variable but never its value, when any secret's
/// variable is unset or empty in `lookup`. Dagger would otherwise expand
/// it to an empty string and the build would see an empty secret file.
///
/// # Errors
/// On the first secret whose variable is missing or empty.
pub fn check_present(
    secrets: &[BuildSecret],
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    for secret in secrets {
        if lookup(&secret.env_var).is_none_or(|value| value.is_empty()) {
            bail!(
                "--build-secret {}=env:{}: ${} is not set (or is empty)",
                secret.id,
                secret.env_var,
                secret.env_var
            );
        }
    }
    Ok(())
}

/// Single-quotes `token` for the dagger shell unless it is a bare word.
fn quote(token: &str) -> String {
    if !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return token.to_string();
    }
    format!("'{}'", token.replace('\'', r"'\''"))
}

/// The only flags `paws_core::pipeline::Pipeline` emits without a value.
/// Every other flag in a paws chain is a single `--flag=value` token.
const VALUELESS_FLAGS: &[&str] = &["--gitignore", "--insecure-root-capabilities"];

/// A dagger function name as `dagger core` spells it: `docker-build`,
/// `with-exec`, `sync`.
fn is_function_name(token: &str) -> bool {
    token.starts_with(|c: char| c.is_ascii_lowercase())
        && token
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The `dagger core` chain `args` as a dagger shell script, with `secrets`
/// on its `docker-build` stage. Each function name opens a `|` stage and
/// every `--flag=value` is single-quoted, so nothing in a path, build arg
/// or label is interpreted by the shell.
///
/// Fails closed on anything else: a token that is neither a function name
/// (`[a-z][a-z0-9-]*`) nor a `--flag=value` (or one of `VALUELESS_FLAGS`)
/// is an error, so a flag's value passed as its own token can never become
/// a stage name. Errors give the token's position, never the token, since
/// it may hold a build arg's value.
///
/// # Errors
/// When `args` does not contain exactly one `docker-build`, or holds a
/// token of neither shape.
pub fn shell_script(args: &[String], secrets: &[BuildSecret]) -> Result<String> {
    let builds = args.iter().filter(|arg| *arg == "docker-build").count();
    if builds != 1 {
        bail!("build secrets need exactly one docker-build in the chain, found {builds}");
    }
    let mut script = String::new();
    for (index, arg) in args.iter().enumerate() {
        if arg.starts_with("--") {
            if !arg.contains('=') && !VALUELESS_FLAGS.contains(&arg.as_str()) {
                bail!(
                    "build secrets: chain argument {index} is a flag without a value; \
                     flags must be a single --flag=value token"
                );
            }
            script.push(' ');
            script.push_str(&quote(arg));
            continue;
        }
        if !is_function_name(arg) {
            bail!(
                "build secrets: chain argument {index} is neither a --flag=value nor a \
                 dagger function name ([a-z][a-z0-9-]*)"
            );
        }
        if !script.is_empty() {
            script.push_str(" | ");
        }
        script.push_str(&quote(arg));
        if arg == "docker-build" && !secrets.is_empty() {
            let refs = secrets
                .iter()
                .map(|secret| {
                    format!(
                        "$(set-secret {} \"${}\")",
                        quote(&secret.id),
                        secret.env_var
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            script.push_str(" --secrets ");
            script.push_str(&refs);
        }
    }
    Ok(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn parses_an_env_source() {
        assert_eq!(
            BuildSecret::parse("npm_token=env:NPM_TOKEN").unwrap(),
            BuildSecret {
                id: "npm_token".into(),
                env_var: "NPM_TOKEN".into()
            }
        );
        assert_eq!(BuildSecret::parse("a.b-c=env:_X1").unwrap().id, "a.b-c");
    }

    #[test]
    fn rejects_malformed_entries() {
        for entry in [
            "probe",
            "=env:X",
            "-x=env:X",
            "a/b=env:X",
            "a b=env:X",
            "a'b=env:X",
            "probe=X",
            "probe=file:/etc/passwd",
            "probe=env:",
            "probe=env:1X",
            "probe=env:X-Y",
            "probe=env:X\"$(id)",
        ] {
            assert!(BuildSecret::parse(entry).is_err(), "{entry:?} was accepted");
        }
    }

    #[test]
    fn a_missing_or_empty_variable_is_an_error_that_never_shows_a_value() {
        let secrets = [
            BuildSecret::parse("one=env:ONE").unwrap(),
            BuildSecret::parse("two=env:TWO").unwrap(),
        ];
        let lookup = |name: &str| (name == "ONE").then(|| "hunter2".to_string());
        let err = check_present(&secrets, lookup).unwrap_err().to_string();
        assert!(err.contains("$TWO is not set"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");

        let empty = |_: &str| Some(String::new());
        assert!(check_present(&secrets[..1], empty).is_err());
        assert!(check_present(&secrets, |_: &str| Some("v".into())).is_ok());
    }

    #[test]
    fn the_script_carries_references_and_never_values() {
        let chain = args(&[
            "host",
            "directory",
            "--path=./app dir",
            "docker-build",
            "--dockerfile=./Dockerfile",
            "--build-args=A=it's",
            "with-label",
            "--name=n",
            "--value=v",
            "sync",
        ]);
        let secrets = [
            BuildSecret::parse("probe=env:PROBE").unwrap(),
            BuildSecret::parse("npm.rc=env:NPM_TOKEN").unwrap(),
        ];
        let script = shell_script(&chain, &secrets).unwrap();
        assert_eq!(
            script,
            "host | directory '--path=./app dir' | docker-build \
             --secrets $(set-secret probe \"$PROBE\"),$(set-secret 'npm.rc' \"$NPM_TOKEN\") \
             '--dockerfile=./Dockerfile' '--build-args=A=it'\\''s' \
             | with-label '--name=n' '--value=v' | sync"
        );
    }

    #[test]
    fn the_script_keeps_valueless_pipeline_flags() {
        let chain = args(&[
            "host",
            "directory",
            "--path=.",
            "--gitignore",
            "docker-build",
            "sync",
        ]);
        let secrets = [BuildSecret::parse("p=env:P").unwrap()];
        assert_eq!(
            shell_script(&chain, &secrets).unwrap(),
            "host | directory '--path=.' --gitignore | docker-build \
             --secrets $(set-secret p \"$P\") | sync"
        );
    }

    #[test]
    fn a_flag_value_passed_as_its_own_token_is_rejected() {
        let secrets = [BuildSecret::parse("p=env:P").unwrap()];
        let chain = args(&[
            "host",
            "directory",
            "docker-build",
            "--build-arg",
            "X=Y",
            "sync",
        ]);
        let err = shell_script(&chain, &secrets).unwrap_err().to_string();
        assert!(
            !err.contains("X=Y"),
            "the token itself is never echoed: {err}"
        );
        // The bare flag alone is refused too, whatever follows it.
        let chain = args(&["host", "directory", "docker-build", "--build-arg", "sync"]);
        assert!(shell_script(&chain, &secrets).is_err());
    }

    #[test]
    fn a_stage_that_is_not_a_function_name_is_rejected() {
        let secrets = [BuildSecret::parse("p=env:P").unwrap()];
        for stage in [
            "Sync",
            "with exec",
            "$(id)",
            "a$b",
            "'sync'",
            "\"sync\"",
            "-x",
            "1st",
            "",
            "sync;id",
        ] {
            let chain = args(&["host", "directory", "docker-build", stage]);
            assert!(
                shell_script(&chain, &secrets).is_err(),
                "{stage:?} was accepted"
            );
        }
    }

    #[test]
    fn a_chain_without_exactly_one_docker_build_is_rejected() {
        let secrets = [BuildSecret::parse("p=env:P").unwrap()];
        assert!(shell_script(&args(&["container", "sync"]), &secrets).is_err());
    }
}
