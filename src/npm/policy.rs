use std::collections::HashMap;

use crate::{
    catalog::CompatibilityStatus,
    preflight::{self, Severity, Warning},
    scanner::{self, NpmPackageScanInput},
};

use super::registry::PackageVersion;
use super::resolve::ResolvedPackage;
use super::{PackageBackend, PackageSpec};

pub(super) fn incompatible_package_names(resolved: &[ResolvedPackage]) -> Vec<String> {
    resolved
        .iter()
        .filter(|package| package.compatibility.status == CompatibilityStatus::Incompatible)
        .map(|package| format!("{}@{}", package.version.name, package.version.version))
        .collect()
}

pub(super) fn package_warnings(
    resolved: &[ResolvedPackage],
    backend: PackageBackend,
    allow_scripts: bool,
    allow_dangerous_scripts: bool,
) -> Vec<Warning> {
    let mut warnings = metadata_warnings(resolved, allow_dangerous_scripts);
    let lifecycle_packages = lifecycle_script_packages(resolved);

    if allow_scripts {
        warnings.push(Warning::caution(
            "Install lifecycle scripts are explicitly allowed for this run.",
        ));
    } else if !lifecycle_packages.is_empty() && backend == PackageBackend::Npm {
        warnings.push(Warning::caution(
            "npm strict script policy will refuse unapproved install lifecycle scripts.",
        ));
    } else if !lifecycle_packages.is_empty() && backend == PackageBackend::Pnpm {
        warnings.push(Warning::caution(
            "pnpm install lifecycle scripts will be disabled for this run.",
        ));
    }

    if allow_dangerous_scripts {
        warnings.push(Warning::caution(
            "Deny-level lifecycle-script findings are explicitly overridden.",
        ));
    }

    preflight::normalize(&mut warnings);
    warnings
}

pub(super) fn metadata_warnings(
    resolved: &[ResolvedPackage],
    deny_overridden: bool,
) -> Vec<Warning> {
    let mut warnings = Vec::new();

    for package in resolved {
        if package.requested_was_mutable {
            warnings.push(Warning::caution(match &package.spec {
                PackageSpec::Registry { name, requested } => format!(
                    "`{name}@{}` resolved through a mutable dist-tag; exact version is {}",
                    requested.as_deref().unwrap_or("latest"),
                    package.version.version
                ),
                PackageSpec::Tarball { url, .. } => format!(
                    "tarball `{url}` is not pinned and could change; pin it as `{}`",
                    package.pinned_spec()
                ),
            }));
        }
        if package.compatibility.status == CompatibilityStatus::Incompatible {
            warnings.push(Warning::new(
                Severity::Deny,
                format!(
                    "`{}@{}` is incompatible with this host: {}",
                    package.version.name, package.version.version, package.compatibility.summary
                ),
            ));
        }

        warnings.extend(package.scan.warnings(deny_overridden));
    }

    preflight::normalize(&mut warnings);
    warnings
}

pub(super) fn has_deny_scan_findings(resolved: &[ResolvedPackage]) -> bool {
    resolved
        .iter()
        .any(|package| package.scan.has_deny_findings())
}

pub(super) fn scan_package_metadata(version: &PackageVersion) -> scanner::ScanReport {
    let mut input = NpmPackageScanInput::new(&version.name, &version.version);
    input.integrity = version.dist.integrity.clone();
    input.scripts = version
        .scripts
        .clone()
        .unwrap_or_default()
        .into_iter()
        .collect();
    input.has_install_script = version.has_install_script == Some(true);
    input.gypfile = version.gypfile == Some(true);
    input.dependency_count = version
        .dependencies
        .as_ref()
        .map(HashMap::len)
        .unwrap_or_default();
    input.optional_dependency_count = version
        .optional_dependencies
        .as_ref()
        .map(HashMap::len)
        .unwrap_or_default();
    input.peer_dependency_count = version
        .peer_dependencies
        .as_ref()
        .map(HashMap::len)
        .unwrap_or_default();

    scanner::scan_npm_package(&input)
}

pub(super) fn lifecycle_script_packages(resolved: &[ResolvedPackage]) -> Vec<&str> {
    resolved
        .iter()
        .filter(|package| {
            lifecycle_scripts(&package.version).is_some()
                || package.version.has_install_script == Some(true)
                || package.version.gypfile == Some(true)
        })
        .map(|package| package.version.name.as_str())
        .collect()
}

pub(super) fn lifecycle_scripts(version: &PackageVersion) -> Option<Vec<&'static str>> {
    let scripts = version.scripts.as_ref()?;
    let lifecycle_scripts: Vec<_> = ["preinstall", "install", "postinstall"]
        .into_iter()
        .filter(|script| scripts.contains_key(*script))
        .collect();

    if lifecycle_scripts.is_empty() {
        None
    } else {
        Some(lifecycle_scripts)
    }
}
