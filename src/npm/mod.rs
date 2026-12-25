use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    artifact,
    cache::CachePaths,
    catalog::Compatibility,
    contract::{Stop, StopCode},
    display::{shell_quote, terminal_safe},
    error::{NodgetError, Result},
    preflight::{self, Warning},
    prompt, report,
};

mod backend;
mod platform;
mod policy;
mod registry;
mod resolve;
mod version_cache;

pub(crate) use registry::{encode_package_name, resolution_registry, search_registry_at};
pub(crate) use resolve::looks_like_exact_version;
pub(crate) use version_cache::search_cached;

use backend::{backend_name, choose_backend, run_with_npm, run_with_pnpm};
use platform::{engine_requirements, platform_constraints};
use policy::{
    has_deny_scan_findings, incompatible_package_names, lifecycle_script_packages,
    metadata_warnings, package_warnings,
};
use registry::BinField;
use resolve::{
    ResolvedPackage, bin_names, infer_bin_name, metadata_text, resolve_package, unscoped_name,
};

pub const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageBackend {
    Auto,
    Bun,
    Npm,
    Pnpm,
}

#[derive(Debug, Clone)]
pub struct PackageRunRequest {
    pub target: String,
    pub packages: Vec<String>,
    pub args: Vec<String>,
    pub backend: PackageBackend,
    /// somebody said yes already, or this asks
    pub agreed: bool,
    /// or somebody agreed to the file with this hash
    pub agreed_file: Option<String>,
    pub allow_scripts: bool,
    pub allow_dangerous_scripts: bool,
    pub preview: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageSpec {
    /// `name`, `name@version` or `name@version#sha512-...`. The pin makes
    /// resolution refuse a registry that now serves other bytes.
    Registry {
        name: String,
        requested: Option<String>,
        integrity: Option<String>,
    },
    /// An https tarball, optionally pinned as `<url>#sha512-...` so a cached
    /// copy can run without touching the network.
    Tarball {
        url: String,
        integrity: Option<String>,
    },
}

/// A package candidate available from the public registry or Nodget's local
/// exact-version cache. Search never materializes or executes this package.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageSearchMatch {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub bins: Vec<String>,
    pub platforms: Vec<String>,
    pub requirements: Vec<String>,
    pub compatibility: Compatibility,
    pub registry_score: Option<f64>,
}

