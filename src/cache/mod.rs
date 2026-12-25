use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    display::terminal_safe,
    error::{NodgetError, Result},
};

mod entries;
mod import;
mod safety;

pub(crate) use import::import_package_artifact;

use entries::{
    count_entries, count_files, count_files_recursive, list_git_snapshots, remote_cache_key,
    remove_matching_entries,
};
use safety::{ensure_cache_marker, validate_cache_marker, validate_cache_root_for_removal};
pub(crate) use safety::{home_dir, validate_managed_root};

const CACHE_MARKER: &str = ".nodget-cache-v1";
const CACHE_MARKER_CONTENTS: &str = "nodget-cache-v1\n";
const CACHE_MARKER_TEMP_PREFIX: &str = ".nodget-cache-marker-";

#[derive(Debug, Clone)]
pub struct CachePaths {
    root: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalCacheKind {
    Npm,
    Pnpm,
    Bun,
}

impl ExternalCacheKind {
    pub fn all() -> Vec<Self> {
        vec![Self::Npm, Self::Bun, Self::Pnpm]
    }

    pub fn fastest_first() -> Vec<Self> {
        vec![Self::Npm]
    }

    fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Bun => "bun",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackageArtifactImportRequest {
    pub package: String,
    pub version: String,
    pub integrity: String,
    pub sources: Vec<ExternalCacheKind>,
    pub stop_after_first_import: bool,
}

impl CachePaths {
    #[cfg(test)]
    pub fn from_root_for_tests(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn discover() -> Result<Self> {
        // absolute, because backends are handed paths inside the cache and
        // resolve a relative one from their own working directory
        if let Some(root) = env::var_os("NODGET_CACHE_DIR") {
            let root = std::path::absolute(&root).map_err(|source| NodgetError::Io {
                context: "resolving NODGET_CACHE_DIR".to_string(),
                source,
            })?;
            return Ok(Self { root });
        }

        // the XDG spec says relative values are invalid, and an empty one
        // would put the cache in whatever directory nodget runs from
        if let Some(root) = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
        {
            return Ok(Self {
                root: root.join("nodget"),
            });
        }

        Ok(Self {
            root: home_dir("NODGET_CACHE_DIR")?.join(".cache").join("nodget"),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn npm_backend_cache_dir(&self) -> PathBuf {
        self.root.join("npm").join("backend-cache")
    }

    pub fn npm_tags_dir(&self) -> PathBuf {
        self.root.join("npm").join("tags")
    }

    pub fn npm_versions_dir(&self) -> PathBuf {
        self.root.join("npm").join("versions")
    }

    pub fn npm_tarballs_dir(&self) -> PathBuf {
        self.root.join("npm").join("tarballs")
    }

    pub fn package_tag_path(&self, package: &str) -> PathBuf {
        self.npm_tags_dir()
            .join(format!("{}.json", sanitize_key(package)))
    }

    pub fn package_versions_dir(&self, package: &str) -> PathBuf {
        self.npm_versions_dir().join(sanitize_key(package))
    }

    pub fn package_version_path(&self, package: &str, version: &str) -> PathBuf {
        self.package_versions_dir(package)
            .join(format!("{}.json", sanitize_key(version)))
    }

    pub fn git_snapshots_dir(&self) -> PathBuf {
        self.root.join("git").join("snapshots")
    }

    pub fn git_remote_dir(&self, remote: &str) -> PathBuf {
        self.git_snapshots_dir().join(remote_cache_key(remote))
    }

    fn base_dirs(&self) -> [PathBuf; 5] {
        [
            self.npm_backend_cache_dir(),
            self.npm_tags_dir(),
            self.npm_versions_dir(),
            self.npm_tarballs_dir(),
            self.git_snapshots_dir(),
        ]
    }

    pub fn ensure_base_dirs(&self) -> Result<()> {
        self.ensure_cache_root()?;
        let canonical_root = self.canonical_root()?;
        for path in self.base_dirs() {
            self.ensure_managed_dir_inner(&path, &canonical_root)?;
        }
        self.remove_retired_dirs();

        Ok(())
    }

    /// Older versions kept a write-only `npm/metadata` cache that nothing
    /// reads any more. Best effort, and `remove_dir_all` removes a symlink
    /// itself rather than what it points at.
    fn remove_retired_dirs(&self) {
        let retired = self.root.join("npm").join("metadata");
        if fs::symlink_metadata(&retired).is_ok() {
            let _ = fs::remove_dir_all(&retired).or_else(|_| fs::remove_file(&retired));
        }
    }

    /// Validate an existing cache for a read or a removal without creating
    /// anything. Returns false when there is no cache yet.
    fn validate_existing(&self) -> Result<bool> {
        validate_managed_root(&self.root, "cache root")?;
        let root_metadata = match fs::symlink_metadata(&self.root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(NodgetError::Io {
                    context: format!("inspecting cache root {}", self.root.display()),
                    source,
                });
            }
        };
        if !root_metadata.is_dir() {
            return Err(NodgetError::Message(format!(
                "cache root {} is not a safe directory",
                self.root.display()
            )));
        }
        let is_empty = fs::read_dir(&self.root).is_ok_and(|mut entries| entries.next().is_none());
        if is_empty {
            return Ok(false);
        }
        validate_cache_marker(&self.root)?;
        let canonical_root = self.canonical_root()?;
        for path in self.base_dirs() {
            if fs::symlink_metadata(&path).is_ok() {
                self.validate_existing_managed_dir(&path, &canonical_root)?;
            }
        }
        Ok(true)
    }

    pub(crate) fn ensure_managed_dir(&self, path: &Path) -> Result<()> {
        self.ensure_cache_root()?;
        let canonical_root = self.canonical_root()?;
        self.ensure_managed_dir_inner(path, &canonical_root)
    }

    fn canonical_root(&self) -> Result<PathBuf> {
        self.root.canonicalize().map_err(|source| NodgetError::Io {
            context: format!("resolving cache root {}", self.root.display()),
            source,
        })
    }

    /// Confirm that an existing exact-version cache can be searched without
    /// creating cache directories or claiming an arbitrary filesystem path.
    pub fn has_safe_npm_version_cache(&self) -> Result<bool> {
        Ok(self.validate_existing()? && self.npm_versions_dir().exists())
    }

    fn ensure_cache_root(&self) -> Result<()> {
        validate_managed_root(&self.root, "cache root")?;
        fs::create_dir_all(&self.root).map_err(|source| NodgetError::Io {
            context: format!("creating cache root {}", self.root.display()),
            source,
        })?;
        let metadata = fs::symlink_metadata(&self.root).map_err(|source| NodgetError::Io {
            context: format!("inspecting cache root {}", self.root.display()),
            source,
        })?;
        if !metadata.is_dir() {
            return Err(NodgetError::Message(format!(
                "cache root {} is not a directory",
                self.root.display()
            )));
        }

        ensure_cache_marker(&self.root)
    }

    fn ensure_managed_dir_inner(&self, path: &Path, canonical_root: &Path) -> Result<()> {
        if path == self.root || !path.starts_with(&self.root) {
            return Err(NodgetError::Message(format!(
                "cache directory {} is outside the managed cache root",
                path.display()
            )));
        }

        // one level at a time, so a planted symlink is refused before
        // anything gets created on the far side of it
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        let mut current = self.root.clone();
        for component in relative.components() {
            let Component::Normal(part) = component else {
                return Err(NodgetError::Message(format!(
                    "cache directory {} is outside the managed cache root",
                    path.display()
                )));
            };
            current.push(part);
            if let Err(source) = fs::create_dir(&current)
                && source.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(NodgetError::Io {
                    context: format!("creating cache directory {}", current.display()),
                    source,
                });
            }
            let is_real_dir =
                fs::symlink_metadata(&current).is_ok_and(|metadata| metadata.is_dir());
            if !is_real_dir {
                return Err(NodgetError::Message(format!(
                    "refusing unsafe cache directory {}",
                    current.display()
                )));
            }
        }
        self.validate_existing_managed_dir(path, canonical_root)
    }

    fn validate_existing_managed_dir(&self, path: &Path, canonical_root: &Path) -> Result<()> {
        if path == self.root || !path.starts_with(&self.root) {
            return Err(NodgetError::Message(format!(
                "cache directory {} is outside the managed cache root",
                path.display()
            )));
        }
        let metadata = fs::symlink_metadata(path).map_err(|source| NodgetError::Io {
            context: format!("inspecting cache directory {}", path.display()),
            source,
        })?;
        let resolved = path.canonicalize().map_err(|source| NodgetError::Io {
            context: format!("resolving cache directory {}", path.display()),
            source,
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || !resolved.starts_with(canonical_root)
            || resolved == canonical_root
        {
            return Err(NodgetError::Message(format!(
                "refusing unsafe cache directory {}",
                path.display()
            )));
        }

        Ok(())
    }
}

pub fn list_cache() -> Result<String> {
    let paths = CachePaths::discover()?;
    paths.validate_existing()?;

    let tag_count = count_files(&paths.npm_tags_dir())?;
    let version_count = count_files_recursive(&paths.npm_versions_dir())?;
    let tarball_count = count_files(&paths.npm_tarballs_dir())?;
    let backend_entries = count_entries(&paths.npm_backend_cache_dir())?;
    let git_snapshots = list_git_snapshots(&paths)?;

    let mut output = vec![
        format!("Cache root: {}", display_path(paths.root())),
        format!("NPM tag pointers: {tag_count}"),
        format!("NPM exact versions: {version_count}"),
        format!("NPM tarballs: {tarball_count}"),
        format!("NPM backend cache entries: {backend_entries}"),
        format!("Git snapshots: {}", git_snapshots.len()),
    ];

    for (remote, commit) in git_snapshots {
        output.push(format!(
            "  {} @ {}",
            terminal_safe(&remote),
            terminal_safe(&commit)
        ));
    }

    Ok(output.join("\n"))
}

pub fn clear_cache() -> Result<String> {
    let paths = CachePaths::discover()?;
    validate_managed_root(paths.root(), "cache root")?;

    if paths.root().exists() {
        validate_cache_root_for_removal(paths.root())?;
        validate_cache_marker(paths.root())?;
        fs::remove_dir_all(paths.root()).map_err(|source| NodgetError::Io {
            context: format!("clearing cache {}", paths.root().display()),
            source,
        })?;
    }

    Ok(format!("Cleared cache: {}", display_path(paths.root())))
}

pub fn remove_cache_key(key: &str) -> Result<String> {
    if key.is_empty() || key.chars().any(char::is_control) {
        return Err(NodgetError::Message(
            "cache keys cannot be empty or contain control characters".to_string(),
        ));
    }

    let paths = CachePaths::discover()?;
    let mut removed = Vec::new();
    if paths.validate_existing()? {
        remove_matching_entries(&paths, key, &mut removed)?;
    }

    if !removed.is_empty() {
        return Ok(format!("Removed cached {}", removed.join(", ")));
    }

    Err(NodgetError::Message(format!(
        "no cache entry found for `{key}`; cache root is {}",
        paths.root().display()
    )))
}

fn display_path(path: &Path) -> String {
    terminal_safe(&path.display().to_string())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

/// Seconds since the epoch for cache and install records. A clock before
/// 1970 records zero rather than failing the write.
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

pub fn sanitize_key(key: &str) -> String {
    let sanitized: String = key
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => character,
            '@' => '+',
            '/' => '=',
            _ => '_',
        })
        .collect();

    if sanitized.is_empty() || matches!(sanitized.as_str(), "." | "..") {
        format!("_{sanitized}")
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::entries::remote_cache_key;
    use super::import::npm_cacache_content_path;
    use super::{CachePaths, ExternalCacheKind, sanitize_key};
    use std::path::Path;

    #[test]
    fn sanitizes_scoped_package_names() {
        assert_eq!(sanitize_key("@eslint/js"), "+eslint=js");
        assert_eq!(sanitize_key(".."), "_..");
        assert_eq!(sanitize_key(""), "_");
    }

    #[test]
    fn hashes_git_remotes_without_scheme_collisions() {
        let https = remote_cache_key("https://example.test/owner/tool.git");
        let ssh = remote_cache_key("ssh://example.test/owner/tool.git");

        assert_ne!(https, ssh);
        assert_eq!(https.len(), 64);
        assert!(https.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn rejects_an_empty_cache_root() {
        let paths = CachePaths::from_root_for_tests("");

        assert!(paths.ensure_base_dirs().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_cache_directory_symlinks_outside_the_root() {
        use std::{fs, os::unix::fs::symlink};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        let outside = temp.path().join("outside");
        fs::create_dir_all(root.join("npm")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("npm/tags")).unwrap();
        let paths = CachePaths::from_root_for_tests(root);

        assert!(paths.ensure_base_dirs().is_err());
        assert!(fs::read_dir(outside).unwrap().next().is_none());
    }

    #[test]
    fn maps_sha512_hex_to_npm_cacache_content_path() {
        let path = npm_cacache_content_path(Path::new("/cache"), "abcdef");

        assert_eq!(
            path,
            Path::new("/cache")
                .join("_cacache")
                .join("content-v2")
                .join("sha512")
                .join("ab")
                .join("cd")
                .join("ef")
        );
    }

    #[test]
    fn orders_external_cache_imports_fastest_first() {
        assert_eq!(
            ExternalCacheKind::fastest_first(),
            vec![ExternalCacheKind::Npm]
        );
    }
}
