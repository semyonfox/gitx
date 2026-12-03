use std::{
    fs,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{
    error::{GitxError, Result},
    git,
    npm::{self, PackageSpec},
    source,
};

use super::{CachePaths, hex_encode};

pub(super) fn list_git_snapshots(paths: &CachePaths) -> Result<Vec<(String, String)>> {
    let snapshots_dir = paths.git_snapshots_dir();
    if !snapshots_dir.exists() {
        return Ok(Vec::new());
    }

    let mut snapshots = Vec::new();
    for remote_entry in read_dir_entries(&snapshots_dir)? {
        if !remote_entry.is_dir() {
            continue;
        }

        for commit_entry in read_dir_entries(&remote_entry)? {
            let commit_name = file_name_string(&commit_entry);
            if commit_entry.is_dir()
                && git::is_commit_dir_name(&commit_name)
                && let Some((remote, commit)) = git::snapshot_identity(&remote_entry, &commit_name)
            {
                snapshots.push((remote, commit));
            }
        }
    }

    snapshots.sort();
    Ok(snapshots)
}

pub(super) fn read_dir_entries(path: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path).map_err(|source| GitxError::Io {
        context: format!("reading cache directory {}", path.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading cache directory entry in {}", path.display()),
            source,
        })?;
        entries.push(entry.path());
    }

    Ok(entries)
}

pub(super) fn file_name_string(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub(super) fn remove_matching_entries(
    paths: &CachePaths,
    key: &str,
    removed: &mut Vec<String>,
) -> Result<()> {
    if let Ok(PackageSpec::Registry {
        name: package,
        requested: Some(version),
        ..
    }) = npm::parse_package_spec(key)
    {
        let version_path = paths.package_version_path(&package, &version);
        if version_path.exists() {
            fs::remove_file(&version_path).map_err(|source| GitxError::Io {
                context: format!("removing cache file {}", version_path.display()),
                source,
            })?;
            removed.push(format!("version {package}@{version}"));
        }
    }

    let tag_path = paths.package_tag_path(key);
    if tag_path.exists() {
        fs::remove_file(&tag_path).map_err(|source| GitxError::Io {
            context: format!("removing cache file {}", tag_path.display()),
            source,
        })?;

        removed.push(format!("tag pointers {key}"));
    }

    let versions_dir = paths.package_versions_dir(key);
    if versions_dir.exists() {
        fs::remove_dir_all(&versions_dir).map_err(|source| GitxError::Io {
            context: format!("removing cache directory {}", versions_dir.display()),
            source,
        })?;

        removed.push(format!("versions {key}"));
    }

    removed.extend(remove_git_snapshots(paths, key)?);
    Ok(())
}

pub(super) fn count_files(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }

    let mut count = 0;
    for entry in fs::read_dir(path).map_err(|source| GitxError::Io {
        context: format!("reading cache directory {}", path.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading cache directory entry in {}", path.display()),
            source,
        })?;
        if entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            count += 1;
        }
    }

    Ok(count)
}

pub(super) fn count_entries(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }

    let count = fs::read_dir(path)
        .map_err(|source| GitxError::Io {
            context: format!("reading cache directory {}", path.display()),
            source,
        })?
        .count();

    Ok(count)
}

pub(super) fn count_files_recursive(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }

    let mut count = 0;
    for entry in fs::read_dir(path).map_err(|source| GitxError::Io {
        context: format!("reading cache directory {}", path.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading cache directory entry in {}", path.display()),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| GitxError::Io {
            context: format!("reading cache file type {}", entry.path().display()),
            source,
        })?;
        if file_type.is_dir() {
            count += count_files_recursive(&entry.path())?;
        } else if file_type.is_file() {
            count += 1;
        }
    }

    Ok(count)
}

pub(super) fn remove_git_snapshots(paths: &CachePaths, key: &str) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    let snapshots_dir = paths.git_snapshots_dir();
    if !snapshots_dir.exists() {
        return Ok(removed);
    }

    // a git source key removes snapshots for that remote, optionally
    // narrowed to a single pinned commit
    if let Ok(parsed) = source::Source::parse(key)
        && let Some(remote) = parsed.resolved_remote()
    {
        let remote_dir = paths.git_remote_dir(remote);
        if remote_dir.exists() {
            match parsed.resolved_commit() {
                Some(commit) => {
                    removed.extend(remove_snapshots_by_prefix(&remote_dir, commit, remote)?);
                }
                None => {
                    fs::remove_dir_all(&remote_dir).map_err(|source| GitxError::Io {
                        context: format!("removing cache directory {}", remote_dir.display()),
                        source,
                    })?;
                    removed.push(format!("git snapshots for {remote}"));
                }
            }
        }
        return Ok(removed);
    }

    // a bare hex key removes matching commits across all remotes
    if key.len() >= 7 && key.chars().all(|character| character.is_ascii_hexdigit()) {
        for remote_entry in read_dir_entries(&snapshots_dir)? {
            if !remote_entry.is_dir() {
                continue;
            }
            let remote_name = file_name_string(&remote_entry);
            removed.extend(remove_snapshots_by_prefix(
                &remote_entry,
                key,
                &remote_name,
            )?);
        }
    }

    Ok(removed)
}

pub(super) fn remove_snapshots_by_prefix(
    remote_dir: &Path,
    prefix: &str,
    remote_label: &str,
) -> Result<Vec<String>> {
    let prefix = prefix.to_ascii_lowercase();
    let mut removed = Vec::new();

    for entry in read_dir_entries(remote_dir)? {
        let name = file_name_string(&entry);
        if !entry.is_dir() || !git::is_commit_dir_name(&name) || !name.starts_with(&prefix) {
            continue;
        }

        fs::remove_dir_all(&entry).map_err(|source| GitxError::Io {
            context: format!("removing cache directory {}", entry.display()),
            source,
        })?;

        let marker = git::snapshot_marker_path(remote_dir, &name);
        if marker.exists() {
            fs::remove_file(&marker).map_err(|source| GitxError::Io {
                context: format!("removing cache file {}", marker.display()),
                source,
            })?;
        }

        removed.push(format!("git snapshot {remote_label} @ {name}"));
    }

    Ok(removed)
}

pub(super) fn remote_cache_key(remote: &str) -> String {
    hex_encode(&Sha256::digest(remote.as_bytes()))
}
