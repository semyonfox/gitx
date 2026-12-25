use crate::catalog::{Compatibility, CompatibilityStatus, HostPlatform};

use super::registry::PackageVersion;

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

fn matches_npm_constraint(values: Option<&[String]>, host_value: &str) -> bool {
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

fn npm_os(os: &str) -> &str {
    match os {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn npm_cpu(arch: &str) -> &str {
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
