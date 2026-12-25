use std::{collections::HashMap, fs, io::Write, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    cache::{CachePaths, unix_now},
    catalog::HostPlatform,
    error::{NodgetError, Result},
};

use super::DEFAULT_REGISTRY;
use super::PackageSearchMatch;
use super::platform::{engine_requirements, package_compatibility, platform_constraints};
use super::registry::{PackageVersion, resolution_registry};
use super::resolve::{bin_names, metadata_text};

/// Bumped when older entries cannot be trusted. Schema 1 entries could hold
/// script-less data copied from the abbreviated packument.
pub(super) const VERSION_CACHE_SCHEMA: u32 = 2;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct PackageVersionCache {
    #[serde(default)]
    pub(super) schema: u32,
    pub(super) package: String,
    pub(super) version: String,
    pub(super) cached_at: u64,
    /// the registry this came from. Entries written before it was recorded
    /// came from the default registry
    #[serde(default)]
    pub(super) registry: Option<String>,
    pub(super) metadata: PackageVersion,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct PackageTagCache {
    pub(super) package: String,
    pub(super) cached_at: u64,
    pub(super) tags: HashMap<String, String>,
}

/// Return exact package versions already known to Nodget without contacting the
/// registry. Corrupt or unsafe cache entries are ignored rather than trusted.
pub fn search_cached(query: &str) -> Result<Vec<PackageSearchMatch>> {
    let paths = CachePaths::discover()?;
    if !paths.has_safe_npm_version_cache()? {
        return Ok(Vec::new());
    }

    let normalized = query.trim().to_ascii_lowercase();
    // JSON escapes quotes and backslashes, and a query with spaces can match
    // across the name and keywords, so those queries skip the shortcut
    let raw_prefilter =
        !normalized.contains(['"', '\\']) && !normalized.contains(char::is_whitespace);
    let host = HostPlatform::detect();
    let mut matches = Vec::new();
    let versions_dir = paths.npm_versions_dir();
    for package_entry in fs::read_dir(&versions_dir).map_err(|source| NodgetError::Io {
        context: format!("reading npm version cache {}", versions_dir.display()),
        source,
    })? {
        let package_entry = package_entry.map_err(|source| NodgetError::Io {
            context: format!(
                "reading npm version cache entry in {}",
                versions_dir.display()
            ),
            source,
        })?;
        let package_type = package_entry
            .file_type()
            .map_err(|source| NodgetError::Io {
                context: format!(
                    "inspecting npm version cache entry {}",
                    package_entry.path().display()
                ),
                source,
            })?;
        if !package_type.is_dir() || package_type.is_symlink() {
            continue;
        }

        for version_entry in
            fs::read_dir(package_entry.path()).map_err(|source| NodgetError::Io {
                context: format!(
                    "reading npm package cache {}",
                    package_entry.path().display()
                ),
                source,
            })?
        {
            let version_entry = version_entry.map_err(|source| NodgetError::Io {
                context: format!(
                    "reading npm package cache entry in {}",
                    package_entry.path().display()
                ),
                source,
            })?;
            let version_type = version_entry
                .file_type()
                .map_err(|source| NodgetError::Io {
                    context: format!(
                        "inspecting npm package cache entry {}",
                        version_entry.path().display()
                    ),
                    source,
                })?;
            if !version_type.is_file() || version_type.is_symlink() {
                continue;
            }

            let Ok(body) = fs::read_to_string(version_entry.path()) else {
                continue;
            };
            // the name, description and keywords all sit in the raw JSON, so a
            // file that lacks the query anywhere cannot match and is not parsed
            if raw_prefilter && !body.to_ascii_lowercase().contains(&normalized) {
                continue;
            }
            let Ok(cache) = serde_json::from_str::<PackageVersionCache>(&body) else {
                continue;
            };
            if cache.schema != VERSION_CACHE_SCHEMA
                || cache.package != cache.metadata.name
                || cache.version != cache.metadata.version
                || !package_matches(&cache.metadata, &normalized)
            {
                continue;
            }

            let metadata = cache.metadata;
            matches.push(PackageSearchMatch {
                name: metadata.name.clone(),
                version: metadata.version.clone(),
                description: metadata.description.clone(),
                homepage: metadata_text(metadata.homepage.as_ref()),
                license: metadata_text(metadata.license.as_ref()),
                bins: bin_names(&metadata),
                platforms: platform_constraints(&metadata),
                requirements: engine_requirements(&metadata),
                compatibility: package_compatibility(&metadata, &host),
                registry_score: None,
            });
        }
    }

    matches.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.version.cmp(&right.version))
    });
    Ok(matches)
}

