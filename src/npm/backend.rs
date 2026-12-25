use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use sha2::{Digest, Sha256};

use crate::{
    cache::{CachePaths, hex_encode},
    display::terminal_safe,
    error::{NodgetError, Result},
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
    let candidates: &[(&str, PackageBackend)] = match request.backend {
        PackageBackend::Auto => &[("npm", PackageBackend::Npm), ("pnpm", PackageBackend::Pnpm)],
        PackageBackend::Npm => &[("npm", PackageBackend::Npm)],
        PackageBackend::Pnpm => &[("pnpm", PackageBackend::Pnpm)],
        // bunx reuses `$TMPDIR/bunx-<uid>-<name>@<version>` from any earlier
        // run whatever registry filled it, and `~/.bunfig.toml` scopes beat
        // BUN_CONFIG_REGISTRY, so nothing pins it to the inspected bytes
        PackageBackend::Bun => {
            return Err(NodgetError::NpmResolution(
                "bunx cannot be pinned to the registry Nodget inspected: it reuses earlier `bunx-*` installs in TMPDIR and lets ~/.bunfig.toml scopes override the registry; use --backend npm or --backend pnpm"
                    .to_string(),
            ));
        }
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
    Err(NodgetError::MissingToolchain(names))
}

pub(super) fn run_with_npm(
    paths: &CachePaths,
    resolved: &[ResolvedPackage],
    command_name: &str,
    request: &PackageRunRequest,
) -> Result<()> {
    let cwd = env::current_dir().map_err(|source| NodgetError::Io {
        context: "reading the current directory".to_string(),
        source,
    })?;
    refuse_shadowed_runtimes(&cwd)?;

    // both probes start node, so they overlap. allow-git arrived in npm 11.9.0
    // and an older npm ignores it even when `npm config get` echoes it
    let (has_allow_git, prefix) = thread::scope(|scope| {
        let version =
            (!request.allow_scripts).then(|| scope.spawn(|| npm_version_at_least(&cwd, (11, 9))));
        let prefix = npm_global_prefix(paths);
        let has_allow_git = version.map(|probe| {
            probe
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        (has_allow_git, prefix)
    });
    if let Some(has_allow_git) = has_allow_git
        && !has_allow_git?
    {
        return Err(NodgetError::NpmResolution(
            "npm before 11.9.0 has no --allow-git, so a git dependency could run its prepare script despite --ignore-scripts; upgrade npm or pass --allow-scripts"
                .to_string(),
        ));
    }
    let prefix = prefix?;
    // npm loads `.npmrc` and `node_modules` from the project it starts in, so
    // a checked-in project could redirect the registry, approve install
    // scripts, inject `node-options` or `script-shell`, or plant a different
    // package under the same name. `--prefix` makes the user's own global
    // prefix npm's project instead. That also keeps the real global npmrc and
    // hands the tool an npm_config_prefix that still exists after this run.
    let mut prefix_arg = OsString::from("--prefix=");
    prefix_arg.push(&prefix);

    // pin what npm downloads to the registry Nodget inspected, including any
    // scoped registry the user config sets for these packages
    let registry = format!("{}/", resolution_registry()?);
    let mut command = toolchain::command("npm")?;
    command
        .arg("exec")
        .arg("--yes")
        .arg(&prefix_arg)
        .arg(format!("--registry={registry}"));
    for scope in package_scopes(resolved) {
        command.arg(format!("--{scope}:registry={registry}"));
    }
    // npm counts `prepare` in a local tarball as an install script, so
    // --strict-allow-scripts would refuse ordinary packages. Every npm knows
    // --ignore-scripts, and the flag beats any config that turns scripts on.
    // Nodget has already refused a package whose own install scripts it would
    // skip, so only dependency scripts are dropped here
    if request.allow_scripts {
        command.arg("--dangerously-allow-all-scripts");
    } else {
        // npm runs `prepare` while packing a git dependency, which
        // --ignore-scripts does not cover
        command.arg("--ignore-scripts").arg("--allow-git=none");
    }
    for package in resolved {
        command.arg(format!("--package={}", package.backend_spec()?));
    }
    command.arg("--").arg(command_name).args(&request.args);
    command.env(
        "npm_config_cache",
        backend_cache_dir(paths, &registry, request.allow_scripts),
    );
    report::detail(format!(
        "npm argv: {:?}",
        command.get_args().collect::<Vec<_>>()
    ));
    run_command(command, "npm exec")
}

/// npm and pnpm reuse an unpacked install by package spec without checking
/// which registry it came from or whether its install scripts ran, so each
/// registry and script policy gets its own cache
fn backend_cache_dir(paths: &CachePaths, registry: &str, allow_scripts: bool) -> PathBuf {
    let digest = Sha256::digest(registry.trim_end_matches('/').as_bytes());
    let policy = if allow_scripts {
        "scripts"
    } else {
        "no-scripts"
    };
    paths
        .npm_backend_cache_dir()
        .join("registries")
        .join(format!("{}-{policy}", &hex_encode(&digest)[..16]))
}

/// Names a shebang or the tool's own subprocesses look up on PATH. npm exec
/// puts `node_modules/.bin` of the current directory and of every parent
/// ahead of PATH, so a checked-in `node_modules/.bin/node` would run instead
/// of the real runtime.
const SHADOWABLE_RUNTIMES: &[&str] = &["node", "nodejs", "sh", "bash", "dash", "zsh", "env", "npm"];

fn refuse_shadowed_runtimes(cwd: &Path) -> Result<()> {
    for dir in cwd.ancestors() {
        let bin = dir.join("node_modules").join(".bin");
        for name in SHADOWABLE_RUNTIMES {
            let path = bin.join(name);
            let shadow = if toolchain::is_executable(&path) {
                Some(path)
            } else if cfg!(windows) {
                toolchain::find_in_dirs(name, std::iter::once(&bin))
            } else {
                None
            };
            if let Some(path) = shadow {
                return Err(NodgetError::NpmResolution(format!(
                    "refusing to run npm exec here: {} would replace `{name}` for the tool, because npm puts node_modules/.bin of this directory and every parent first on PATH; run from another directory or remove it",
                    terminal_safe(&path.display().to_string())
                )));
            }
        }
    }
    Ok(())
}

fn npm_query(dir: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = toolchain::command("npm")?
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|source| NodgetError::Io {
            context: "asking npm for its configuration".to_string(),
            source,
        })?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
}

/// asked inside the Nodget cache, so a project `.npmrc` in the caller's
/// directory cannot steer the answer
fn npm_global_prefix(paths: &CachePaths) -> Result<PathBuf> {
    let probe_dir = paths.npm_backend_cache_dir();
    paths.ensure_managed_dir(&probe_dir)?;
    npm_query(&probe_dir, &["config", "get", "prefix"])?
        .map(PathBuf::from)
        .filter(|prefix| prefix.is_absolute())
        .ok_or_else(|| {
            NodgetError::NpmResolution(
                "could not read npm's global prefix with `npm config get prefix`".to_string(),
            )
        })
}

/// asked from the directory npm exec runs in, because a version manager such
/// as Volta picks npm per project. `--global` stops npm loading that
/// project's workspaces, which can fail before it prints the version
fn npm_version_at_least(dir: &Path, (major, minor): (u64, u64)) -> Result<bool> {
    let version = npm_query(dir, &["--version", "--global"])?.unwrap_or_default();
    let mut parts = version.split('.').map(|part| part.parse::<u64>().ok());
    Ok(match (parts.next().flatten(), parts.next().flatten()) {
        (Some(found_major), Some(found_minor)) => (found_major, found_minor) >= (major, minor),
        _ => false,
    })
}

fn package_scopes(resolved: &[ResolvedPackage]) -> Vec<&str> {
    let mut scopes: Vec<&str> = resolved
        .iter()
        .filter_map(|package| package.version.name.split_once('/'))
        .map(|(scope, _)| scope)
        .filter(|scope| scope.starts_with('@'))
        .collect();
    scopes.sort_unstable();
    scopes.dedup();
    scopes
}

pub(super) fn run_with_pnpm(
    paths: &CachePaths,
    resolved: &[ResolvedPackage],
    command_name: &str,
    request: &PackageRunRequest,
) -> Result<()> {
    // pnpm reads `.npmrc` and `pnpm-workspace.yaml` from the project it
    // starts in. `--dir` points it at an empty Nodget-owned directory instead
    // while the tool still runs in the caller's directory, and the registry
    // flags pin every package Nodget inspected.
    let backend_cache = paths.npm_backend_cache_dir();
    let project = backend_cache.join("pnpm-project");
    paths.ensure_managed_dir(&project)?;
    let registry = format!("{}/", resolution_registry()?);
    let mut command = toolchain::command("pnpm")?;
    command
        .arg("--dir")
        .arg(&project)
        .arg(format!("--config.registry={registry}"));
    for scope in package_scopes(resolved) {
        command.arg(format!("--config.{scope}:registry={registry}"));
    }
    if !request.allow_scripts {
        command.arg("--config.ignore-scripts=true");
    }
    command.arg("dlx");
    let cache_dir = backend_cache_dir(paths, &registry, request.allow_scripts);
    command.env("pnpm_config_cache_dir", &cache_dir);
    command.env("pnpm_config_store_dir", backend_cache.join("pnpm-store"));
    if request.allow_scripts {
        for package in resolved {
            command.arg("--allow-build").arg(&package.version.name);
            if let Some(id) = package.local_tarball.as_deref().and_then(|tarball| {
                pnpm_tarball_build_id(&package.version.name, &cache_dir, tarball)
            }) {
                command.arg("--allow-build").arg(id);
            }
        }
    }

    if request.packages.is_empty() {
        command.arg(resolved[0].backend_spec()?);
    } else {
        for package in resolved {
            command.arg("--package").arg(package.backend_spec()?);
        }
        command.arg(command_name);
    }

    command.args(&request.args);
    report::detail(format!(
        "pnpm argv: {:?}",
        command.get_args().collect::<Vec<_>>()
    ));
    run_command(command, "pnpm dlx")
}

/// pnpm 12 matches `--allow-build` against the install id, and for a local
/// tarball that is `name@file:` plus the path from its dlx install dir,
/// `<cache dir>/dlx/<hash>/<id>`, to the file. The bare name stays for pnpm
/// releases that match by name. If pnpm moves its dlx dir the script is
/// skipped, never run unasked.
fn pnpm_tarball_build_id(name: &str, cache_dir: &Path, tarball: &Path) -> Option<String> {
    let common = cache_dir.ancestors().find(|dir| tarball.starts_with(dir))?;
    let up = cache_dir.strip_prefix(common).ok()?.components().count() + 3;
    let mut relative: PathBuf = std::iter::repeat_n("..", up).collect();
    relative.push(tarball.strip_prefix(common).ok()?);
    Some(format!("{name}@file:{}", relative.display()))
}

pub(super) fn run_command(mut command: Command, display_name: &str) -> Result<()> {
    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|source| NodgetError::Io {
            context: format!("running {display_name}"),
            source,
        })?;

    if status.success() {
        Ok(())
    } else {
        Err(NodgetError::ToolExit {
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
