use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    display::terminal_safe,
    error::{NodgetError, Result},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainStatus {
    pub name: &'static str,
    pub version: Option<String>,
}

pub fn detect_all() -> Vec<ToolchainStatus> {
    const NAMES: [&str; 9] = [
        "git", "node", "bun", "deno", "python3", "python", "npm", "pnpm", "yarn",
    ];
    let path_dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).collect())
        .unwrap_or_default();
    let resolved: Vec<(&'static str, Option<PathBuf>)> = NAMES
        .into_iter()
        .map(|name| (name, resolve_in_dirs(name, &path_dirs)))
        .collect();

    std::thread::scope(|scope| {
        let probes: Vec<_> = resolved
            .into_iter()
            .map(|(name, path)| {
                (
                    name,
                    path.map(|resolved_path| scope.spawn(move || detect_path(&resolved_path))),
                )
            })
            .collect();
        probes
            .into_iter()
            .map(|(name, probe)| ToolchainStatus {
                name,
                version: probe.and_then(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                }),
            })
            .collect()
    })
}

fn detect_path(path: &Path) -> Option<String> {
    command_for_path(path)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|version| !version.is_empty())
}

fn resolve_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let path = find_in_dirs(name, dirs.iter())?;
    if cfg!(windows) {
        return std::path::absolute(path).ok();
    }
    Some(path)
}

/// Cheap PATH lookup for binaries whose `--version` behavior varies,
/// such as `sh` and `git`.
pub fn exists_on_path(name: &str) -> bool {
    find_on_path(name).is_some()
}

pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    // `node_modules/.bin` on it would let the folder you stand in pick programs
    find_in_dirs(
        name,
        env::split_paths(&paths).filter(|dir| dir.is_absolute()),
    )
}

// CreateProcess only launches these, so other PATHEXT entries such as .JS
// would be found and then fail to spawn
const WINDOWS_LAUNCHABLE: [&str; 4] = [".COM", ".EXE", ".BAT", ".CMD"];

pub(crate) fn find_in_dirs(
    name: &str,
    dirs: impl Iterator<Item = impl AsRef<Path>>,
) -> Option<PathBuf> {
    if cfg!(windows) {
        let pathext = env::var_os("PATHEXT")
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut extensions: Vec<&str> = pathext
            .split(';')
            .map(str::trim)
            .filter(|ext| {
                WINDOWS_LAUNCHABLE
                    .iter()
                    .any(|launchable| launchable.eq_ignore_ascii_case(ext))
            })
            .collect();
        if extensions.is_empty() {
            extensions = WINDOWS_LAUNCHABLE.to_vec();
        }
        // npm may ship an extensionless shell script beside npm.cmd, so the
        // bare name only counts when it already has a launchable extension
        let exact = Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                WINDOWS_LAUNCHABLE
                    .iter()
                    .any(|launchable| launchable[1..].eq_ignore_ascii_case(ext))
            });
        // an empty PATH entry would mean the current directory, which the
        // std resolver never searches
        return dirs
            .filter(|dir| !dir.as_ref().as_os_str().is_empty())
            .find_map(|dir| {
                let dir = dir.as_ref();
                let exact = exact.then(|| dir.join(name));
                exact
                    .into_iter()
                    .chain(
                        extensions
                            .iter()
                            .map(|ext| dir.join(format!("{name}{ext}"))),
                    )
                    .find(|path| is_executable(path))
            });
    }
    dirs.map(|dir| dir.as_ref().join(name))
        .find(|path| is_executable(path))
}

pub(crate) fn command_for_path(path: &Path) -> Command {
    let mut command = Command::new(path);
    if cfg!(windows) {
        // stop cmd.exe inside .cmd shims (npm.cmd falls back to a bare `node`)
        // from running a planted file in the current directory
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
    command
}

pub(crate) fn command_on_path(name: &str) -> Option<Command> {
    let path = find_on_path(name)?;
    Some(command_for_path(&path))
}

pub(crate) fn command(name: &str) -> Result<Command> {
    if cfg!(windows) {
        return command_on_path(name)
            .ok_or_else(|| NodgetError::MissingToolchain(name.to_string()));
    }
    Ok(Command::new(name))
}

#[cfg(unix)]
pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
pub(crate) fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// This program again, which outlives the one that started it.
pub fn in_background(args: &[&str]) -> std::io::Result<()> {
    use std::process::Stdio;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Ctrl+C in the foreground must not stop it halfway
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0200);
    command.spawn().map(drop)
}

/// How to get a program: with mise when it is here, else where to look.
pub fn how_to_get(name: &str) -> String {
    if name == "bwrap" {
        let managers = [
            ("apt-get", "install"),
            ("dnf", "install"),
            ("pacman", "-S"),
            ("zypper", "install"),
            ("apk", "add"),
        ];
        return managers
            .iter()
            .find(|(manager, _)| exists_on_path(manager))
            .map_or_else(
                || "# install bubblewrap with your system's package manager".to_string(),
                |(manager, verb)| format!("sudo {manager} {verb} bubblewrap"),
            );
    }
    let (package, page) = match name {
        "cargo" => ("rust", "https://rustup.rs"),
        "go" => ("go", "https://go.dev/dl"),
        "uv" => (
            "uv",
            "https://docs.astral.sh/uv/getting-started/installation",
        ),
        "python3" | "python" => ("python", "https://www.python.org/downloads"),
        "bun" => ("bun", "https://bun.sh"),
        "deno" => ("deno", "https://deno.com"),
        "node" | "npm" => ("node@lts", "https://nodejs.org/en/download"),
        _ => return format!("nodget doctor  # looks for {name}"),
    };
    if exists_on_path("mise") {
        format!("mise use -g {package}")
    } else {
        format!("# {name} is not here. Get it from {page}")
    }
}

pub fn render_doctor() -> String {
    let mut output = vec!["Nodget doctor:".to_string()];

    for toolchain in detect_all() {
        output.push(format!(
            "  {:<5} {}",
            toolchain.name,
            toolchain
                .version
                .as_deref()
                .map(terminal_safe)
                .unwrap_or_else(|| "not found".to_string())
        ));
    }

    output.join("\n")
}
