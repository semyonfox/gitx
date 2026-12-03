use std::path::PathBuf;

use crate::{
    artifact,
    cache::CachePaths,
    catalog::{Compatibility, CompatibilityStatus, HostPlatform},
    error::{GitxError, Result},
    report, scanner,
};

use super::PackageSpec;
use super::policy::scan_package_metadata;
use super::registry::{BinField, PackageDist, PackageVersion, fetch_exact_version, fetch_metadata};
use super::version_cache::{
    read_tag_cache, read_version_cache, write_tag_cache, write_version_cache,
};

#[derive(Debug, Clone)]
pub(super) struct ResolvedPackage {
    pub(super) spec: PackageSpec,
    pub(super) version: PackageVersion,
    pub(super) requested_was_mutable: bool,
    pub(super) cache_status: ResolutionCacheStatus,
    // worked out once here, then read by warnings, the preflight and policy
    pub(super) scan: scanner::ScanReport,
    pub(super) compatibility: Compatibility,
    /// verified copy of a tarball source, handed to the backend instead of
    /// the URL so it runs exactly the bytes the preflight described
    pub(super) local_tarball: Option<PathBuf>,
}

impl ResolvedPackage {
    pub(super) fn new(
        spec: &PackageSpec,
        version: PackageVersion,
        requested_was_mutable: bool,
        cache_status: ResolutionCacheStatus,
    ) -> Self {
        Self {
            spec: spec.clone(),
            scan: scan_package_metadata(&version),
            compatibility: package_compatibility(&version, &HostPlatform::detect()),
            version,
            requested_was_mutable,
            cache_status,
            local_tarball: None,
        }
    }

    /// what the backend installs: the verified local file for tarball
    /// sources, otherwise the exact registry version
    pub(super) fn backend_spec(&self) -> String {
        match &self.local_tarball {
            Some(path) => path.display().to_string(),
            None => format!("{}@{}", self.version.name, self.version.version),
        }
    }

