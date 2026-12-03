use crate::{
    artifact,
    cache::CachePaths,
    catalog::Compatibility,
    display::terminal_safe,
    error::{GitxError, Result},
    preflight::{self, Warning},
    prompt, report,
};

mod backend;
mod policy;
mod registry;
mod resolve;
mod version_cache;

pub(crate) use registry::search_registry_at;
pub(crate) use resolve::looks_like_exact_version;
pub(crate) use version_cache::search_cached;

use backend::{backend_name, choose_backend, run_with_npm, run_with_pnpm};
use policy::{
    has_deny_scan_findings, incompatible_package_names, lifecycle_script_packages,
    metadata_warnings, package_warnings,
};
use registry::BinField;
use resolve::{
    ResolvedPackage, bin_names, engine_requirements, infer_bin_name, metadata_text,
    platform_constraints, resolve_package, unscoped_name,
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
    pub yes: bool,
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

/// A package candidate available from the public registry or GitX's local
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
        return Err(GitxError::Message(format!(
            "refusing to run package(s) that exclude this host: {}",
            incompatible_packages.join(", ")
        )));
    }
    if has_deny_findings && !request.allow_dangerous_scripts {
        return Err(GitxError::Message(
            "scanner produced deny-level findings; review the preflight and rerun with --allow-scripts --allow-dangerous-scripts to override"
                .to_string(),
        ));
    }
    let lifecycle_packages = lifecycle_script_packages(&resolved);
    if !request.allow_scripts && !lifecycle_packages.is_empty() {
        return Err(GitxError::Message(format!(
            "refusing to run {} without its install scripts; read them in the preflight and rerun with --allow-scripts to run them",
            terminal_safe(&lifecycle_packages.join(", "))
        )));
    }
    prompt::confirm_if_needed(&warnings, request.yes, prompt::ConfirmAction::Run)?;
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

/// Resolved package facts for inspect and install flows that need
/// metadata without executing anything.
#[derive(Debug, Clone)]
pub struct PackageInspection {
    pub package: String,
    pub version: String,
    pub bin: Option<String>,
    pub bins: Vec<String>,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub platforms: Vec<String>,
    pub requirements: Vec<String>,
    pub compatibility: Compatibility,
    pub integrity: Option<String>,
    /// spec that reproduces exactly this resolution, without the `npm:` prefix
    pub pinned: String,
    pub has_deny_findings: bool,
    pub warnings: Vec<Warning>,
}

pub fn inspect_package_spec(input: &str) -> Result<PackageInspection> {
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;

    let spec = parse_package_spec(input)?;
    let resolved = resolve_package(&paths, &spec)?;
    let bin = infer_bin_name(&resolved.version, None).ok();
    let bins = bin_names(&resolved.version);
    let resolved_packages = std::slice::from_ref(&resolved);
    let warnings = metadata_warnings(resolved_packages, false);
    let has_deny_findings = has_deny_scan_findings(resolved_packages);

    Ok(PackageInspection {
        package: resolved.version.name.clone(),
        version: resolved.version.version.clone(),
        bin,
        bins,
        description: resolved.version.description.clone(),
        homepage: metadata_text(resolved.version.homepage.as_ref()),
        license: metadata_text(resolved.version.license.as_ref()),
        platforms: platform_constraints(&resolved.version),
        requirements: engine_requirements(&resolved.version),
        compatibility: resolved.compatibility.clone(),
        integrity: resolved.version.dist.integrity.clone(),
        pinned: resolved.pinned_spec(),
        has_deny_findings,
        warnings,
    })
}