pub(super) fn read_version_cache(
    paths: &CachePaths,
    package: &str,
    version: &str,
) -> Result<Option<PackageVersion>> {
    let path = paths.package_version_path(package, version);
    let Some(body) = read_cache_body(&path, "unreadable version")? else {
        return Ok(None);
    };
    let cache = match serde_json::from_str::<PackageVersionCache>(&body) {
        Ok(cache) => cache,
        Err(_) => {
            discard_cache_file(&path, "corrupt version")?;
            return Ok(None);
        }
    };

    if cache.schema != VERSION_CACHE_SCHEMA {
        discard_cache_file(&path, "outdated version")?;
        return Ok(None);
    }

    if cache.package != package
        || cache.version != version
        || cache.metadata.name != package
        || cache.metadata.version != version
    {
        discard_cache_file(&path, "mismatched version")?;
        return Ok(None);
    }

    // metadata from another registry describes different bytes, so it is a
    // miss, and the fresh fetch overwrites it
    let cached_registry = cache.registry.as_deref().unwrap_or(DEFAULT_REGISTRY);
    if !same_registry(cached_registry, &resolution_registry()?) {
        return Ok(None);
    }

    Ok(Some(cache.metadata))
}

fn same_registry(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

pub(super) fn write_version_cache(paths: &CachePaths, version: &PackageVersion) -> Result<()> {
    let package_dir = paths.package_versions_dir(&version.name);
    paths.ensure_managed_dir(&package_dir)?;

    let path = paths.package_version_path(&version.name, &version.version);
    let cache = PackageVersionCache {
        schema: VERSION_CACHE_SCHEMA,
        package: version.name.clone(),
        version: version.version.clone(),
        cached_at: unix_now(),
        registry: Some(resolution_registry()?),
        metadata: version.clone(),
    };
    let body = serde_json::to_string_pretty(&cache).map_err(|source| NodgetError::Json {
        context: format!("encoding version cache {}", path.display()),
        source,
    })?;

    write_cache_file(&path, body.as_bytes(), "version")
}

pub(super) fn read_tag_cache(paths: &CachePaths, package: &str) -> Result<Option<PackageTagCache>> {
    let path = paths.package_tag_path(package);
    let Some(body) = read_cache_body(&path, "unreadable tag")? else {
        return Ok(None);
    };
    let cache = match serde_json::from_str::<PackageTagCache>(&body) {
        Ok(cache) => cache,
        Err(_) => {
            discard_cache_file(&path, "corrupt tag")?;
            return Ok(None);
        }
    };

    if cache.package != package {
        discard_cache_file(&path, "mismatched tag")?;
        return Ok(None);
    }

    Ok(Some(cache))
}

pub(super) fn write_tag_cache(
    paths: &CachePaths,
    package: &str,
    tags: &HashMap<String, String>,
) -> Result<()> {
    paths.ensure_managed_dir(&paths.npm_tags_dir())?;

    let path = paths.package_tag_path(package);
    let cache = PackageTagCache {
        package: package.to_string(),
        cached_at: unix_now(),
        tags: tags.clone(),
    };
    let body = serde_json::to_string_pretty(&cache).map_err(|source| NodgetError::Json {
        context: format!("encoding tag cache {}", path.display()),
        source,
    })?;

    write_cache_file(&path, body.as_bytes(), "tag")
}

pub(super) fn write_cache_file(path: &Path, body: &[u8], kind: &str) -> Result<()> {
    // callers create the directory through the managed cache checks
    let parent = path
        .parent()
        .ok_or_else(|| NodgetError::Message(format!("invalid cache path {}", path.display())))?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| NodgetError::Io {
            context: format!(
                "creating temporary {kind} cache file in {}",
                parent.display()
            ),
            source,
        })?;
    // no fsync: a torn entry after a crash is discarded as corrupt on read
    temporary
        .write_all(body)
        .map_err(|source| NodgetError::Io {
            context: format!("writing temporary {kind} cache file for {}", path.display()),
            source,
        })?;

    temporary
        .persist(path)
        .map(|_| ())
        .map_err(|error| NodgetError::Io {
            context: format!("persisting {kind} cache file {}", path.display()),
            source: error.error,
        })
}

/// A cache entry that cannot be read is a miss, whatever is in the way:
/// a directory, a dangling symlink or a file without read permission.
pub(super) fn read_cache_body(path: &Path, kind: &str) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(body) => Ok(Some(body)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // a dangling symlink reads as missing but still blocks the write
            if fs::symlink_metadata(path).is_ok() {
                discard_cache_file(path, kind)?;
            }
            Ok(None)
        }
        Err(_) => {
            discard_cache_file(path, kind)?;
            Ok(None)
        }
    }
}

pub(super) fn discard_cache_file(path: &Path, kind: &str) -> Result<()> {
    let is_dir = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let removed = if is_dir {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|source| NodgetError::Io {
        context: format!("removing {kind} cache {}", path.display()),
        source,
    })
}

pub(super) fn package_matches(version: &PackageVersion, normalized_query: &str) -> bool {
    let description = version.description.as_deref().unwrap_or_default();
    let keywords = version
        .keywords
        .as_deref()
        .map(|keywords| keywords.join(" "))
        .unwrap_or_default();
    format!("{} {description} {keywords}", version.name)
        .to_ascii_lowercase()
        .contains(normalized_query)
}