    /// spec that reproduces exactly this resolution, without the `npm:` prefix
    pub(super) fn pinned_spec(&self) -> String {
        match &self.spec {
            PackageSpec::Tarball { url, .. } => format!(
                "{url}#{}",
                self.version.dist.integrity.as_deref().unwrap_or_default()
            ),
            PackageSpec::Registry { .. } => {
                format!("{}@{}", self.version.name, self.version.version)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum ResolutionCacheStatus {
    ExactHit,
    ExactFetched,
    TagResolved {
        tag: String,
        version: String,
    },
    TagRefreshed {
        tag: String,
        version: String,
    },
    TagMoved {
        tag: String,
        previous: String,
        current: String,
    },
    TarballCached,
    TarballDownloaded,
}

pub(super) fn resolve_package(paths: &CachePaths, spec: &PackageSpec) -> Result<ResolvedPackage> {
    match spec {
        PackageSpec::Registry { name, requested } => {
            resolve_registry_package(paths, spec, name, requested.as_deref())
        }
        PackageSpec::Tarball { url, integrity } => {
            resolve_tarball(paths, spec, url, integrity.as_deref())
        }
    }
}

fn resolve_tarball(
    paths: &CachePaths,
    spec: &PackageSpec,
    url: &str,
    integrity: Option<&str>,
) -> Result<ResolvedPackage> {
    report::step(format!("Resolving package tarball {url}"));
    let pinned = integrity.is_some();

    let (path, integrity, cache_status) = match integrity {
        Some(integrity) => {
            let cached = artifact::tarball_path(paths.root(), integrity)?.exists();
            let path = artifact::ensure_tarball(paths.root(), url, integrity)?;
            let status = if cached {
                ResolutionCacheStatus::TarballCached
            } else {
                ResolutionCacheStatus::TarballDownloaded
            };
            (path, integrity.to_string(), status)
        }
        None => {
            let (path, integrity) = artifact::download_unpinned_tarball(paths.root(), url)?;
            (path, integrity, ResolutionCacheStatus::TarballDownloaded)
        }
    };

    let manifest = artifact::read_package_json(&path)?;
    let mut version: PackageVersion =
        serde_json::from_slice(&manifest).map_err(|source| GitxError::Json {
            context: format!("decoding package.json from tarball {url}"),
            source,
        })?;
    // only gitx's own view of the download is trusted for these
    version.dist = PackageDist {
        tarball: Some(url.to_string()),
        integrity: Some(integrity),
        ..PackageDist::default()
    };

    let mut resolved = ResolvedPackage::new(spec, version, !pinned, cache_status);
    resolved.local_tarball = Some(path);
    Ok(resolved)
}

fn resolve_registry_package(
    paths: &CachePaths,
    spec: &PackageSpec,
    name: &str,
    requested: Option<&str>,
) -> Result<ResolvedPackage> {
    let pinned = requested.is_some();
    let requested = requested.unwrap_or("latest");
    report::step(format!("Resolving npm package {name}@{requested}"));

    if pinned && let Some(version) = read_version_cache(paths, name, requested)? {
        report::detail(format!(
            "Using cached exact metadata for {name}@{requested}"
        ));
        validate_package_version(&version, name, requested)?;
        return Ok(ResolvedPackage::new(
            spec,
            version,
            false,
            ResolutionCacheStatus::ExactHit,
        ));
    }

    if pinned
        && looks_like_exact_version(requested)
        && let Some(version) = fetch_exact_version(name, requested)?
    {
        report::detail(format!("Fetched exact metadata for {name}@{requested}"));
        validate_package_version(&version, name, requested)?;
        write_version_cache(paths, &version)?;
        return Ok(ResolvedPackage::new(
            spec,
            version,
            false,
            ResolutionCacheStatus::ExactFetched,
        ));
    }

    let previous_tags = read_tag_cache(paths, name)?;
    let previous_tag_target = previous_tags
        .as_ref()
        .and_then(|cache| cache.tags.get(requested))
        .cloned();
    let metadata = fetch_metadata(name)?;

    let (resolved_version, requested_was_mutable) = if let Some(version) =
        metadata.dist_tags.get(requested)
    {
        (version.clone(), true)
    } else if metadata.versions.contains_key(requested) {
        (requested.to_string(), false)
    } else {
        return Err(GitxError::NpmResolution(format!(
            "`{name}` does not have version or dist-tag `{requested}`; npm semver ranges are not implemented yet"
        )));
    };

    let version = fetch_exact_version(name, &resolved_version)?.ok_or_else(|| {
        GitxError::NpmResolution(format!(
            "metadata for `{name}` points to missing version `{resolved_version}`"
        ))
    })?;
    validate_package_version(&version, name, &resolved_version)?;

    let cache_status = if requested_was_mutable {
        write_tag_cache(paths, name, &metadata.dist_tags)?;

        match previous_tag_target {
            Some(previous) if previous == version.version => ResolutionCacheStatus::TagRefreshed {
                tag: requested.to_string(),
                version: version.version.clone(),
            },
            Some(previous) => ResolutionCacheStatus::TagMoved {
                tag: requested.to_string(),
                previous,
                current: version.version.clone(),
            },
            None => ResolutionCacheStatus::TagResolved {
                tag: requested.to_string(),
                version: version.version.clone(),
            },
        }
    } else {
        ResolutionCacheStatus::ExactFetched
    };

    write_version_cache(paths, &version)?;

    Ok(ResolvedPackage::new(
        spec,
        version,
        requested_was_mutable,
        cache_status,
    ))
}

pub(super) fn validate_package_version(
    version: &PackageVersion,
    expected_name: &str,
    expected_version: &str,
) -> Result<()> {
    if version.name != expected_name || version.version != expected_version {
        return Err(GitxError::NpmResolution(format!(
            "registry metadata identity mismatch: requested `{expected_name}@{expected_version}`, received `{}@{}`",
            version.name, version.version
        )));
    }
    Ok(())
}

pub(super) fn infer_bin_name(version: &PackageVersion, requested: Option<&str>) -> Result<String> {
    match version.bin.as_ref() {
        Some(BinField::Path(_)) => Ok(unscoped_name(&version.name).to_string()),
        Some(BinField::Map(entries)) => {
            if let Some(requested) = requested
                && entries.contains_key(requested)
            {
                return Ok(requested.to_string());
            }

            if entries.len() == 1 {
                return entries.keys().next().cloned().ok_or_else(|| {
                    GitxError::NpmResolution(format!(
                        "package `{}` has no bin entries",
                        version.name
                    ))
                });
            }

            let unscoped = unscoped_name(&version.name);
            if entries.contains_key(unscoped) {
                return Ok(unscoped.to_string());
            }

            Err(GitxError::NpmResolution(format!(
                "package `{}` has multiple bins; rerun with `gitx exec --package {}@{} --bin <bin>`",
                version.name, version.name, version.version
            )))
        }
        None => Err(GitxError::NpmResolution(format!(
            "package `{}` does not declare a bin",
            version.name
        ))),
    }
}

pub(super) fn bin_names(version: &PackageVersion) -> Vec<String> {
    let mut bins = match &version.bin {
        Some(BinField::Path(_)) => vec![unscoped_name(&version.name).to_string()],
        Some(BinField::Map(entries)) => entries.keys().cloned().collect(),
        None => Vec::new(),
    };
    bins.sort();
    bins
}

pub(super) fn platform_constraints(version: &PackageVersion) -> Vec<String> {
    let mut constraints = Vec::new();
    if let Some(os) = &version.os
        && !os.is_empty()
    {
        constraints.push(format!("OS: {}", os.join(", ")));
    }
    if let Some(cpu) = &version.cpu
        && !cpu.is_empty()
    {
        constraints.push(format!("CPU: {}", cpu.join(", ")));
    }
    constraints
}

pub(super) fn package_compatibility(
    version: &PackageVersion,
    host: &HostPlatform,
) -> Compatibility {
    let os = npm_os(&host.os);
    let arch = npm_cpu(&host.arch);
    let os_matches = matches_npm_constraint(version.os.as_deref(), os);
    let cpu_matches = matches_npm_constraint(version.cpu.as_deref(), arch);
    let constraints = platform_constraints(version);

    if !os_matches || !cpu_matches {
        let mut blocked_by = Vec::new();
        if !os_matches {
            blocked_by.push(format!("OS `{os}`"));
        }
        if !cpu_matches {
            blocked_by.push(format!("CPU `{arch}`"));
        }
        return Compatibility::incompatible(
            format!(
                "package metadata excludes this host ({})",
                blocked_by.join(" and ")
            ),
            constraints,
            engine_requirements(version),
        );
    }

    if constraints.is_empty() {
        Compatibility {
            status: CompatibilityStatus::Unknown,
            summary:
                "the package does not publish OS or CPU restrictions; runtime requirements still need checking"
                    .to_string(),
            platforms: Vec::new(),
            requirements: engine_requirements(version),
        }
    } else {
        Compatibility {
            status: CompatibilityStatus::Compatible,
            summary: "published OS and CPU restrictions allow this host".to_string(),
            platforms: constraints,
            requirements: engine_requirements(version),
        }
    }
}

pub(super) fn matches_npm_constraint(values: Option<&[String]>, host_value: &str) -> bool {
    let Some(values) = values else {
        return true;
    };
    let positives: Vec<_> = values
        .iter()
        .filter_map(|value| (!value.starts_with('!')).then_some(value.as_str()))
        .collect();
    let excluded = values
        .iter()
        .filter_map(|value| value.strip_prefix('!'))
        .any(|value| value.eq_ignore_ascii_case(host_value));

    !excluded
        && (positives.is_empty()
            || positives
                .iter()
                .any(|value| value.eq_ignore_ascii_case(host_value)))
}

pub(super) fn npm_os(os: &str) -> &str {
    match os {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

pub(super) fn npm_cpu(arch: &str) -> &str {
    match arch {
        "x86_64" => "x64",
        "x86" | "i686" | "i586" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}

pub(super) fn engine_requirements(version: &PackageVersion) -> Vec<String> {
    version
        .engines
        .as_ref()
        .map(|engines| {
            engines
                .iter()
                // structured entries like ccusage's `runtime` array are
                // backend-specific metadata, not a plain requirement string
                .filter_map(|(runtime, requirement)| {
                    requirement
                        .as_str()
                        .map(|value| format!("{runtime} {value}"))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn metadata_text(value: Option<&serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::String(text) if !text.trim().is_empty() => Some(text.to_string()),
        serde_json::Value::Object(values) => values
            .get("url")
            .or_else(|| values.get("type"))
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string),
        _ => None,
    }
}

pub(crate) fn looks_like_exact_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.');

    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(major), Some(minor), Some(patch), None)
            if [major, minor, patch]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    )
}

pub(super) fn unscoped_name(package: &str) -> &str {
    package
        .rsplit_once('/')
        .map(|(_, name)| name)
        .unwrap_or(package)
}

impl ResolutionCacheStatus {
    pub(super) fn summary(&self) -> String {
        match self {
            ResolutionCacheStatus::ExactHit => "exact version cache hit".to_string(),
            ResolutionCacheStatus::ExactFetched => "exact version cached".to_string(),
            ResolutionCacheStatus::TagResolved { tag, version } => {
                format!("dist-tag `{tag}` cached as {version}")
            }
            ResolutionCacheStatus::TagRefreshed { tag, version } => {
                format!("dist-tag `{tag}` refreshed at {version}")
            }
            ResolutionCacheStatus::TagMoved {
                tag,
                previous,
                current,
            } => {
                format!("dist-tag `{tag}` moved {previous} -> {current}")
            }
            ResolutionCacheStatus::TarballCached => "pinned tarball cache hit".to_string(),
            ResolutionCacheStatus::TarballDownloaded => "tarball downloaded and hashed".to_string(),
        }
    }
}
