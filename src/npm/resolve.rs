use std::path::{Path, PathBuf};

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
    /// verified copy of the package tarball, handed to the backend instead
    /// of a registry spec or URL. Registry packages only get one in
    /// `verify_tarball`, so inspect and install stay metadata-only
    pub(super) local_tarball: Option<PathBuf>,
}

impl ResolvedPackage {
    pub(super) fn new(
        spec: &PackageSpec,
        version: PackageVersion,
        requested_was_mutable: bool,
        cache_status: ResolutionCacheStatus,
        local_tarball: Option<PathBuf>,
    ) -> Self {
        Self {
            spec: spec.clone(),
            scan: scan_package_metadata(&version),
            compatibility: package_compatibility(&version, &HostPlatform::detect()),
            version,
            requested_was_mutable,
            cache_status,
            local_tarball,
        }
    }

    /// what the backend installs: the verified local tarball, so it runs
    /// exactly the bytes the preflight described. Never a registry spec the
    /// backend would download again
    pub(super) fn backend_spec(&self) -> Result<String> {
        self.local_tarball
            .as_ref()
            .map(|path| path.display().to_string())
            .ok_or_else(|| {
                GitxError::Message(format!(
                    "{}@{} has no verified tarball to hand to the backend",
                    self.version.name, self.version.version
                ))
            })
    }

    /// Fetch the registry tarball through the integrity cache and describe
    /// the package from its own package.json. A pinned cached tarball needs
    /// no network.
    pub(super) fn verify_tarball(self, paths: &CachePaths) -> Result<Self> {
        if self.local_tarball.is_some() {
            return Ok(self);
        }
        let label = format!("{}@{}", self.version.name, self.version.version);
        // resolution only succeeds with a canonical sha512
        let integrity = self.version.dist.integrity.clone().unwrap_or_default();
        let tarball_url = self.version.dist.tarball.as_deref().ok_or_else(|| {
            GitxError::NpmResolution(format!(
                "registry metadata for `{label}` has no tarball URL"
            ))
        })?;
        let cached = artifact::tarball_path(paths.root(), &integrity)?.exists();
        let path = artifact::ensure_tarball(paths.root(), tarball_url, &integrity)?;
        report::detail(if cached {
            format!("Using the verified cached tarball for {label}")
        } else {
            format!("Downloaded and verified the tarball for {label}")
        });

        let version = with_packed_manifest(self.version, &path)?;
        Ok(Self::new(
            &self.spec,
            version,
            self.requested_was_mutable,
            self.cache_status,
            Some(path),
        ))
    }

