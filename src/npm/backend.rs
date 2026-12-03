use std::{
    ffi::OsString,
    process::{Command, Stdio},
};

use crate::{
    cache::CachePaths,
    error::{GitxError, Result},
    report, toolchain,
};

use super::registry::resolution_registry;
use super::resolve::ResolvedPackage;
use super::{PackageBackend, PackageRunRequest};

impl PackageBackend {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Auto => "the automatic backend selector",
            Self::Bun => "bunx",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
        }
    }
}

pub(super) fn choose_backend(request: &PackageRunRequest) -> Result<PackageBackend> {
    let requested = request.backend;
    let candidates: &[(&str, PackageBackend)] = match requested {
        PackageBackend::Auto if request.packages.len() <= 1 && request.allow_scripts => &[
            ("npm", PackageBackend::Npm),
            ("bunx", PackageBackend::Bun),
            ("pnpm", PackageBackend::Pnpm),
        ],
        PackageBackend::Auto => &[("npm", PackageBackend::Npm), ("pnpm", PackageBackend::Pnpm)],
        PackageBackend::Npm => &[("npm", PackageBackend::Npm)],
        PackageBackend::Bun => &[("bunx", PackageBackend::Bun)],
        PackageBackend::Pnpm => &[("pnpm", PackageBackend::Pnpm)],
    };

    for (tool, backend) in candidates {
        if toolchain::exists_on_path(tool) {
            return Ok(*backend);
        }
    }

    let names = candidates
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ");
    Err(GitxError::MissingToolchain(names))
}

pub(super) fn run_with_npm(
    paths: &CachePaths,
    resolved: &[ResolvedPackage],
    command_name: &str,
    request: &PackageRunRequest,
) -> Result<()> {
    // npm loads `.npmrc` and `node_modules` from the project it starts in, so
    // a checked-in project could redirect the registry, approve install
    // scripts, inject `node-options` or `script-shell`, or plant a different
    // package under the same name. An empty `--prefix` stops npm reading
    // either while the tool still runs in the caller's directory.
    let prefix = tempfile::Builder::new()
        .prefix("gitx-npm-prefix-")
        .tempdir()
        .map_err(|source| GitxError::Io {
            context: "creating an empty npm prefix".to_string(),
            source,
        })?;
    let mut prefix_arg = OsString::from("--prefix=");
    prefix_arg.push(prefix.path());

    if !request.allow_scripts && !npm_supports_strict_allow_scripts(&prefix_arg) {
        return Err(GitxError::NpmResolution(
            "this npm does not support --strict-allow-scripts, so it would run install scripts GitX was asked to block; upgrade npm, use --backend pnpm, or pass --allow-scripts"
                .to_string(),
        ));
    }

    // pin what npm downloads to the registry GitX inspected, including any
    // scoped registry the user config sets for these packages
    let registry = format!("{}/", resolution_registry()?);
    let mut command = Command::new("npm");
    command
        .arg("exec")
        .arg("--yes")
        .arg(&prefix_arg)
        .arg(format!("--registry={registry}"));
    let mut scopes: Vec<&str> = resolved
        .iter()
        .filter_map(|package| package.version.name.split_once('/'))
        .map(|(scope, _)| scope)
        .filter(|scope| scope.starts_with('@'))
        .collect();
    scopes.sort_unstable();
    scopes.dedup();
    for scope in scopes {
        command.arg(format!("--{scope}:registry={registry}"));
    }
    if request.allow_scripts {
        command.arg("--dangerously-allow-all-scripts");
    } else {
        // a user config could still switch the bypass on
        command
            .arg("--strict-allow-scripts")
            .arg("--dangerously-allow-all-scripts=false");
    }
    for package in resolved {
        command.arg(format!(
            "--package={}@{}",
            package.version.name, package.version.version
        ));
    }
    command.arg("--").arg(command_name).args(&request.args);
    command.env("npm_config_cache", paths.npm_backend_cache_dir());
    report::detail(format!(
        "npm argv: {:?}",
        command.get_args().collect::<Vec<_>>()
    ));
    run_command(command, "npm exec")
}

/// npm before 11 ignores an unknown `--strict-allow-scripts` and runs every
/// install script, so ask npm whether it knows the setting at all.
pub(super) fn npm_supports_strict_allow_scripts(prefix_arg: &OsString) -> bool {
    Command::new("npm")
        .args(["config", "get", "strict-allow-scripts"])
        .arg(prefix_arg)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| String::from_utf8_lossy(&output.stdout).trim() != "undefined")
}

pub(super) fn run_with_bun(
    paths: &CachePaths,
    resolved: &[ResolvedPackage],
    command_name: &str,
    request: &PackageRunRequest,
) -> Result<()> {
    if !request.allow_scripts {
        return Err(GitxError::NpmResolution(
            "bunx cannot guarantee lifecycle-script blocking for a one-shot install; use --backend npm or explicitly pass --allow-scripts"
                .to_string(),
        ));
    }

    if request.packages.len() > 1 {
        return Err(GitxError::NpmResolution(
            "bun backend currently supports one package at a time".to_string(),
        ));
    }

    let mut command = Command::new("bunx");
    command.env("BUN_INSTALL_CACHE_DIR", paths.npm_backend_cache_dir());

    if request.packages.is_empty() {
        let package = &resolved[0].version;
        command.arg(format!("{}@{}", package.name, package.version));
    } else {
        command
            .arg("--package")
            .arg(format!(
                "{}@{}",
                resolved[0].version.name, resolved[0].version.version
            ))
            .arg(command_name);
    }

    command.args(&request.args);
    run_command(command, "bunx")
}

pub(super) fn run_with_pnpm(
    paths: &CachePaths,
    resolved: &[ResolvedPackage],
    command_name: &str,
    request: &PackageRunRequest,
) -> Result<()> {
    let mut command = Command::new("pnpm");
    if !request.allow_scripts {
        command.arg("--config.ignore-scripts=true");
    }
    command.arg("dlx");
    let backend_cache = paths.npm_backend_cache_dir();
    command.env("pnpm_config_cache_dir", &backend_cache);
    command.env("pnpm_config_store_dir", backend_cache.join("pnpm-store"));
    if request.allow_scripts {
        for package in resolved {
            command.arg("--allow-build").arg(&package.version.name);
        }
    }

    if request.packages.is_empty() {
        let package = &resolved[0].version;
        command.arg(format!("{}@{}", package.name, package.version));
    } else {
        for package in resolved {
            command.arg("--package").arg(format!(
                "{}@{}",
                package.version.name, package.version.version
            ));
        }
        command.arg(command_name);
    }

    command.args(&request.args);
    run_command(command, "pnpm dlx")
}

pub(super) fn run_command(mut command: Command, display_name: &str) -> Result<()> {
    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|source| GitxError::Io {
            context: format!("running {display_name}"),
            source,
        })?;

    if status.success() {
        Ok(())
    } else {
        Err(GitxError::ToolExit {
            command: display_name.to_string(),
            code: status.code().unwrap_or(1),
        })
    }
}

pub(super) fn backend_name(backend: PackageBackend) -> &'static str {
    match backend {
        PackageBackend::Auto => "auto",
        PackageBackend::Bun => "bun",
        PackageBackend::Npm => "npm",
        PackageBackend::Pnpm => "pnpm",
    }
}