pub fn parse_package_spec(input: &str) -> Result<PackageSpec> {
    let input = input.strip_prefix("npm:").unwrap_or(input);

    if input.is_empty() || input.chars().any(char::is_control) {
        return Err(GitxError::NpmResolution(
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
                return Err(GitxError::NpmResolution(format!(
                    "package spec `{input}` has an empty version"
                )));
            }
            (name, Some(requested.to_string()))
        }
        None => (input, None),
    };

    if name.is_empty() {
        return Err(GitxError::NpmResolution(format!(
            "package spec `{input}` has an empty name"
        )));
    }

    if name.starts_with('-') {
        return Err(GitxError::NpmResolution(
            "package names cannot start with `-`".to_string(),
        ));
    }

    if name.starts_with('@') {
        let Some((scope, package)) = name.split_once('/') else {
            return Err(GitxError::NpmResolution(format!(
                "scoped package spec `{input}` must look like @scope/name"
            )));
        };
        if scope.len() <= 1 || package.is_empty() {
            return Err(GitxError::NpmResolution(format!(
                "scoped package spec `{input}` must look like @scope/name"
            )));
        }
    }

    if integrity.is_some()
        && !requested
            .as_deref()
            .is_some_and(resolve::looks_like_exact_version)
    {
        return Err(GitxError::NpmResolution(format!(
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
        return Err(GitxError::NpmResolution(format!(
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
        GitxError::NpmResolution(format!("tarball URL `{url}` is invalid: {error}"))
    })?;
    if parsed.scheme() != "https" {
        return Err(GitxError::NpmResolution(format!(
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
        return Err(GitxError::NpmResolution(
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
            return Err(GitxError::NpmResolution(format!(
                "none of the requested packages provides a bin named `{}`",
                request.target
            )));
        }
        return Ok(request.target.clone());
    }

    infer_bin_name(&resolved[0].version, None)
}

fn validate_command_name(name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
        return Err(GitxError::NpmResolution(
            "package binary names cannot be empty, start with `-`, or contain control characters"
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
    eprintln!("GitX package preflight");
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
mod tests {
    use std::{collections::HashMap, fs};

    use super::policy::lifecycle_scripts;
    use super::registry::{BinField, PackageDist, PackageVersion};
    use super::resolve::{looks_like_exact_version, package_compatibility};
    use super::version_cache::{PackageVersionCache, read_version_cache, write_version_cache};
    use super::{PackageSpec, parse_package_spec, validate_command_name};
    use crate::{
        cache::CachePaths,
        catalog::{CompatibilityStatus, HostPlatform},
    };

    #[test]
    fn parses_unscoped_package_spec() {
        assert_eq!(
            parse_package_spec("prettier@3.6.2").unwrap(),
            PackageSpec::Registry {
                name: "prettier".to_string(),
                requested: Some("3.6.2".to_string()),
                integrity: None
            }
        );
    }

    #[test]
    fn parses_scoped_package_spec() {
        assert_eq!(
            parse_package_spec("@eslint/js@9.30.0").unwrap(),
            PackageSpec::Registry {
                name: "@eslint/js".to_string(),
                requested: Some("9.30.0".to_string()),
                integrity: None
            }
        );
    }

    #[test]
    fn parses_scoped_package_without_version() {
        assert_eq!(
            parse_package_spec("@eslint/js").unwrap(),
            PackageSpec::Registry {
                name: "@eslint/js".to_string(),
                requested: None,
                integrity: None
            }
        );
    }

    #[test]
    fn parses_https_tarball_specs_with_optional_sha512_pin() {
        let url = "https://example.com/@scope/tool-1.0.0.tgz";
        assert_eq!(
            parse_package_spec(url).unwrap(),
            PackageSpec::Tarball {
                url: url.to_string(),
                integrity: None
            }
        );

        let pin = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
        assert_eq!(
            parse_package_spec(&format!("npm:{url}#{pin}")).unwrap(),
            PackageSpec::Tarball {
                url: url.to_string(),
                integrity: Some(pin.to_string())
            }
        );

        for input in [
            "http://example.com/tool-1.0.0.tgz",
            "https://example.com/tool-1.0.0.tgz#v1.0.0",
            "https://example.com/tool-1.0.0.tgz#sha512-short",
        ] {
            assert!(parse_package_spec(input).is_err(), "{input}");
        }
    }

    #[test]
    fn parses_registry_specs_with_sha512_pin_on_exact_versions_only() {
        let pin = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
        assert_eq!(
            parse_package_spec(&format!("npm:@scope/tool@1.2.3#{pin}")).unwrap(),
            PackageSpec::Registry {
                name: "@scope/tool".to_string(),
                requested: Some("1.2.3".to_string()),
                integrity: Some(pin.to_string())
            }
        );

        for input in [
            format!("tool#{pin}"),
            format!("tool@latest#{pin}"),
            "tool@1.2.3#sha1-abc".to_string(),
            "tool@1.2.3#".to_string(),
        ] {
            assert!(parse_package_spec(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn recognizes_semver_exact_versions() {
        assert!(looks_like_exact_version("1.2.3"));
        assert!(looks_like_exact_version("1.2.3-alpha.1"));
        assert!(looks_like_exact_version("1.2.3+build.4"));
        assert!(!looks_like_exact_version("latest"));
        assert!(!looks_like_exact_version("1"));
        assert!(!looks_like_exact_version("^1.2.3"));
    }

    #[test]
    fn rejects_option_like_package_and_binary_names() {
        assert!(parse_package_spec("--help@1.0.0").is_err());
        assert!(validate_command_name("--help").is_err());
        assert!(validate_command_name("demo").is_ok());
    }

    #[test]
    fn decodes_adversarial_metadata_shapes_without_failing() {
        let body = r#"{
            "dist-tags": { "latest": "1.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "weird",
                    "version": "1.0.0",
                    "description": 42,
                    "homepage": null,
                    "license": null,
                    "bin": false,
                    "os": "linux",
                    "cpu": ["x64", 7],
                    "engines": ["node >=0.4"],
                    "keywords": "one, two",
                    "scripts": { "postinstall": "node setup.js", "test": ["not", "a", "string"] },
                    "dependencies": ["lodash"],
                    "optionalDependencies": { "fsevents": 1 },
                    "peerDependencies": "react",
                    "dist": {
                        "tarball": "https://example.com/weird-1.0.0.tgz",
                        "integrity": null,
                        "shasum": null,
                        "fileCount": null,
                        "unpackedSize": null
                    }
                },
                "2.0.0": {
                    "name": "weird",
                    "version": "2.0.0",
                    "description": "fine",
                    "bin": null,
                    "os": null,
                    "cpu": null,
                    "engines": {"node": ">=18"},
                    "keywords": ["ok", true],
                    "scripts": null,
                    "dependencies": null,
                    "optionalDependencies": null,
                    "peerDependencies": null,
                    "dist": {
                        "tarball": "https://example.com/weird-2.0.0.tgz",
                        "integrity": null,
                        "shasum": null,
                        "fileCount": null,
                        "unpackedSize": null
                    }
                }
            }
        }"#;

        let versions = decode_versions(body);
        let removed_bin = versions.get("1.0.0").unwrap();
        // `bin: false` means "no binaries", not "undecodable metadata"
        assert!(super::bin_names(removed_bin).is_empty());
        // odd shapes in old versions (lodash, qs, jsdom) keep what is usable
        let scripts = removed_bin.scripts.as_ref().unwrap();
        assert_eq!(
            scripts.get("postinstall").map(String::as_str),
            Some("node setup.js")
        );
        assert!(!scripts.contains_key("test"));
        assert!(super::engine_requirements(removed_bin).is_empty());
        // a bare-string `os` still expresses a constraint; junk array entries
        // are dropped while valid ones are kept
        assert_eq!(
            super::platform_constraints(removed_bin),
            vec!["OS: linux".to_string(), "CPU: x64".to_string()]
        );
        let normal = versions.get("2.0.0").unwrap();
        assert_eq!(super::engine_requirements(normal), vec!["node >=18"]);
    }

    #[test]
    fn decodes_metadata_with_non_string_engine_values() {
        // ccusage-style metadata publishes a structured `runtime` entry inside
        // `engines`; decoding must not fail on it.
        let body = r#"{
            "dist-tags": { "latest": "18.0.6" },
            "versions": {
                "18.0.6": {
                    "name": "ccusage",
                    "version": "18.0.6",
                    "description": "usage tool",
                    "homepage": null,
                    "license": "MIT",
                    "bin": { "ccusage": "dist/index.js" },
                    "os": null,
                    "cpu": null,
                    "engines": {
                        "node": ">=20.19.4",
                        "runtime": [
                            { "name": "node", "onFail": "download", "version": "^24.11.0" }
                        ]
                    },
                    "keywords": null,
                    "scripts": null,
                    "dependencies": null,
                    "optionalDependencies": null,
                    "peerDependencies": null,
                    "dist": {
                        "tarball": "https://example.com/ccusage-18.0.6.tgz",
                        "integrity": "sha512-abc",
                        "shasum": "abc",
                        "fileCount": 10,
                        "unpackedSize": 1024
                    }
                }
            }
        }"#;

        let versions = decode_versions(body);
        let version = versions.get("18.0.6").unwrap();
        assert_eq!(
            super::engine_requirements(version),
            vec!["node >=20.19.4".to_string()]
        );
    }

    #[test]
    fn respects_positive_and_negative_npm_platform_constraints() {
        let host = HostPlatform {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            distribution: Some("arch".to_string()),
        };
        let mut version = package_version_for_test();
        version.os = Some(vec!["linux".to_string()]);
        version.cpu = Some(vec!["x64".to_string()]);
        assert_eq!(
            package_compatibility(&version, &host).status,
            CompatibilityStatus::Compatible
        );

        version.os = Some(vec!["!linux".to_string()]);
        assert_eq!(
            package_compatibility(&version, &host).status,
            CompatibilityStatus::Incompatible
        );
    }

    #[test]
    fn prepare_script_is_not_registry_install_lifecycle() {
        let mut version = package_version_for_test();
        version.scripts = Some(HashMap::from([(
            "prepare".to_string(),
            "rollup -c".to_string(),
        )]));

        assert!(lifecycle_scripts(&version).is_none());

        version
            .scripts
            .as_mut()
            .unwrap()
            .insert("postinstall".to_string(), "node install.js".to_string());

        assert_eq!(lifecycle_scripts(&version), Some(vec!["postinstall"]));
    }

    #[test]
    fn reads_cached_exact_version() {
        let tempdir = tempfile::tempdir().unwrap();
        let paths = CachePaths::from_root_for_tests(tempdir.path());
        let version = package_version_for_test();

        write_version_cache(&paths, &version).unwrap();

        let cached = read_version_cache(&paths, "demo", "1.2.3")
            .unwrap()
            .unwrap();

        assert_eq!(cached.name, "demo");
        assert_eq!(cached.version, "1.2.3");
    }

    #[test]
    fn discards_corrupt_or_mismatched_exact_version_cache_entries() {
        let tempdir = tempfile::tempdir().unwrap();
        let paths = CachePaths::from_root_for_tests(tempdir.path());
        let path = paths.package_version_path("demo", "1.2.3");
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        fs::write(&path, "not json").unwrap();
        assert!(
            read_version_cache(&paths, "demo", "1.2.3")
                .unwrap()
                .is_none()
        );
        assert!(!path.exists());

        fs::create_dir(&path).unwrap();
        assert!(
            read_version_cache(&paths, "demo", "1.2.3")
                .unwrap()
                .is_none()
        );
        assert!(!path.exists());

        let mut metadata = package_version_for_test();
        metadata.name = "other".to_string();
        let mismatched = PackageVersionCache {
            schema: super::version_cache::VERSION_CACHE_SCHEMA,
            package: "demo".to_string(),
            version: "1.2.3".to_string(),
            cached_at: 0,
            registry: None,
            metadata,
        };
        fs::write(&path, serde_json::to_vec(&mismatched).unwrap()).unwrap();

        assert!(
            read_version_cache(&paths, "demo", "1.2.3")
                .unwrap()
                .is_none()
        );
        assert!(!path.exists());
    }

    fn decode_versions(packument: &str) -> std::collections::BTreeMap<String, PackageVersion> {
        let packument: serde_json::Value = serde_json::from_str(packument).unwrap();
        serde_json::from_value(packument["versions"].clone()).unwrap()
    }

    fn package_version_for_test() -> PackageVersion {
        PackageVersion {
            name: "demo".to_string(),
            version: "1.2.3".to_string(),
            description: None,
            homepage: None,
            license: None,
            bin: Some(BinField::Path("cli.js".to_string())),
            os: None,
            cpu: None,
            engines: None,
            keywords: None,
            scripts: None,
            has_install_script: None,
            gypfile: None,
            dependencies: None,
            optional_dependencies: None,
            peer_dependencies: None,
            dist: PackageDist {
                tarball: None,
                integrity: Some("sha512-demo".to_string()),
                shasum: None,
                file_count: None,
                unpacked_size: None,
            },
        }
    }
}
