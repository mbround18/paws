//! Whether the MCP server may publish: `paws mcp serve --allow-publish`,
//! `--no-publish`, or neither (today's behaviour, with a warning).
//!
//! A model driving the server can be steered by prompt injection, and the
//! publishing tools act with whatever credentials the server inherited. This
//! module holds the one classification of every tool the server exposes
//! ([`TOOL_CLASSES`]) and the repository pin `--allow-publish` enforces.

use std::path::Path;

/// The environment variable that sets the mode when neither flag is given.
pub const ENV_VAR: &str = "PAWS_MCP_PUBLISH";

/// The note added to every publishing tool's response when no mode was
/// chosen, and printed on stderr when the server starts.
pub const DEFAULT_MODE_NOTE: &str = "note: this paws MCP server publishes with the credentials \
     it inherited; a future major release will default to `paws mcp serve --no-publish` (pass \
     --allow-publish or --no-publish, or set PAWS_MCP_PUBLISH, to choose now)";

/// How the server treats tools that publish, push or mutate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishMode {
    /// Neither flag: publishes as before, with [`DEFAULT_MODE_NOTE`].
    Unset,
    /// `--allow-publish`: publishes, only to the pinned repository.
    Allow,
    /// `--no-publish`: nothing is published, pushed or mutated.
    Deny,
}

impl PublishMode {
    /// The flags win over `PAWS_MCP_PUBLISH`; clap already refuses both
    /// flags at once. An unrecognised env value is an error rather than a
    /// silent fallback to publishing.
    pub fn resolve(allow: bool, deny: bool, env: Option<&str>) -> Result<Self, String> {
        match (allow, deny) {
            (true, true) => Err("--allow-publish and --no-publish can't be combined".to_string()),
            (true, false) => Ok(Self::Allow),
            (false, true) => Ok(Self::Deny),
            (false, false) => match env.map(str::trim) {
                None | Some("") => Ok(Self::Unset),
                Some(v) if v.eq_ignore_ascii_case("allow") => Ok(Self::Allow),
                Some(v) if v.eq_ignore_ascii_case("deny") => Ok(Self::Deny),
                Some(other) => Err(format!(
                    "{ENV_VAR}={other:?} is not recognised; expected \"allow\" or \"deny\""
                )),
            },
        }
    }
}

/// What a tool can do outside the server's own directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolClass {
    /// Reads, builds, or writes only inside the server's directory.
    Local,
    /// Can publish, push, or mutate a remote (a release, a registry, a tag,
    /// GitHub assignees, a Pages branch).
    Publishes,
}

/// Every tool the server exposes, classified. A tool missing from here fails
/// the `every_tool_is_classified` test, so a new tool has to be placed
/// before it ships.
///
/// `changelog --commit`, `llms generate --publish` and `publish` (crates.io)
/// are CLI-only; the server exposes no tool for them.
pub const TOOL_CLASSES: &[(&str, ToolClass)] = &[
    // --publish-artifacts uploads esp32 assets to a GitHub Release.
    ("ci", ToolClass::Publishes),
    // Pushes on the default branch, tags, canary-labelled PRs, or --push.
    ("docker", ToolClass::Publishes),
    // --push creates a tag and a GitHub Release.
    ("semver", ToolClass::Publishes),
    // Adds assignees unless --dry-run.
    ("assign", ToolClass::Publishes),
    // --provider github-pages commits to a branch.
    ("docs", ToolClass::Publishes),
    // --publish creates releases and pushes index.yaml.
    ("helm", ToolClass::Publishes),
    // Uploads unless --no-upload. The draft/publish subcommands are CLI-only.
    ("release", ToolClass::Publishes),
    ("init", ToolClass::Local),
    ("audit", ToolClass::Local),
    ("cache", ToolClass::Local),
    // Host env passthrough is refused, so a step has no inherited credentials.
    ("run", ToolClass::Local),
    ("provision", ToolClass::Local),
    // Writes a workflow file inside the server's directory.
    ("workflow", ToolClass::Local),
    ("actions", ToolClass::Local),
    // Mints a token to prove it can, and drops it; nothing is returned or used.
    ("auth_github_app", ToolClass::Local),
];

/// The class of `tool`, or `None` if it isn't in [`TOOL_CLASSES`].
pub fn class_of(tool: &str) -> Option<ToolClass> {
    TOOL_CLASSES
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, class)| *class)
}

/// The mode plus, for [`PublishMode::Allow`], the repository publishing is
/// pinned to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishPolicy {
    pub mode: PublishMode,
    /// `owner/repo`. `None` when it couldn't be determined, in which case
    /// `--allow-publish` refuses every caller-supplied `repository`.
    pub pinned_repository: Option<String>,
}

impl PublishPolicy {
    /// Today's behaviour: publishes, unpinned, with a warning.
    pub const fn unset() -> Self {
        Self {
            mode: PublishMode::Unset,
            pinned_repository: None,
        }
    }

    /// Builds the policy for `mode`, resolving the pin only for
    /// [`PublishMode::Allow`]: $`GITHUB_REPOSITORY`, else `root`'s `origin`
    /// remote.
    pub fn for_mode(mode: PublishMode, root: Option<&Path>) -> Self {
        let pinned_repository = (mode == PublishMode::Allow)
            .then(|| {
                std::env::var("GITHUB_REPOSITORY")
                    .ok()
                    .filter(|r| is_owner_repo(r))
                    .or_else(|| root.and_then(origin_repository))
            })
            .flatten();
        Self {
            mode,
            pinned_repository,
        }
    }