    /// spec that reproduces exactly this resolution, without the `npm:` prefix
    pub(super) fn pinned_spec(&self) -> String {
        match &self.spec {
            PackageSpec::Tarball { url, .. } => format!(
                "{url}#{}",
                self.version.dist.integrity.as_deref().unwrap_or_default()
            ),
            // resolution only succeeds with a sha512, so registry pins
            // always carry the bytes they were checked against
            PackageSpec::Registry { .. } => format!(
                "{}@{}#{}",
                self.version.name,
                self.version.version,
                self.version.dist.integrity.as_deref().unwrap_or_default()
            ),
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
        PackageSpec::Registry {
            name,
            requested,
            integrity,
        } => resolve_registry_package(
            paths,
            spec,
            name,
            requested.as_deref(),
            integrity.as_deref(),
        ),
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

    Ok(ResolvedPackage::new(
        spec,
        version,
        !pinned,
        cache_status,
        Some(path),
    ))
}

fn resolve_registry_package(
    paths: &CachePaths,
    spec: &PackageSpec,
    name: &str,
    requested: Option<&str>,
    pin: Option<&str>,
) -> Result<ResolvedPackage> {
    let (mut version, requested_was_mutable, cache_status) =
        resolve_registry_metadata(paths, name, requested, pin)?;
    let label = format!("{}@{}", version.name, version.version);

    // the backend runs the tarball this integrity names, so a version without
    // a sha512 has nothing to verify it against. registry.npmjs.org
    // backfilled sha512 for every version, so this only trips on a mirror
    // that drops it
    let integrity = version
        .dist
        .integrity
        .as_deref()
        .filter(|integrity| {
            integrity
                .split_whitespace()
                .any(|hash| hash.starts_with("sha512-"))
        })
        .ok_or_else(|| {
            GitxError::NpmResolution(format!(
                "registry metadata for `{label}` has no sha512 integrity, so GitX cannot verify the tarball it would run"
            ))
        })
        .and_then(artifact::canonical_sha512)?;
    if let Some(pin) = pin
        && artifact::canonical_sha512(pin)? != integrity
    {
        return Err(GitxError::NpmResolution(format!(
            "registry now serves `{label}` with integrity {integrity}, but it is pinned to {pin}; refusing to run different bytes under the same version"
        )));
    }
    version.dist.integrity = Some(integrity);

    Ok(ResolvedPackage::new(
        spec,
        version,
        requested_was_mutable,
        cache_status,
        None,
    ))
}

/// npm installs from the package.json inside the tarball, not from the
/// registry's copy of it, and the two can disagree. Scripts, bins,
/// dependencies and platform fields come from the tarball so the preflight
/// and the script policy describe what will run. Display fields stay as the
/// registry normalised them at publish.
fn with_packed_manifest(registry: PackageVersion, tarball: &Path) -> Result<PackageVersion> {
    let manifest = artifact::read_package_json(tarball)?;
    let packed: PackageVersion =
        serde_json::from_slice(&manifest).map_err(|source| GitxError::Json {
            context: format!(
                "decoding package.json from the tarball for {}@{}",
                registry.name, registry.version
            ),
            source,
        })?;
    if packed.name != registry.name
        || clean_version(&packed.version) != clean_version(&registry.version)
    {
        return Err(GitxError::NpmResolution(format!(
            "the tarball for `{}@{}` contains package.json for `{}@{}`",
            registry.name, registry.version, packed.name, packed.version
        )));
    }

    Ok(PackageVersion {
        scripts: packed.scripts,
        // publish turns `directories.bin` into `bin`, the raw file may not
        bin: packed.bin.or(registry.bin),
        dependencies: packed.dependencies,
        optional_dependencies: packed.optional_dependencies,
        peer_dependencies: packed.peer_dependencies,
        os: packed.os,
        cpu: packed.cpu,
        engines: packed.engines,
        // the registry derives these from binding.gyp and install scripts
        has_install_script: (registry.has_install_script == Some(true)
            || packed.has_install_script == Some(true))
        .then_some(true),
        gypfile: (registry.gypfile == Some(true) || packed.gypfile == Some(true)).then_some(true),
        ..registry
    })
}

/// npm cleans `v1.2.3` and build metadata out of versions at publish
fn clean_version(version: &str) -> &str {
    let version = version.trim().trim_start_matches(['v', '=']);
    version.split_once('+').map_or(version, |(core, _)| core)
}

fn same_sha512(integrity: Option<&str>, pin: &str) -> bool {
    match (
        integrity.map(artifact::canonical_sha512),
        artifact::canonical_sha512(pin),
    ) {
        (Some(Ok(left)), Ok(right)) => left == right,
        _ => false,
    }
}

/// Registry metadata for one version: whether the request was a dist-tag,
/// and how the version cache answered
fn resolve_registry_metadata(
    paths: &CachePaths,
    name: &str,
    requested: Option<&str>,
    pin: Option<&str>,
) -> Result<(PackageVersion, bool, ResolutionCacheStatus)> {
    let pinned = requested.is_some();
    let requested = requested.unwrap_or("latest");
    report::step(format!("Resolving npm package {name}@{requested}"));

    // a cached entry that disagrees with the pin may come from another
    // registry, so ask the registry before refusing
    if pinned
        && let Some(version) = read_version_cache(paths, name, requested)?
        && pin.is_none_or(|pin| same_sha512(version.dist.integrity.as_deref(), pin))
    {
        report::detail(format!(
            "Using cached exact metadata for {name}@{requested}"
        ));
        validate_package_version(&version, name, requested)?;
        return Ok((version, false, ResolutionCacheStatus::ExactHit));
    }

    if pinned
        && looks_like_exact_version(requested)
        && let Some(version) = fetch_exact_version(name, requested)?
    {
        report::detail(format!("Fetched exact metadata for {name}@{requested}"));
        validate_package_version(&version, name, requested)?;
        write_version_cache(paths, &version)?;
        return Ok((version, false, ResolutionCacheStatus::ExactFetched));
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

    Ok((version, requested_was_mutable, cache_status))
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
