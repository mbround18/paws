//! Keeps host paths an MCP caller hands to a tool inside the directory the
//! server was started in.
//!
//! The CLI trusts its own user with any path. An MCP caller is a model whose
//! input may be prompt-injected, so here a `--source` (shipped into a
//! container that runs arbitrary steps) or an `--export` destination
//! (written on the host) must not reach outside the project — e.g. `~`, or
//! `~/.config/systemd/user`.

use std::path::{Component, Path, PathBuf};

/// Checks that `candidate` (relative to `root`, or absolute) stays inside
/// `root`, which must already be canonical.
///
/// The path is resolved two ways, and both must stay inside: physically
/// (each existing component's symlinks followed before a later `..` applies,
/// as the OS does) and lexically (`..` folded first, then the existing prefix
/// canonicalized, as a tool that cleans paths before opening them would). A
/// symlink that cannot be resolved is rejected outright, since writing
/// through it would land wherever it points.
pub fn ensure_within(root: &Path, candidate: &str) -> Result<(), String> {
    let joined = root.join(candidate);
    for path in [joined.clone(), lexical_normalize(&joined)] {
        let resolved = resolve(&path).map_err(|e| format!("{candidate:?}: {e}"))?;
        if !resolved.starts_with(root) {
            return Err(format!(
                "{candidate:?} resolves to {}, outside the MCP server's working directory {}",
                resolved.display(),
                root.display()
            ));
        }
    }
    Ok(())
}

/// The directory to confine host paths to: `cwd`, canonicalized. Refused when
/// it is the filesystem root or `home` (the user's home directory), where
/// confinement would still hand a caller `~/.ssh`, `~/.config` and every
/// other project, and where an omitted `--source` would ship all of it into a
/// container.
pub fn server_root(
    cwd: std::io::Result<PathBuf>,
    home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let root = cwd.and_then(|dir| dir.canonicalize()).map_err(|e| {
        format!("the MCP server could not determine its working directory ({e}), so it refuses host paths")
    })?;
    let is_home = home
        .and_then(|home| home.canonicalize().ok())
        .is_some_and(|home| home == root);
    if root.parent().is_none() || is_home {
        return Err(format!(
            "the MCP server was started in {}, which is too broad to confine host paths to; \
             start `paws mcp serve` from a project directory (configure the MCP client's \
             working directory, or `cd` into the project first)",
            root.display()
        ));
    }
    Ok(root)
}

/// The host half of an `--export CONTAINER_PATH=HOST_PATH` entry, if the
/// entry has one. A malformed entry is left for `parse_export` to reject.
pub fn export_destination(entry: &str) -> Option<&str> {
    entry.split_once('=').map(|(_, host)| host)
}

/// Folds `.` and `..` without touching the filesystem. `..` at the root stays
/// at the root.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Walks `path` component by component, canonicalizing every prefix that
/// exists (so a symlink is followed before any `..` after it applies) and
/// appending the rest as written.
fn resolve(path: &Path) -> Result<PathBuf, String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                current.pop();
            }
            Component::Normal(_) => {
                current.push(component);
                if std::fs::symlink_metadata(&current).is_ok() {
                    current = current
                        .canonicalize()
                        .map_err(|e| format!("cannot resolve {}: {e}", current.display()))?;
                }
            }
            Component::RootDir | Component::Prefix(_) => current.push(component),
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("paws-mcp-confine-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("root/nested")).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn allows_nested_and_not_yet_existing_paths_inside_the_root() {
        let dir = scratch("allowed");
        let root = dir.join("root");
        assert!(ensure_within(&root, ".").is_ok());
        assert!(ensure_within(&root, "nested").is_ok());
        assert!(ensure_within(&root, "nested/../dist/bundles").is_ok());
        assert!(ensure_within(&root, root.join("nested/new").to_str().unwrap()).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_an_absolute_path_outside_the_root() {
        let dir = scratch("absolute");
        let root = dir.join("root");
        let err = ensure_within(&root, "/etc").unwrap_err();
        assert!(err.contains("outside the MCP server's working directory"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_climbing_out_with_dot_dot() {
        let dir = scratch("dotdot");
        let root = dir.join("root");
        assert!(ensure_within(&root, "../elsewhere").is_err());
        assert!(ensure_within(&root, "nested/../../elsewhere").is_err());
        assert!(ensure_within(&root, "missing/../../elsewhere").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_symlink_pointing_out_of_the_root() {
        let dir = scratch("symlink");
        let root = dir.join("root");
        std::fs::create_dir_all(dir.join("outside/deep")).unwrap();
        std::os::unix::fs::symlink(dir.join("outside/deep"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.join("outside/nowhere"), root.join("dangling")).unwrap();

        assert!(ensure_within(&root, "link").is_err());
        assert!(ensure_within(&root, "link/new-file").is_err());
        // Physically `link/..` is `outside`, even though it folds lexically
        // to the root.
        assert!(ensure_within(&root, "link/../escaped").is_err());
        assert!(ensure_within(&root, "dangling").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn server_root_accepts_a_project_directory() {
        let dir = scratch("server-root");
        let root = dir.join("root");
        assert_eq!(server_root(Ok(root.clone()), Some(dir.clone())), Ok(root));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn server_root_refuses_the_filesystem_root() {
        let err = server_root(Ok(PathBuf::from("/")), None).unwrap_err();
        assert!(
            err.contains("start `paws mcp serve` from a project directory"),
            "{err}"
        );
    }

    #[test]
    fn server_root_refuses_the_home_directory() {
        let dir = scratch("server-root-home");
        let home = dir.join("root");
        let err = server_root(Ok(home.clone()), Some(home)).unwrap_err();
        assert!(
            err.contains("start `paws mcp serve` from a project directory"),
            "{err}"
        );
        // Also through a non-canonical spelling of the same directory.
        let err = server_root(Ok(dir.join("root/nested/..")), Some(dir.join("root"))).unwrap_err();
        assert!(err.contains("too broad"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn server_root_reports_an_unreadable_working_directory() {
        let err = server_root(Err(std::io::Error::other("gone")), None).unwrap_err();
        assert!(
            err.contains("could not determine its working directory"),
            "{err}"
        );
    }

    #[test]
    fn export_destination_takes_the_host_half() {
        assert_eq!(export_destination("dist=out/x"), Some("out/x"));
        assert_eq!(export_destination("dist"), None);
    }
}
