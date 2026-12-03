use std::collections::HashMap;

use crate::{
    catalog::CompatibilityStatus,
    preflight::{self, Severity, Warning},
    scanner::{self, NpmPackageScanInput},
};

use super::PackageSpec;
use super::registry::PackageVersion;
use super::resolve::ResolvedPackage;

pub(super) fn incompatible_package_names(resolved: &[ResolvedPackage]) -> Vec<String> {
    resolved
        .iter()
        .filter(|package| package.compatibility.status == CompatibilityStatus::Incompatible)
        .map(|package| format!("{}@{}", package.version.name, package.version.version))
        .collect()
}

pub(super) fn package_warnings(
    resolved: &[ResolvedPackage],
    allow_scripts: bool,
    allow_dangerous_scripts: bool,
) -> Vec<Warning> {
    let mut warnings = metadata_warnings(resolved, allow_dangerous_scripts);

    if allow_scripts {
        warnings.push(Warning::caution(
            "Install lifecycle scripts are explicitly allowed for this run.",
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
                PackageSpec::Registry {
                    name, requested, ..
                } => format!(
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

/// Requested packages with their own install step, described for a refusal
/// like `demo@1.0.0 (postinstall)`. The backend skips every install script
/// unless they are allowed, and a tool whose install step never ran is
/// usually broken, so these are refused instead.
pub(super) fn lifecycle_script_packages(resolved: &[ResolvedPackage]) -> Vec<String> {
    resolved
        .iter()
        .filter_map(|package| {
            let version = &package.version;
            let what = match lifecycle_scripts(version) {
                Some(scripts) => scripts.join(", "),
                None if version.gypfile == Some(true) => "binding.gyp build".to_string(),
                None if version.has_install_script == Some(true) => {
                    "install script reported by the registry".to_string()
                }
                None => return None,
            };
            Some(format!("{}@{} ({what})", version.name, version.version))
        })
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
