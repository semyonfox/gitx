use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    display::terminal_safe,
    error::{GitxError, Result},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainStatus {
    pub name: &'static str,
    pub version: Option<String>,
}

pub fn detect_all() -> Vec<ToolchainStatus> {
    [
        "git", "node", "bun", "deno", "python3", "python", "npm", "pnpm", "yarn",
    ]
    .into_iter()
    .map(detect)
    .collect()
}

pub fn detect(name: &'static str) -> ToolchainStatus {
    let version = command(name)
        .ok()
        .and_then(|mut command| command.arg("--version").output().ok())
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|version| !version.is_empty());

    ToolchainStatus { name, version }
}

/// Cheap PATH lookup for binaries whose `--version` behavior varies,
/// such as `sh` and `git`.
pub fn exists_on_path(name: &str) -> bool {
    find_on_path(name).is_some()
}

/// The first executable called `name` on PATH.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    let path = find_in_dirs(name, env::split_paths(&paths))?;
    if cfg!(windows) {
        return std::path::absolute(path).ok();
    }
    Some(path)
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

pub(crate) fn command_on_path(name: &str) -> Option<Command> {
    let path = find_on_path(name)?;
    Some(if cfg!(windows) {
        let mut command = Command::new(path);
        // stop cmd.exe inside .cmd shims (npm.cmd falls back to a bare `node`)
        // from running a planted file in the current directory
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
        command
    } else {
        Command::new(name)
    })
}

pub(crate) fn command(name: &str) -> Result<Command> {
    if cfg!(windows) {
        return command_on_path(name).ok_or_else(|| GitxError::MissingToolchain(name.to_string()));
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

pub fn render_doctor() -> String {
    let mut output = vec!["GitX doctor:".to_string()];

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