    /// Under `--allow-publish`, refuses a `repository` other than the pinned
    /// one and fills in the pin when none was given (so the tool doesn't
    /// fall back to an unset $`GITHUB_REPOSITORY`). Other modes leave it as
    /// is.
    pub fn pin_repository(&self, repository: &mut Option<String>) -> Result<(), String> {
        if self.mode != PublishMode::Allow {
            return Ok(());
        }
        match (repository.as_deref(), self.pinned_repository.as_deref()) {
            (Some(requested), Some(pinned)) if requested.trim().eq_ignore_ascii_case(pinned) => {
                Ok(())
            }
            (Some(requested), Some(pinned)) => Err(format!(
                "repository {requested:?} refused: --allow-publish only publishes to this \
                 checkout's repository, {pinned:?}"
            )),
            (Some(requested), None) => Err(format!(
                "repository {requested:?} refused: --allow-publish pins publishing to \
                 $GITHUB_REPOSITORY or the origin remote, and neither is set here"
            )),
            (None, pinned) => {
                repository.clone_from(&pinned.map(str::to_string));
                Ok(())
            }
        }
    }
}

fn is_owner_repo(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(owner, repo)| !owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
}

/// `owner/repo` from a git remote URL: `git@host:owner/repo.git`,
/// `https://host/owner/repo`, `ssh://git@host/owner/repo.git`.
pub fn repository_from_remote(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let parts: Vec<&str> = trimmed.split(['/', ':']).collect();
    let [.., host, owner, repo] = parts.as_slice() else {
        return None;
    };
    (!host.is_empty() && !owner.is_empty() && !repo.is_empty()).then(|| format!("{owner}/{repo}"))
}

/// `root`'s `origin` remote as `owner/repo`. Reads config only; runs no
/// hooks.
fn origin_repository(root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "--get", "remote.origin.url"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    repository_from_remote(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_win_over_the_env_var() {
        assert_eq!(
            PublishMode::resolve(true, false, Some("deny")),
            Ok(PublishMode::Allow)
        );
        assert_eq!(
            PublishMode::resolve(false, true, Some("allow")),
            Ok(PublishMode::Deny)
        );
        assert!(PublishMode::resolve(true, true, None).is_err());
    }

    #[test]
    fn the_env_var_sets_the_mode_and_rejects_anything_else() {
        assert_eq!(
            PublishMode::resolve(false, false, None),
            Ok(PublishMode::Unset)
        );
        assert_eq!(
            PublishMode::resolve(false, false, Some("")),
            Ok(PublishMode::Unset)
        );
        assert_eq!(
            PublishMode::resolve(false, false, Some("ALLOW")),
            Ok(PublishMode::Allow)
        );
        assert_eq!(
            PublishMode::resolve(false, false, Some("deny")),
            Ok(PublishMode::Deny)
        );
        let err = PublishMode::resolve(false, false, Some("yes")).unwrap_err();
        assert!(err.contains("PAWS_MCP_PUBLISH"), "{err}");
    }

    #[test]
    fn every_tool_is_classified_once() {
        let listed: Vec<String> = crate::PawsMcpServer::new()
            .tool_names()
            .into_iter()
            .collect();
        for name in &listed {
            assert!(
                class_of(name).is_some(),
                "tool {name:?} is not in publish::TOOL_CLASSES; classify it"
            );
        }
        for (name, _) in TOOL_CLASSES {
            assert_eq!(
                TOOL_CLASSES.iter().filter(|(n, _)| n == name).count(),
                1,
                "{name:?} is classified twice"
            );
            assert!(
                listed.iter().any(|l| l == name),
                "{name:?} is classified but the server has no such tool"
            );
        }
    }

    #[test]
    fn remote_urls_parse_to_owner_repo() {
        for url in [
            "git@github.com:octo/widgets.git",
            "https://github.com/octo/widgets",
            "https://github.com/octo/widgets.git/",
            "ssh://git@github.com/octo/widgets.git\n",
        ] {
            assert_eq!(
                repository_from_remote(url).as_deref(),
                Some("octo/widgets"),
                "{url}"
            );
        }
        assert_eq!(repository_from_remote("widgets"), None);
        assert_eq!(repository_from_remote(""), None);
    }

    fn allow(pinned: Option<&str>) -> PublishPolicy {
        PublishPolicy {
            mode: PublishMode::Allow,
            pinned_repository: pinned.map(str::to_string),
        }
    }

    #[test]
    fn allow_mode_pins_the_repository() {
        let policy = allow(Some("octo/widgets"));

        let mut same = Some("Octo/Widgets".to_string());
        assert!(policy.pin_repository(&mut same).is_ok());

        let mut omitted = None;
        assert!(policy.pin_repository(&mut omitted).is_ok());
        assert_eq!(omitted.as_deref(), Some("octo/widgets"));

        let mut foreign = Some("evil/repo".to_string());
        let err = policy.pin_repository(&mut foreign).unwrap_err();
        assert!(err.contains("only publishes to"), "{err}");

        let mut unpinnable = Some("octo/widgets".to_string());
        assert!(allow(None).pin_repository(&mut unpinnable).is_err());
    }

    #[test]
    fn other_modes_leave_the_repository_alone() {
        for mode in [PublishMode::Unset, PublishMode::Deny] {
            let policy = PublishPolicy {
                mode,
                pinned_repository: None,
            };
            let mut repo = Some("any/repo".to_string());
            assert!(policy.pin_repository(&mut repo).is_ok());
            assert_eq!(repo.as_deref(), Some("any/repo"));
        }
    }
}