pub fn run_package(request: PackageRunRequest) -> Result<()> {
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;

    let package_specs = package_specs_for_request(&request)?;
    report::step(format!(
        "Resolving {} package specification(s)",
        package_specs.len()
    ));
    let mut resolved = Vec::new();
    for spec in package_specs {
        resolved.push(resolve_package(&paths, &spec)?.verify_tarball(&paths)?);
    }

    let backend = choose_backend(&request)?;
    report::step(format!("Using {} for package execution", backend.label()));
    let command_name = command_name_for_request(&request, &resolved)?;
    validate_command_name(&command_name)?;
    let has_deny_findings = has_deny_scan_findings(&resolved);
    let incompatible_packages = incompatible_package_names(&resolved);
    let warnings = package_warnings(
        &resolved,
        request.allow_scripts,
        request.allow_dangerous_scripts,
    );

    report::step("Checking package metadata and lifecycle policy");
    print_preflight(
        &resolved,
        backend,
        &paths,
        &command_name,
        &request,
        &warnings,
    );
    if request.preview {
        return Ok(());
    }

    if !incompatible_packages.is_empty() {
        return Err(NodgetError::Message(format!(
            "refusing to run package(s) that exclude this host: {}",
            incompatible_packages.join(", ")
        )));
    }
    if has_deny_findings && !request.allow_dangerous_scripts {
        return Err(Stop::new(
            StopCode::Refused,
            "the scan found something dangerous in its scripts, listed above. Nothing ran",
        )
        .into());
    }
    let lifecycle_packages = lifecycle_script_packages(&resolved);
    if !request.allow_scripts && !lifecycle_packages.is_empty() {
        return Err(NodgetError::Message(format!(
            "refusing to run {} without its install scripts; read them in the preflight and rerun with --allow-scripts to run them",
            terminal_safe(&lifecycle_packages.join(", "))
        )));
    }
    let same_file = request.agreed_file.is_some()
        && matches!(resolved.as_slice(), [only] if only.version.dist.integrity == request.agreed_file);
    if !request.agreed && !same_file {
        let mut again = if request.packages.is_empty() {
            vec![format!(
                "nodget run {}",
                shell_quote(&format!(
                    "npm:{}",
                    request
                        .target
                        .strip_prefix("npm:")
                        .unwrap_or(&request.target)
                ))
            )]
        } else {
            let mut exec = vec!["nodget exec".to_string()];
            exec.extend(match request.backend {
                PackageBackend::Auto => None,
                PackageBackend::Bun => Some("--backend bun".to_string()),
                PackageBackend::Npm => Some("--backend npm".to_string()),
                PackageBackend::Pnpm => Some("--backend pnpm".to_string()),
            });
            for package in &request.packages {
                exec.push(format!("--package {}", shell_quote(package)));
            }
            exec.push(shell_quote(&request.target));
            exec
        };
        if !request.args.is_empty() {
            again.push("--".to_string());
            again.extend(request.args.iter().map(|arg| shell_quote(arg)));
        }
        prompt::confirm(
            "Run?",
            Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "{} needs a person's yes at a terminal. Nothing ran",
                    request.target
                ),
            )
            .next(again.join(" ")),
        )?;
    }
    report::step(format!(
        "Handing off download and execution to {}",
        backend.label()
    ));

    match backend {
        PackageBackend::Npm => run_with_npm(&paths, &resolved, &command_name, &request),
        PackageBackend::Pnpm => run_with_pnpm(&paths, &resolved, &command_name, &request),
        PackageBackend::Auto | PackageBackend::Bun => {
            unreachable!("choose_backend returns npm or pnpm")
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackageInspection {
    pub package: String,
    pub version: String,
    pub bin: Option<String>,
    pub compatibility: Compatibility,
    pub integrity: Option<String>,
    pub warnings: Vec<Warning>,
}

pub fn inspect_package_spec(input: &str) -> Result<PackageInspection> {
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;
    let spec = parse_package_spec(input)?;
    Ok(describe_package(&resolve_package(&paths, &spec)?))
}

fn describe_package(resolved: &ResolvedPackage) -> PackageInspection {
    let resolved_packages = std::slice::from_ref(resolved);
    PackageInspection {
        package: resolved.version.name.clone(),
        version: resolved.version.version.clone(),
        bin: infer_bin_name(&resolved.version, None).ok(),
        compatibility: resolved.compatibility.clone(),
        integrity: resolved.version.dist.integrity.clone(),
        warnings: metadata_warnings(resolved_packages, false),
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageReview {
    pub origin: String,
    pub package: String,
    pub package_version: String,
    pub integrity: String,
    pub integrity_source: &'static str,
    pub registry_publisher: Option<String>,
    pub bin: Option<String>,
    pub binaries: BTreeMap<String, String>,
    pub lifecycle_scripts: BTreeMap<String, String>,
    pub dependencies: BTreeMap<String, String>,
    pub warnings: Vec<String>,
}

pub(crate) fn review_package(paths: &CachePaths, input: &str) -> Result<PackageReview> {
    let spec = parse_package_spec(input)?;
    let resolved = resolve_package(paths, &spec)?.verify_tarball(paths)?;
    let warnings = metadata_warnings(std::slice::from_ref(&resolved), false)
        .into_iter()
        .map(|warning| warning.text)
        .collect();
    let version = resolved.version;
    // a package.json inside a direct download cannot speak for a registry
    let (origin, integrity_source, publisher) = match spec {
        PackageSpec::Registry { .. } => (
            registry::resolution_registry()?,
            "registry",
            version.publisher.as_ref().map(|user| user.name.clone()),
        ),
        PackageSpec::Tarball { url, integrity } => (
            url,
            if integrity.is_some() {
                "pin"
            } else {
                "computed"
            },
            None,
        ),
    };
    let bin = infer_bin_name(&version, None)
        .ok()
        .filter(|name| validate_command_name(name).is_ok());
    let mut lifecycle_scripts = BTreeMap::new();
    if let Some(scripts) = &version.scripts {
        for name in policy::lifecycle_scripts(&version).unwrap_or_default() {
            lifecycle_scripts.insert(name.to_string(), scripts[name].clone());
        }
    }
    let dependencies = [
        &version.peer_dependencies,
        &version.dependencies,
        &version.optional_dependencies,
    ]
    .into_iter()
    .flatten()
    .flatten()
    .map(|(name, range)| (name.clone(), range.clone()))
    .collect();
    let binaries = match version.bin {
        Some(BinField::Path(path)) => {
            BTreeMap::from([(unscoped_name(&version.name).to_string(), path)])
        }
        Some(BinField::Map(entries)) => entries,
        None => BTreeMap::new(),
    };
    Ok(PackageReview {
        origin,
        package: version.name,
        package_version: version.version,
        integrity: version
            .dist
            .integrity
            .ok_or_else(|| NodgetError::NpmResolution("missing tarball integrity".to_string()))?,
        integrity_source,
        registry_publisher: publisher,
        bin,
        binaries,
        lifecycle_scripts,
        dependencies,
        warnings,
    })
}

pub fn parse_package_spec(input: &str) -> Result<PackageSpec> {
    let input = input.strip_prefix("npm:").unwrap_or(input);

    if input.is_empty() || input.chars().any(char::is_control) {
        return Err(NodgetError::NpmResolution(
            "package spec cannot be empty or contain control characters".to_string(),
        ));
    }

    if input.starts_with("https://") || input.starts_with("http://") {
        return parse_tarball_spec(input);
    }

    let (input, integrity) = match input.split_once('#') {
        Some((spec, pin)) => {
            validate_sha512_pin(pin)?;
            (spec, Some(pin.to_string()))
        }
        None => (input, None),
    };

    let version_separator = input.rfind('@').filter(|index| *index > 0);
    let (name, requested) = match version_separator {
        Some(index) => {
            let (name, requested_with_at) = input.split_at(index);
            let requested = requested_with_at.trim_start_matches('@');
            if requested.is_empty() {
                return Err(NodgetError::NpmResolution(format!(
                    "package spec `{input}` has an empty version"
                )));
            }
            (name, Some(requested.to_string()))
        }
        None => (input, None),
    };

    if name.is_empty() {
        return Err(NodgetError::NpmResolution(format!(
            "package spec `{input}` has an empty name"
        )));
    }

    if name.starts_with('-') {
        return Err(NodgetError::NpmResolution(
            "package names cannot start with `-`".to_string(),
        ));
    }

    if name.starts_with('@') {
        let Some((scope, package)) = name.split_once('/') else {
            return Err(NodgetError::NpmResolution(format!(
                "scoped package spec `{input}` must look like @scope/name"
            )));
        };
        if scope.len() <= 1 || package.is_empty() {
            return Err(NodgetError::NpmResolution(format!(
                "scoped package spec `{input}` must look like @scope/name"
            )));
        }
    }

    if integrity.is_some()
        && !requested
            .as_deref()
            .is_some_and(resolve::looks_like_exact_version)
    {
        return Err(NodgetError::NpmResolution(format!(
            "package spec `{input}` has an integrity pin, which needs an exact version like `name@1.2.3#sha512-...`"
        )));
    }

    Ok(PackageSpec::Registry {
        name: name.to_string(),
        requested,
        integrity,
    })
}

fn validate_sha512_pin(pin: &str) -> Result<()> {
    if !pin.starts_with("sha512-") {
        return Err(NodgetError::NpmResolution(format!(
            "package pin `#{pin}` must be a sha512 integrity like `#sha512-...`"
        )));
    }
    artifact::integrity_sha512_hex(pin)?;
    Ok(())
}

fn parse_tarball_spec(input: &str) -> Result<PackageSpec> {
    let (url, integrity) = match input.rsplit_once('#') {
        Some((url, fragment)) => (url, Some(fragment)),
        None => (input, None),
    };

    let parsed = reqwest::Url::parse(url).map_err(|error| {
        NodgetError::NpmResolution(format!("tarball URL `{url}` is invalid: {error}"))
    })?;
    if parsed.scheme() != "https" {
        return Err(NodgetError::NpmResolution(format!(
            "tarball URL `{url}` must use https"
        )));
    }

    if let Some(integrity) = integrity {
        validate_sha512_pin(integrity)?;
    }

    Ok(PackageSpec::Tarball {
        url: url.to_string(),
        integrity: integrity.map(str::to_string),
    })
}

fn package_specs_for_request(request: &PackageRunRequest) -> Result<Vec<PackageSpec>> {
    if request.target.trim().is_empty() {
        return Err(NodgetError::NpmResolution(
            "missing package or command target".to_string(),
        ));
    }

    if request.packages.is_empty() {
        return Ok(vec![parse_package_spec(&request.target)?]);
    }

    request
        .packages
        .iter()
        .map(|package| parse_package_spec(package))
        .collect()
}

fn command_name_for_request(
    request: &PackageRunRequest,
    resolved: &[ResolvedPackage],
) -> Result<String> {
    if !request.packages.is_empty() {
        // npm runs a name none of these packages provide from PATH or the
        // caller's node_modules/.bin, which the preflight never covered
        if !resolved
            .iter()
            .any(|package| bin_names(&package.version).contains(&request.target))
        {
            return Err(NodgetError::NpmResolution(format!(
                "none of the requested packages provides a bin named `{}`",
                request.target
            )));
        }
        return Ok(request.target.clone());
    }

    infer_bin_name(&resolved[0].version, None)
}

fn validate_command_name(name: &str) -> Result<()> {
    // npm links `tools/demo` as `demo`, so the raw key would run from the cwd
    if name.is_empty()
        || name.starts_with('-')
        || name
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\' | ':'))
    {
        return Err(NodgetError::NpmResolution(
            "package binary names cannot be empty, start with `-`, or contain `/`, `\\`, `:` or control characters"
                .to_string(),
        ));
    }

    Ok(())
}

fn print_preflight(
    resolved: &[ResolvedPackage],
    backend: PackageBackend,
    paths: &CachePaths,
    command_name: &str,
    request: &PackageRunRequest,
    warnings: &[Warning],
) {
    eprintln!("Nodget package preflight");
    eprintln!("Backend: {}", backend_name(backend));
    eprintln!(
        "Cache: {}",
        terminal_safe(&paths.root().display().to_string())
    );
    eprintln!("Command: {}", terminal_safe(command_name));
    for package in resolved {
        eprintln!(
            "Package: {}@{}",
            terminal_safe(&package.version.name),
            terminal_safe(&package.version.version)
        );
        eprintln!("Resolution cache: {}", package.cache_status.summary());
        if let Some(description) = &package.version.description {
            eprintln!("Description: {}", terminal_safe(description));
        }
        let compatibility = &package.compatibility;
        eprintln!(
            "Compatibility: {} ({})",
            compatibility.status.label(),
            terminal_safe(&compatibility.summary)
        );
        if let Some(homepage) = metadata_text(package.version.homepage.as_ref()) {
            eprintln!("Homepage: {}", terminal_safe(&homepage));
        }
        if let Some(license) = metadata_text(package.version.license.as_ref()) {
            eprintln!("License: {}", terminal_safe(&license));
        }
        let platforms = platform_constraints(&package.version);
        if !platforms.is_empty() {
            eprintln!(
                "Platform constraints: {}",
                terminal_safe(&platforms.join("; "))
            );
        }
        let requirements = engine_requirements(&package.version);
        if !requirements.is_empty() {
            eprintln!(
                "Runtime requirements: {}",
                terminal_safe(&requirements.join(", "))
            );
        }
        if let Some(integrity) = &package.version.dist.integrity {
            eprintln!("Integrity: {}", terminal_safe(integrity));
        }
        if let Some(shasum) = &package.version.dist.shasum {
            eprintln!("SHA1: {}", terminal_safe(shasum));
        }
        if let Some(tarball) = &package.version.dist.tarball {
            eprintln!("Tarball: {}", terminal_safe(tarball));
        }
        if let Some(path) = &package.local_tarball {
            eprintln!(
                "Runs: verified copy {}",
                terminal_safe(&path.display().to_string())
            );
        }
        if let Some(file_count) = package.version.dist.file_count {
            eprintln!("Files: {file_count}");
        }
        if let Some(unpacked_size) = package.version.dist.unpacked_size {
            eprintln!("Unpacked: {} KB", unpacked_size / 1024);
        }
        if let Some(dependencies) = &package.version.dependencies {
            eprintln!("Dependencies: {}", dependencies.len());
        }
        if let Some(BinField::Path(path)) = &package.version.bin {
            eprintln!(
                "Bin: {} -> {}",
                terminal_safe(unscoped_name(&package.version.name)),
                terminal_safe(path)
            );
        }
        let bins = bin_names(&package.version);
        if bins.len() > 1 {
            eprintln!("Bins: {}", terminal_safe(&bins.join(", ")));
        }
    }

    eprintln!(
        "Install scripts: {}",
        match (request.allow_scripts, backend) {
            (false, _) => "skipped for these packages and all their dependencies",
            (true, PackageBackend::Pnpm) => {
                "allowed for these packages, skipped for their dependencies"
            }
            (true, _) => "allowed for these packages and their dependencies",
        }
    );
    preflight::print(warnings);
}

#[cfg(test)]
mod tests;
