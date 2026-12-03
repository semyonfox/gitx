use std::{
    env, fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use crate::error::{GitxError, Result};

use super::{CACHE_MARKER, CACHE_MARKER_CONTENTS, CACHE_MARKER_TEMP_PREFIX};

pub(super) fn ensure_cache_marker(root: &Path) -> Result<()> {
    let marker = root.join(CACHE_MARKER);
    if marker.exists() {
        return validate_cache_marker(root);
    }

    let claimable = fs::read_dir(root)
        .map_err(|source| GitxError::Io {
            context: format!("reading cache root {}", root.display()),
            source,
        })?
        .all(|entry| {
            entry.is_ok_and(|entry| {
                let name = entry.file_name();
                // a concurrent first run may have just written the marker
                name.to_str().is_some_and(|name| {
                    matches!(name, "npm" | "git" | CACHE_MARKER)
                        || name.starts_with(CACHE_MARKER_TEMP_PREFIX)
                })
            })
        });
    if !claimable {
        return Err(GitxError::Message(format!(
            "refusing to claim non-GitX directory as cache root {}",
            root.display()
        )));
    }

    let mut temporary = tempfile::Builder::new()
        .prefix(CACHE_MARKER_TEMP_PREFIX)
        .tempfile_in(root)
        .map_err(|source| GitxError::Io {
            context: format!("creating cache marker in {}", root.display()),
            source,
        })?;
    temporary
        .write_all(CACHE_MARKER_CONTENTS.as_bytes())
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|source| GitxError::Io {
            context: format!("writing cache marker in {}", root.display()),
            source,
        })?;
    match temporary.persist_noclobber(&marker) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            validate_cache_marker(root)
        }
        Err(error) => Err(GitxError::Io {
            context: format!("persisting cache marker {}", marker.display()),
            source: error.error,
        }),
    }
}

pub(super) fn validate_cache_marker(root: &Path) -> Result<()> {
    let marker = root.join(CACHE_MARKER);
    let valid = fs::symlink_metadata(&marker)
        .ok()
        .filter(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .and_then(|_| fs::read_to_string(&marker).ok())
        .is_some_and(|contents| contents == CACHE_MARKER_CONTENTS);
    if !valid {
        return Err(GitxError::Message(format!(
            "refusing cache operation without a valid GitX marker in {}",
            root.display()
        )));
    }

    Ok(())
}

pub(super) fn validate_cache_root_for_removal(root: &Path) -> Result<()> {
    validate_managed_root(root, "cache root")?;

    let canonical = root.canonicalize().map_err(|source| GitxError::Io {
        context: format!("resolving cache root {}", root.display()),
        source,
    })?;
    let metadata = fs::symlink_metadata(root).map_err(|source| GitxError::Io {
        context: format!("inspecting cache root before removal {}", root.display()),
        source,
    })?;
    let current = env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|source| GitxError::Io {
            context: "resolving current directory before clearing cache".to_string(),
            source,
        })?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .map(|path| resolve_with_existing_ancestor(&path))
        .transpose()?;

    let unsafe_root = metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || canonical.parent().is_none()
        || current.starts_with(&canonical)
        || home
            .as_ref()
            .is_some_and(|home| home.starts_with(&canonical));
    if unsafe_root {
        return Err(GitxError::Message(format!(
            "refusing to clear unsafe cache root {}",
            canonical.display()
        )));
    }

    Ok(())
}

/// The user's home directory, which must be absolute. Falling back to `.`
/// would let a repo in the current directory stand in for the cache or the
/// install root.
pub(crate) fn home_dir(override_variable: &str) -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| {
            GitxError::Message(format!(
                "cannot find your home directory because HOME is unset or not absolute; set HOME or {override_variable}"
            ))
        })
}

/// Refuse a managed root that is empty, has control characters or `..`, or
/// resolves to the filesystem root, the current directory or the home
/// directory. `name` is how the error names the root, such as `GITX_HOME`.
pub(crate) fn validate_managed_root(root: &Path, name: &str) -> Result<()> {
    let refuse = |reason: &str| {
        GitxError::Message(format!(
            "refusing unsafe {name} {}: {reason}",
            root.display()
        ))
    };
    if root.as_os_str().is_empty() {
        return Err(refuse("it is empty"));
    }
    if root.to_string_lossy().chars().any(char::is_control) {
        return Err(refuse("it contains control characters"));
    }
    if root
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(refuse("it contains `..`"));
    }

    let current_dir = || {
        env::current_dir().map_err(|source| GitxError::Io {
            context: format!("resolving current directory for {name}"),
            source,
        })
    };
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        current_dir()?.join(root)
    };
    let resolved = resolve_with_existing_ancestor(&absolute)?;
    let current = current_dir()?
        .canonicalize()
        .map_err(|source| GitxError::Io {
            context: format!("resolving current directory for {name}"),
            source,
        })?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .map(|path| resolve_with_existing_ancestor(&path))
        .transpose()?;

    if resolved.parent().is_none()
        || resolved == current
        || home.as_ref().is_some_and(|home| resolved == *home)
    {
        return Err(refuse(
            "it is the filesystem root, the current directory or your home directory",
        ));
    }

    Ok(())
}

/// Canonicalise the deepest existing ancestor and append the rest, so a path
/// that does not exist yet still resolves through symlinks above it.
pub(super) fn resolve_with_existing_ancestor(path: &Path) -> Result<PathBuf> {
    let unresolvable = || GitxError::Message(format!("cannot resolve path {}", path.display()));
    let mut ancestor = path;
    while !ancestor.exists() {
        ancestor = ancestor.parent().ok_or_else(unresolvable)?;
    }

    let canonical_ancestor = ancestor.canonicalize().map_err(|source| GitxError::Io {
        context: format!("resolving path ancestor {}", ancestor.display()),
        source,
    })?;
    let tail = path.strip_prefix(ancestor).map_err(|_| unresolvable())?;

    Ok(canonical_ancestor.join(tail))
}
